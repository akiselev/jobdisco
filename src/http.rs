use crate::{config::RuntimeConfig, db::Db};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use rand::Rng;
use reqwest::{header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, RETRY_AFTER, USER_AGENT}, StatusCode};
use std::{sync::Arc, time::{Duration, Instant}};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use url::Url;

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
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(10))
            .timeout(cfg.http_timeout)
            .connect_timeout(Duration::from_secs(12))
            .build()?;
        Ok(Self {
            client, db, global: Arc::new(Semaphore::new(cfg.global_concurrency)), cfg,
            hosts: Arc::new(DashMap::new()), clocks: Arc::new(DashMap::new()), robots: Arc::new(DashMap::new()),
        })
    }

    pub async fn get_text(&self, url: &str, options: FetchOptions) -> Result<HttpResponse> {
        self.fetch(url, options, 0).await
    }

    pub async fn get_json(&self, url: &str) -> Result<serde_json::Value> {
        let response = self.get_text(url, FetchOptions::api()).await?;
        serde_json::from_str(&response.body).with_context(|| format!("decode JSON from {}", response.final_url))
    }

    pub async fn acquire_browser(&self, url: &str, check_robots: bool) -> Result<BrowserLease> {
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

    async fn fetch(&self, url: &str, options: FetchOptions, depth: u8) -> Result<HttpResponse> {
        let parsed = Url::parse(url).with_context(|| format!("invalid URL: {url}"))?;
        if parsed.scheme() != "https" && parsed.scheme() != "http" { bail!("unsupported URL scheme: {}", parsed.scheme()); }
        let host = parsed.host_str().context("URL has no host")?.to_ascii_lowercase();

        if let Some(until) = self.db.host_blocked_until(&host)? {
            if until > Utc::now() { bail!("host {host} is backed off until {until}"); }
        }
        if options.robots && depth == 0 {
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
            let result = self.client.get(url).headers(headers).send().await;
            match result {
                Ok(response) => {
                    let status = response.status();
                    let final_url = response.url().to_string();
                    let headers = response.headers().clone();
                    let body = read_bounded_body(response).await.with_context(|| format!("read body for {final_url}"))?;
                    self.reject_interstitial(&host, Some(status), &headers, body.as_bytes())?;
                    if status.is_success() {
                        self.db.record_host_success(&host, status.as_u16())?;
                        return Ok(HttpResponse { status: status.as_u16(), final_url, headers, body });
                    }
                    let retry_after = parse_retry_after(headers.get(RETRY_AFTER));
                    let retryable = matches!(status, StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT);
                    last_error = format!("HTTP {} for {url}", status.as_u16());
                    if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::FORBIDDEN {
                        self.db.record_host_failure(&host, Some(status.as_u16()), &last_error, retry_after)?;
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
        if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::FORBIDDEN {
            self.db.record_host_failure(host, Some(status.as_u16()), "robots.txt denied access", parse_retry_after(headers.get(RETRY_AFTER)))?;
        }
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
    use super::{parse_robots, robots_allows};
    use url::Url;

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
