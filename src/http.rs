use crate::{config::RuntimeConfig, db::Db};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use rand::Rng;
use reqwest::{header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, RETRY_AFTER, USER_AGENT, LOCATION}, StatusCode};
use std::{io, net::{IpAddr, SocketAddr}, sync::Arc, time::{Duration, Instant}};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use url::Url;

// Conservative HTTPS-only boundary for sources supplied by an untrusted agent/UI.
// Restrict special-use networks even when a DNS response contains mixed addresses.
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a,b,c,d] = ip.octets();
            !matches!((a,b,c,d),
                (0|10|127|224..=255,_,_,_) |
                (100,64..=127,_,_) |
                (169,254,_,_) |
                (172,16..=31,_,_) |
                (192,0,0|2,_) |
                (192,88,99,_) |
                (192,168,_,_) |
                (198,18|19,_,_) |
                (198,51,100,_) |
                (203,0,113,_) |
                (168,63,129,16))
        }
        IpAddr::V6(ip) => {
            let [a,b,_,_,_,_,_,_] = ip.segments();
            // Only global unicast 2000::/3, excluding reserved protocol,
            // documentation and transition blocks; this also rejects mapped
            // IPv4, ULA, link-local, scoped and NAT64 addresses.
            (a & 0xe000) == 0x2000 &&
                !(a == 0x2001 && (b < 0x0200 || b == 0x0db8)) &&
                a != 0x2002 && a != 0x3fff
        }
    }
}

fn public_hostname(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let last = host.rsplit('.').next().unwrap_or("");
    host.contains('.') &&
        !matches!(last, "localhost"|"local"|"internal"|"lan"|"home"|"test"|"invalid"|"onion"|"example") &&
        !host.ends_with(".home.arpa")
}

pub(crate) fn validate_public_url(url: &Url) -> Result<()> {
    if url.scheme() != "https" || url.port_or_known_default() != Some(443)
        || !url.username().is_empty() || url.password().is_some()
    {
        bail!("public-only crawler requires HTTPS on port 443 without credentials");
    }
    let valid = match url.host() {
        Some(url::Host::Domain(host)) => public_hostname(host),
        Some(url::Host::Ipv4(ip)) => public_ip(ip.into()),
        Some(url::Host::Ipv6(ip)) => public_ip(ip.into()),
        None => false,
    };
    if !valid { bail!("public-only crawler rejected non-public hostname or literal address"); }
    Ok(())
}

fn vet_public_addrs(addrs: Vec<SocketAddr>) -> io::Result<Vec<SocketAddr>> {
    if addrs.is_empty() || addrs.iter().any(|addr| !public_ip(addr.ip()) || matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0)) {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "public-only crawler rejected DNS answer"))
    } else { Ok(addrs) }
}

struct PublicResolver;
impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            if !public_hostname(&host) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "public-only crawler rejected DNS name").into());
            }
            // An absolute DNS name avoids resolver search-suffix surprises.
            // The HTTP connector uses these checked addresses directly; it
            // does not perform a second unchecked DNS lookup.
            let fqdn = format!("{}.", host.trim_end_matches('.'));
            let addrs = tokio::net::lookup_host((fqdn.as_str(), 0)).await?.collect::<Vec<_>>();
            let vetted = vet_public_addrs(addrs)?;
            Ok(Box::new(vetted.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn public_redirect_target(current: &Url, headers: &HeaderMap) -> Result<Url> {
    let location = headers.get(LOCATION).context("redirect missing Location")?.to_str()?;
    let target = current.join(location)?;
    validate_public_url(&target)?;
    Ok(target)
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub accept: String,
    pub robots: bool,
    pub extra_headers: Vec<(String, String)>,
}
impl FetchOptions {
    pub fn html() -> Self { Self { accept: "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5".into(), robots: true, extra_headers: vec![] } }
    pub fn api() -> Self { Self { accept: "application/json,*/*;q=0.5".into(), robots: false, extra_headers: vec![] } }
    pub fn xml() -> Self { Self { accept: "application/xml,text/xml,application/rss+xml,text/plain,*/*;q=0.5".into(), robots: false, extra_headers: vec![] } }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub final_url: String,
    pub headers: HeaderMap,
    pub body: String,
}

#[derive(Debug, Clone)]
struct RobotsPolicy {
    fetched_at: Instant,
    disallow: Vec<String>,
    allow: Vec<String>,
    crawl_delay: Option<Duration>,
}


pub struct BrowserLease {
    _global: OwnedSemaphorePermit,
    _host: OwnedSemaphorePermit,
}

#[derive(Clone)]
pub struct HttpFetcher {
    client: reqwest::Client,
    db: Db,
    cfg: RuntimeConfig,
    global: Arc<Semaphore>,
    hosts: Arc<DashMap<String, Arc<Semaphore>>>,
    clocks: Arc<DashMap<String, Arc<Mutex<Instant>>>>,
    robots: Arc<DashMap<String, RobotsPolicy>>,
}

impl HttpFetcher {
    pub fn new(db: Db, cfg: RuntimeConfig) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .timeout(cfg.http_timeout)
            .connect_timeout(Duration::from_secs(12));
        if cfg.public_only {
            // Disable environment proxies and automatic redirects. Every hop
            // must pass URL checks, DNS vetting, pacing, robots and WAF checks.
            builder = builder.no_proxy().https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .dns_resolver(Arc::new(PublicResolver));
        } else {
            builder = builder.redirect(reqwest::redirect::Policy::limited(10));
        }
        let client = builder.build()?;
        Ok(Self {
            client, db, global: Arc::new(Semaphore::new(cfg.global_concurrency)), cfg,
            hosts: Arc::new(DashMap::new()), clocks: Arc::new(DashMap::new()), robots: Arc::new(DashMap::new()),
        })
    }

    pub async fn get_text(&self, url: &str, options: FetchOptions) -> Result<HttpResponse> {
        if !self.cfg.public_only { return self.fetch(url, options).await; }
        let mut current = Url::parse(url)?;
        validate_public_url(&current)?;
        let mut options = options;
        options.robots = true;
        for hop in 0..=10 {
            let response = self.fetch(current.as_str(), options.clone()).await?;
            if !matches!(response.status, 301|302|303|307|308) { return Ok(response); }
            if hop == 10 { bail!("public-only crawler redirect limit exceeded"); }
            let target = public_redirect_target(&current, &response.headers)?;
            // A custom API header can carry a token; never forward it to a
            // different origin. This is independent of the target checks.
            if current.origin() != target.origin() { options.extra_headers.clear(); }
            current = target;
        }
        unreachable!()
    }

    pub(crate) async fn render_resource(&self, url:&str) -> Result<HttpResponse> {
        if !self.cfg.public_only { bail!("isolated renderer requires public-only HTTP"); }
        validate_public_url(&Url::parse(url)?)?;
        self.fetch(url, FetchOptions::html()).await
    }

    pub async fn get_json(&self, url: &str) -> Result<serde_json::Value> {
        let response = self.get_text(url, FetchOptions::api()).await?;
        serde_json::from_str(&response.body).with_context(|| format!("decode JSON from {}", response.final_url))
    }

    pub async fn acquire_browser(&self, url: &str, check_robots: bool) -> Result<BrowserLease> {
        if self.cfg.public_only { bail!("browser/session rendering disabled in public-only crawler"); }
        let parsed = Url::parse(url).with_context(|| format!("invalid URL: {url}"))?;
        let host = parsed.host_str().context("URL has no host")?.to_ascii_lowercase();
        if let Some(until) = self.db.host_blocked_until(&host)? {
            if until > Utc::now() { bail!("host {host} is backed off until {until}"); }
        }
        let mut delay = self.cfg.min_host_delay;
        if check_robots {
            let policy = self.robots_policy(&parsed).await?;
            if !robots_allows(&parsed, &policy) { bail!("robots.txt disallows {}", parsed.path()); }
            if let Some(crawl_delay) = policy.crawl_delay { delay = delay.max(crawl_delay); }
        }
        let global = self.global.clone().acquire_owned().await?;
        let host_sem = self.hosts.entry(host.clone()).or_insert_with(|| Arc::new(Semaphore::new(self.cfg.per_host_concurrency))).clone();
        let host_permit = host_sem.acquire_owned().await?;
        self.wait_for_slot(&host, Some(delay)).await?;
        Ok(BrowserLease { _global: global, _host: host_permit })
    }

    pub fn record_browser_result(&self, url: &str, status: Option<u16>, body: &str) -> Result<()> {
        let host = Url::parse(url)?.host_str().context("URL has no host")?.to_ascii_lowercase();
        self.reject_interstitial(&host, status.and_then(|code| StatusCode::from_u16(code).ok()), &HeaderMap::new(), body.as_bytes())?;
        match status {
            Some(code @ (403 | 429)) => self.db.record_host_failure(&host, Some(code), &format!("browser HTTP {code}"), None),
            Some(code) if (200..400).contains(&code) => self.db.record_host_success(&host, code),
            _ => Ok(()),
        }
    }

    // Detection is passive. Never hand challenge responses to extractors or try
    // an alternate transport to get past an access-control decision.
    fn reject_interstitial(&self, host: &str, status: Option<StatusCode>, headers: &HeaderMap, body: &[u8]) -> Result<()> {
        let sample = &body[..body.len().min(256 * 1024)];
        let signals = match status {
            Some(code) => wafkit_detector::detect_response(code, headers, sample),
            None => wafkit_detector::detect(headers, sample),
        };
        let blocking = signals.iter().filter(|signal| signal.requires_stop())
            .map(|signal| format!("{:?}/{:?}", signal.family, signal.state)).collect::<Vec<_>>();
        if blocking.is_empty() { return Ok(()); }
        let error = format!("access interstitial detected for {host}: {}", blocking.join(", "));
        let retry = parse_retry_after(headers.get(RETRY_AFTER)).unwrap_or_default().max(Duration::from_secs(15 * 60));
        self.db.record_host_failure(host, status.map(|code| code.as_u16()), &error, Some(retry))?;
        bail!(error)
    }

    async fn fetch(&self, url: &str, options: FetchOptions) -> Result<HttpResponse> {
        let parsed = Url::parse(url).with_context(|| format!("invalid URL: {url}"))?;
        if parsed.scheme() != "https" && parsed.scheme() != "http" { bail!("unsupported URL scheme: {}", parsed.scheme()); }
        if self.cfg.public_only { validate_public_url(&parsed)?; }
        let host = parsed.host_str().context("URL has no host")?.to_ascii_lowercase();

        if let Some(until) = self.db.host_blocked_until(&host)? {
            if until > Utc::now() { bail!("host {host} is backed off until {until}"); }
        }
        if options.robots {
            let policy = self.robots_policy(&parsed).await?;
            if !robots_allows(&parsed, &policy) { bail!("robots.txt disallows {}", parsed.path()); }
            if let Some(delay) = policy.crawl_delay { self.wait_for_slot(&host, Some(delay)).await?; }
        }

        let mut last_error = String::new();
        for attempt in 0..4_u32 {
            let _global = self.global.acquire().await?;
            let host_sem = self.hosts.entry(host.clone()).or_insert_with(|| Arc::new(Semaphore::new(self.cfg.per_host_concurrency))).clone();
            let _host = host_sem.acquire().await?;
            self.wait_for_slot(&host, None).await?;

            let mut headers = HeaderMap::new();
            headers.insert(USER_AGENT, HeaderValue::from_str(&self.cfg.user_agent)?);
            headers.insert(ACCEPT, HeaderValue::from_str(&options.accept)?);
            for (name, value) in &options.extra_headers {
                headers.insert(HeaderName::from_bytes(name.as_bytes())?, HeaderValue::from_str(value)?);
            }
            let result = self.client.get(parsed.clone()).headers(headers).send().await;
            match result {
                Ok(response) => {
                    let status = response.status();
                    let final_url = response.url().to_string();
                    let headers = response.headers().clone();
                    let body = read_bounded_body(response).await.with_context(|| format!("read body for {final_url}"))?;
                    self.reject_interstitial(&host, Some(status), &headers, body.as_bytes())?;
                    if self.cfg.public_only && matches!(status.as_u16(),301|302|303|307|308) {
                        return Ok(HttpResponse { status: status.as_u16(), final_url, headers, body });
                    }
                    if status.is_success() {
                        self.db.record_host_success(&host, status.as_u16())?;
                        return Ok(HttpResponse { status: status.as_u16(), final_url, headers, body });
                    }
                    let retry_after = parse_retry_after(headers.get(RETRY_AFTER));
                    let retryable = matches!(status, StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT);
                    last_error = format!("HTTP {} for {url}", status.as_u16());
                    if let Some(delay) = access_backoff(status, retry_after) {
                        self.db.record_host_failure(&host, Some(status.as_u16()), &last_error, Some(delay))?;
                    }
                    if !retryable || attempt == 3 || status == StatusCode::TOO_MANY_REQUESTS { bail!(last_error); }
                    tokio::time::sleep(retry_after.unwrap_or_else(|| Duration::from_millis(500 * 2_u64.pow(attempt)))).await;
                }
                Err(error) => {
                    last_error = format!("request failed for {url}: {error}");
                    if attempt == 3 {
                        self.db.record_host_failure(&host, None, &last_error, None)?;
                        bail!(last_error);
                    }
                    tokio::time::sleep(Duration::from_millis(350 * 2_u64.pow(attempt))).await;
                }
            }
        }
        bail!(last_error)
    }

    async fn wait_for_slot(&self, host: &str, override_delay: Option<Duration>) -> Result<()> {
        let delay = override_delay.unwrap_or(self.cfg.min_host_delay);
        let clock = self.clocks.entry(host.to_string()).or_insert_with(|| Arc::new(Mutex::new(Instant::now()))).clone();
        let mut next = clock.lock().await;
        let now = Instant::now();
        if *next > now { tokio::time::sleep(*next - now).await; }
        let jitter = rand::thread_rng().gen_range(0..=250);
        *next = Instant::now() + delay + Duration::from_millis(jitter);
        Ok(())
    }

    async fn fetch_robots_direct(&self, url: &str, host: &str) -> Result<Option<String>> {
        if self.cfg.public_only { validate_public_url(&Url::parse(url)?)?; }
        let _global = self.global.acquire().await?;
        let host_sem = self.hosts.entry(host.to_string()).or_insert_with(|| Arc::new(Semaphore::new(self.cfg.per_host_concurrency))).clone();
        let _host = host_sem.acquire().await?;
        self.wait_for_slot(host, None).await?;
        let response = self.client.get(url)
            .header(USER_AGENT, &self.cfg.user_agent)
            .header(ACCEPT, "text/plain,*/*;q=0.2")
            .send().await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = read_bounded_body(response).await?;
        self.reject_interstitial(host, Some(status), &headers, body.as_bytes())?;
        if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
            return Ok(None);
        }
        if let Some(delay) = access_backoff(status, parse_retry_after(headers.get(RETRY_AFTER))) {
            self.db.record_host_failure(host, Some(status.as_u16()), "robots.txt denied access", Some(delay))?;
        }
        // In public-only mode even a robots redirect is not followed:
        // require a direct policy or explicit 404/410 before fetching.
        if !status.is_success() { bail!("robots.txt returned {status}"); }
        if headers.get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
            .is_some_and(|kind| kind.to_ascii_lowercase().contains("text/html"))
        {
            bail!("robots.txt returned HTML rather than a robots policy");
        }
        Ok(Some(body))
    }

    async fn robots_policy(&self, url: &Url) -> Result<RobotsPolicy> {
        let host = url.host_str().context("missing host")?.to_ascii_lowercase();
        if let Some(policy) = self.robots.get(&host) {
            if policy.fetched_at.elapsed() < Duration::from_secs(6 * 3600) { return Ok(policy.clone()); }
        }
        let mut robots = url.clone();
        robots.set_path("/robots.txt"); robots.set_query(None); robots.set_fragment(None);
        let policy = match self.fetch_robots_direct(robots.as_str(), &host).await
            .with_context(|| format!("could not establish robots policy for {host}"))?
        {
            Some(body) => parse_robots(&body),
            None => RobotsPolicy { fetched_at: Instant::now(), disallow: vec![], allow: vec![], crawl_delay: None },
        };
        self.robots.insert(host, policy.clone());
        Ok(policy)
    }
}

// Bound decompressed response memory; oversized snapshots must remain failures.
async fn read_bounded_body(mut response: reqwest::Response) -> Result<String> {
    const MAX_BODY: usize = 64 * 1024 * 1024;
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_BODY.saturating_sub(out.len()) {
            bail!("response exceeds 64 MiB limit");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

// An explicit authentication or denial response is not a transport failure.
// Respect server Retry-After and prevent a burst of other tenants on the same
// host from retrying the access decision immediately.
fn access_backoff(status: StatusCode, retry_after: Option<Duration>) -> Option<Duration> {
    let floor = match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Duration::from_secs(15 * 60),
        StatusCode::TOO_MANY_REQUESTS => Duration::from_secs(5 * 60),
        _ => return None,
    };
    Some(retry_after.unwrap_or_default().max(floor))
}
fn parse_retry_after(value: Option<&HeaderValue>) -> Option<Duration> {
    let text = value?.to_str().ok()?.trim();
    if let Ok(seconds) = text.parse::<u64>() { return Some(Duration::from_secs(seconds.min(24 * 3600))); }
    let date = DateTime::parse_from_rfc2822(text).ok()?.with_timezone(&Utc);
    (date > Utc::now()).then(|| (date - Utc::now()).to_std().ok()).flatten()
}

fn parse_robots(body: &str) -> RobotsPolicy {
    let mut applies = false;
    let mut directives_seen = false;
    let mut disallow = Vec::new();
    let mut allow = Vec::new();
    let mut crawl_delay = None;
    for raw in body.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once(':') else { continue; };
        let key = key.trim().to_ascii_lowercase(); let value = value.trim();
        if key != "user-agent" { directives_seen = true; }
        match key.as_str() {
            "user-agent" => {
                if directives_seen { applies = false; directives_seen = false; }
                applies |= value == "*" || value.eq_ignore_ascii_case("jobdisco");
            },
            "disallow" if applies && !value.is_empty() => disallow.push(value.to_string()),
            "allow" if applies && !value.is_empty() => allow.push(value.to_string()),
            "crawl-delay" if applies => if let Ok(seconds) = value.parse::<f64>() { crawl_delay = Some(Duration::from_secs_f64(seconds.clamp(0.0, 60.0))); },
            _ => {}
        }
    }
    RobotsPolicy { fetched_at: Instant::now(), disallow, allow, crawl_delay }
}
fn robots_allows(url: &Url, policy: &RobotsPolicy) -> bool {
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let best_allow = policy.allow.iter().filter(|p| robots_match(&path, p)).map(String::len).max().unwrap_or(0);
    let best_deny = policy.disallow.iter().filter(|p| robots_match(&path, p)).map(String::len).max().unwrap_or(0);
    best_deny == 0 || best_allow >= best_deny
}

// Robots exclusion patterns support '*' wildcards and a trailing '$' anchor.
fn robots_match(path: &str, pattern: &str) -> bool {
    let (pattern, anchored) = pattern.strip_suffix('$').map(|p| (p, true)).unwrap_or((pattern, false));
    let mut regex_pattern = String::from("^");
    regex_pattern.push_str(&pattern.split('*').map(regex::escape).collect::<Vec<_>>().join(".*"));
    if anchored { regex_pattern.push('$'); }
    regex::Regex::new(&regex_pattern).is_ok_and(|regex| regex.is_match(path))
}

#[cfg(test)]
mod tests {
    use super::{parse_robots, robots_allows, public_ip, validate_public_url, vet_public_addrs, public_redirect_target};
    use url::Url;

    #[test]
    fn public_only_rejects_special_addresses_and_urls() {
        for ip in ["0.0.0.0","10.0.0.1","127.0.0.1","100.100.100.200",
            "169.254.169.254","172.16.0.1","192.168.0.1","192.0.0.192",
            "192.0.2.1","198.18.1.1","198.51.100.1","203.0.113.1",
            "224.0.0.1","240.0.0.1","168.63.129.16","::","::1",
            "::ffff:127.0.0.1","::ffff:169.254.169.254","fc00::1","fe80::1",
            "ff00::1","64:ff9b::a9fe:a9fe","2001:db8::1","2002:7f00:1::1","3fff::1"] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1","8.8.8.8","2001:4860:4860::8888"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
        for url in ["http://example.com/","https://example.com:444/",
            "https://user@example.com/","https://user:pass@example.com/",
            "https://localhost/","https://metadata.google.internal/",
            "https://127.1/","https://2130706433/","https://0x7f000001/",
            "https://169.254.169.254/","https://[::ffff:127.0.0.1]/",
            "https://[fe80::1]/","file:///etc/passwd","https://printer.local/"] {
            assert!(validate_public_url(&Url::parse(url).unwrap()).is_err(), "{url}");
        }
        for url in ["https://example.com/","https://example.com:443/jobs","https://1.1.1.1/",
            "https://[2001:4860:4860::8888]/"] {
            assert!(validate_public_url(&Url::parse(url).unwrap()).is_ok(), "{url}");
        }
    }

    #[test]
    fn public_only_vets_dns_answers_and_every_redirect() {
        let public = "1.1.1.1:0".parse().unwrap();
        let blocked = "169.254.169.254:0".parse().unwrap();
        assert!(vet_public_addrs(vec![]).is_err());
        assert!(vet_public_addrs(vec![blocked]).is_err());
        assert!(vet_public_addrs(vec![public, blocked]).is_err());
        assert_eq!(vet_public_addrs(vec![public]).unwrap(), vec![public]);
        let current = Url::parse("https://example.com/jobs").unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        for value in ["https://127.0.0.1/","//169.254.169.254/","http://example.com/",
            "https://example.com:8080/","https://u:p@example.com/","https://metadata.google.internal/"] {
            headers.insert(reqwest::header::LOCATION, value.parse().unwrap());
            assert!(public_redirect_target(&current, &headers).is_err(), "{value}");
        }
        for value in ["https://another.example.com/","/jobs/42"] {
            headers.insert(reqwest::header::LOCATION, value.parse().unwrap());
            assert!(public_redirect_target(&current, &headers).is_ok(), "{value}");
        }
    }

    #[test]
    fn explicit_access_decisions_back_off() {
        use super::{access_backoff, Duration, StatusCode};
        assert_eq!(
            access_backoff(StatusCode::UNAUTHORIZED, None),
            Some(Duration::from_secs(900))
        );
        assert_eq!(
            access_backoff(
                StatusCode::TOO_MANY_REQUESTS,
                Some(Duration::from_secs(1200))
            ),
            Some(Duration::from_secs(1200))
        );
        assert_eq!(access_backoff(StatusCode::OK, None), None);
    }

    #[test]
    fn robots_wildcards_and_shared_agent_groups() {
        let policy = parse_robots("User-agent: *\nUser-agent: other\nDisallow: /private/*\nDisallow: /*?token=*\nAllow: /private/jobs$");
        assert!(!robots_allows(&Url::parse("https://example.com/private/posting").unwrap(), &policy));
        assert!(!robots_allows(&Url::parse("https://example.com/jobs?token=x").unwrap(), &policy));
        assert!(!robots_allows(&Url::parse("https://example.com/private/jobs/other").unwrap(), &policy));
        assert!(robots_allows(&Url::parse("https://example.com/private/jobs").unwrap(), &policy));
        assert!(robots_allows(&Url::parse("https://example.com/public/jobs").unwrap(), &policy));
    }
}
