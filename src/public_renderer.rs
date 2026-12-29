//! Opt-in Chromium renderer. Browser and its Node supervisor have no network
//! namespace access, user home, cookies or persistent state. All network I/O
//! is mediated by the existing public-only HTTP fetcher. Never fall back to
//! trusted browser sessions or relax the public URL/robots policy.
use crate::{
    http::{validate_public_url, HttpFetcher},
    model::PageFetch,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use url::Url;

const WORKER: &str = include_str!("../assets/public_chrome_worker.mjs");
const MAX_RESOURCES: usize = 64;
const MAX_EVENTS: usize = 256;
const MAX_RESOURCE_BYTES: usize = 3 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
fn approved(base: &Url, url: &Url, method: &str, kind: &str) -> bool {
    if method != "GET" || validate_public_url(url).is_err() {
        return false;
    }
    if url.query_pairs().any(|(k, _)| {
        let k = k.to_ascii_lowercase();
        [
            "token",
            "session",
            "auth",
            "password",
            "credential",
            "secret",
            "api_key",
        ]
        .iter()
        .any(|s| k.contains(s))
    }) {
        return false;
    }
    let path = url.path().to_ascii_lowercase();
    if [
        "/login",
        "/signin",
        "/account",
        "/apply",
        "/application",
        "/submit",
        "/logout",
        "/admin",
    ]
    .iter()
    .any(|s| path.contains(s))
    {
        return false;
    }
    if url.origin() == base.origin() {
        // Only the registered page may be navigated. Subresources are
        // limited to GET text resources. No images, media or WebSockets.
        return match kind {
            "Document" => url == base,
            "Script" | "Stylesheet" | "XHR" | "Fetch" => true,
            _ => false,
        };
    }
    // Widely used public code/style CDNs; other hosts need explicit review.
    matches!(kind, "Script" | "Stylesheet")
        && matches!(
            url.host_str(),
            Some("unpkg.com" | "cdn.jsdelivr.net" | "cdnjs.cloudflare.com")
        )
}
fn text_content_type(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    s.starts_with("text/")
        || s.contains("javascript")
        || s.contains("application/json")
        || s.contains("application/xml")
}
async fn send(w: &mut tokio::process::ChildStdin, v: Value) -> Result<()> {
    let mut b = serde_json::to_vec(&v)?;
    b.push(b'\n');
    w.write_all(&b).await?;
    w.flush().await?;
    Ok(())
}
/// Known analytics can be blocked without interpreting them as application
/// data dependencies. All other blocked scripts and data requests fail closed.
fn optional_analytics(u: &Url) -> bool {
    matches!(
        u.host_str(),
        Some("www.googletagmanager.com" | "www.google-analytics.com" | "static.srcspot.com")
    )
}
async fn mediated(
    http: &HttpFetcher,
    u: Url,
    id: String,
    label: String,
    kind: String,
) -> (Value, String, bool, usize) {
    let mut response = json!({"type":"resource","id":id,"ok":false});
    let mut size = 0;
    if let Ok(Ok(r)) =
        tokio::time::timeout(Duration::from_secs(15), http.render_resource(u.as_str())).await
    {
        let content_type = r
            .headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if r.status == 200 && text_content_type(content_type) && r.body.len() <= MAX_RESOURCE_BYTES
        {
            size = r.body.len();
            let headers = [
                "content-type",
                "content-security-policy",
                "x-content-type-options",
                "access-control-allow-origin",
            ]
            .into_iter()
            .filter_map(|k| {
                r.headers
                    .get(k)
                    .and_then(|v| v.to_str().ok())
                    .map(|v| json!({"name":k,"value":v}))
            })
            .collect::<Vec<_>>();
            response = json!({"type":"resource","id":id,"ok":true,"status":r.status,"headers":headers,"body":r.body});
        }
    }
    let failed =
        response["ok"] != true && matches!(kind.as_str(), "Document" | "Script" | "XHR" | "Fetch");
    (response, label, failed, size)
}
#[cfg(target_os = "linux")]
pub async fn render(http: &HttpFetcher, url: &str) -> Result<PageFetch> {
    let base = Url::parse(url)?;
    validate_public_url(&base)?;
    ensure!(
        approved(&base, &base, "GET", "Document"),
        "registered page is not an allowed public render target"
    );
    ensure!(
        Path::new("/usr/bin/bwrap").is_file()
            && Path::new("/usr/bin/chromium").is_file()
            && Path::new("/usr/bin/node").is_file(),
        "public renderer requires Linux bubblewrap, Chromium and Node"
    );
    // Temporary script file only; mount read-only. Do not mount the real home,
    // project, data directory, environment, credentials, CDP sockets or /run.
    let temp = tempfile_path()?;
    let worker = temp.join("worker.mjs");
    std::fs::write(&worker, WORKER)?;
    let mut child = Command::new("/usr/bin/bwrap")
        .args([
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib",
            "/lib64",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/home",
            "--dir",
            "/work",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "XDG_RUNTIME_DIR",
            "/tmp",
            "--setenv",
            "LC_ALL",
            "C.UTF-8",
            "--ro-bind",
        ])
        .arg(&worker)
        .args([
            "/work/worker.mjs",
            "--chdir",
            "/tmp",
            "/usr/bin/node",
            "/work/worker.mjs",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("launch isolated Chrome renderer")?;
    let result = tokio::time::timeout(Duration::from_secs(90), async {
        use futures::{stream::FuturesUnordered, StreamExt};
        let mut stdin = child.stdin.take().context("renderer stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().context("renderer stdout")?).lines();
        send(&mut stdin, json!({"type":"start","url":base.as_str()})).await?;
        let mut requests = 0;
        let mut events = 0;
        let mut total = 0;
        let mut required_failed = Vec::new();
        let mut inflight = FuturesUnordered::new();
        loop {
            let line = tokio::select! {
                biased;
                Some((response,label,failed,size))=inflight.next(),if !inflight.is_empty()=>{
                    total+=size;ensure!(total<=MAX_TOTAL_BYTES,"renderer body budget exceeded");
                    if failed {required_failed.push(label);}
                    send(&mut stdin,response).await?;
                    continue;
                }
                line=stdout.next_line(),if inflight.len()<8=>line?
            };
            let Some(line) = line else {
                break;
            };
            ensure!(
                line.len() <= MAX_RESOURCE_BYTES * 2,
                "renderer protocol message oversized"
            );
            let msg: Value = serde_json::from_str(&line)?;
            match msg.get("type").and_then(Value::as_str) {
                Some("fetch") => {
                    events += 1;
                    ensure!(events <= MAX_EVENTS, "renderer request-event budget exceeded");
                    let id = msg
                        .get("id")
                        .and_then(Value::as_str)
                        .context("missing request id")?
                        .to_owned();
                    let kind = msg
                        .get("resource_type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    let target = msg
                        .get("url")
                        .and_then(Value::as_str)
                        .and_then(|x| Url::parse(x).ok());
                    let label = target
                        .as_ref()
                        .map(|u| {
                            format!("{} {}{}", kind, u.host_str().unwrap_or("unknown"), u.path())
                        })
                        .unwrap_or_else(|| kind.clone());
                    if let Some(u) = target
                        .as_ref()
                        .filter(|u| approved(&base, u, method, &kind))
                    {
                        requests += 1;
                        ensure!(requests <= MAX_RESOURCES, "renderer approved resource budget exceeded");
                        inflight.push(mediated(http, u.clone(), id, label, kind));
                    } else {
                        if matches!(kind.as_str(), "Document" | "Script" | "XHR" | "Fetch")
                            && !target.as_ref().is_some_and(optional_analytics)
                        {
                            required_failed.push(label);
                        }
                        send(&mut stdin, json!({"type":"resource","id":id,"ok":false})).await?;
                    }
                }
                Some("result") => {
                    #[cfg(test)]
                    eprintln!("public renderer: {requests} approved resources, {events} request events, {total} bytes");
                    ensure!(
                        inflight.is_empty(),
                        "public Chrome returned with pending resources"
                    );
                    ensure!(
                        required_failed.is_empty(),
                        "public Chrome could not retrieve all required public resources: {}",
                        required_failed
                            .into_iter()
                            .take(5)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    let final_url = msg
                        .get("url")
                        .and_then(Value::as_str)
                        .context("missing rendered URL")?;
                    ensure!(
                        Url::parse(final_url)? == base
                            && msg.get("status").and_then(Value::as_u64) == Some(200),
                        "unexpected rendered navigation/status"
                    );
                    let html = msg
                        .get("html")
                        .and_then(Value::as_str)
                        .context("missing rendered DOM")?
                        .to_owned();
                    ensure!(html.len() <= MAX_RESOURCE_BYTES, "rendered DOM oversized");
                    http.record_browser_result(final_url, Some(200), &html)?;
                    return Ok(PageFetch {
                        requested_url: url.into(),
                        final_url: final_url.into(),
                        status: Some(200),
                        title: msg.get("title").and_then(Value::as_str).map(str::to_owned),
                        html,
                        transport: "public-chrome".into(),
                    });
                }
                Some("error") => anyhow::bail!(
                    "public Chrome renderer: {}; failed resources: {}",
                    msg["error"].as_str().unwrap_or("unknown error"),
                    required_failed
                        .into_iter()
                        .take(5)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => anyhow::bail!("invalid renderer protocol message"),
            }
        }
        anyhow::bail!("isolated Chrome renderer exited without result")
    })
    .await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    let _ = std::fs::remove_dir_all(temp);
    result.context("public Chrome renderer timed out")?
}
#[cfg(not(target_os = "linux"))]
pub async fn render(_http: &HttpFetcher, _url: &str) -> Result<PageFetch> {
    anyhow::bail!("networkless public Chrome is currently supported only on Linux")
}
#[cfg(target_os = "linux")]
fn tempfile_path() -> Result<std::path::PathBuf> {
    let p = std::env::temp_dir().join(format!("jobdisco-render-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&p)?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_render_request_policy() {
        let base = Url::parse("https://acme.example.com/jobs").unwrap();
        for (url, method, kind, expected) in [
            ("https://acme.example.com/jobs", "GET", "Document", true),
            ("https://acme.example.com/jobs/data", "GET", "XHR", true),
            ("https://acme.example.com/jobs/data", "POST", "XHR", false),
            ("https://127.0.0.1/jobs", "GET", "XHR", false),
            (
                "https://acme.example.com/account/login",
                "GET",
                "XHR",
                false,
            ),
            ("https://unpkg.com/vue@3/dist/vue.js", "GET", "Script", true),
            ("https://unpkg.com/vue@3/dist/vue.js", "GET", "XHR", false),
            ("https://private.example.net/test", "GET", "Script", false),
            ("http://acme.example.com/jobs", "GET", "Document", false),
        ] {
            assert_eq!(
                approved(&base, &Url::parse(url).unwrap(), method, kind),
                expected,
                "{url}"
            );
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
#[ignore = "requires public network, Linux bwrap and installed Chromium/Node"]
async fn live_public_chrome_applicantpro() {
    use crate::{config::RuntimeConfig, db::Db};
    let d = tempfile::tempdir().unwrap();
    let db = Db::open(&d.path().join("public-render.sqlite")).unwrap();
    let mut cfg = RuntimeConfig::load();
    cfg.public_only = true;
    cfg.min_host_delay = Duration::from_secs(1);
    cfg.global_concurrency = 1;
    cfg.per_host_concurrency = 1;
    let http = HttpFetcher::new(db, cfg).unwrap();
    let result = render(&http, "https://tooledesign.applicantpro.com/jobs/").await;
    match result {
        Ok(page) => {
            let extracted = crate::extract::extract_page(&page.final_url, &page.html);
            eprintln!(
                "public Chrome: {} bytes, {} job links, {} structured jobs",
                page.html.len(),
                extracted.job_links.len(),
                extracted.jobs.len()
            );
            assert!(
                !extracted.job_links.is_empty() || !extracted.jobs.is_empty(),
                "rendered page did not expose jobs"
            );
        }
        Err(e) => panic!("public Chrome refused or failed: {e:#}"),
    }
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
#[ignore = "requires public network, Linux bwrap and installed Chromium/Node"]
async fn live_public_chrome_http_smoke() {
    use crate::{config::RuntimeConfig, db::Db};
    let d = tempfile::tempdir().unwrap();
    let db = Db::open(&d.path().join("public-render.sqlite")).unwrap();
    let mut cfg = RuntimeConfig::load();
    cfg.public_only = true;
    cfg.min_host_delay = Duration::from_secs(1);
    cfg.global_concurrency = 1;
    cfg.per_host_concurrency = 1;
    let http = HttpFetcher::new(db, cfg).unwrap();
    let page = render(&http, "https://example.com/").await.unwrap();
    assert!(page.html.contains("Example Domain"));
}
