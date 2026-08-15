use crate::{config::AppPaths, db::Db, model::PageFetch};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{path::{Path, PathBuf}, process::Stdio, sync::{Arc, atomic::{AtomicUsize, Ordering}}};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, process::{Child, ChildStdin, ChildStdout, Command}, sync::Mutex};

const PACKAGE_JSON: &str = include_str!("../assets/package.json");
const WORKER_JS: &str = include_str!("../assets/playwright_worker.mjs");
const CDP_SETTING: &str = "browser.cdp_url";

#[derive(Clone)]
pub struct BrowserPool {
    paths: AppPaths,
    db: Db,
    workers: Arc<Vec<Mutex<Option<BrowserWorker>>>>,
    next: Arc<AtomicUsize>,
}

impl BrowserPool {
    pub fn new(paths: AppPaths, db: Db, workers: usize) -> Result<Self> {
        materialize_runtime(&paths)?;
        Ok(Self {
            paths, db,
            workers: Arc::new((0..workers.max(1)).map(|_| Mutex::new(None)).collect()),
            next: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub async fn fetch(&self, url: &str, session: bool, expand: bool) -> Result<PageFetch> {
        if !self.runtime_ready() { bail!("Playwright runtime is not installed; run `jobdisco browser setup`"); }
        let cdp_url = if session {
            Some(self.db.setting(CDP_SETTING)?.unwrap_or_else(|| "http://127.0.0.1:9222".into()))
        } else { None };
        let idx = self.next.fetch_add(1, Ordering::Relaxed) % self.workers.len();
        let mut slot = self.workers[idx].lock().await;
        if slot.is_none() { *slot = Some(BrowserWorker::start(&self.paths.browser_runtime_dir).await?); }
        let request = WorkerRequest {
            id: uuid::Uuid::new_v4().to_string(), op: "fetch".into(), url: Some(url.into()),
            mode: Some(if session { "session".into() } else { "managed".into() }), cdp_url,
            expand: Some(expand), timeout_ms: Some(45_000), max_clicks: Some(12),
        };
        let first = slot.as_mut().unwrap().request(&request).await;
        let result = match first {
            Ok(v) => v,
            Err(_) => {
                *slot = Some(BrowserWorker::start(&self.paths.browser_runtime_dir).await?);
                slot.as_mut().unwrap().request(&request).await?
            }
        };
        Ok(PageFetch {
            requested_url: result.requested_url,
            final_url: result.final_url,
            status: result.status,
            title: result.title,
            html: result.html,
            transport: result.transport,
        })
    }

    pub async fn setup(&self) -> Result<()> {
        materialize_runtime(&self.paths)?;
        let status = Command::new(npm_command()).arg("install").arg("--omit=dev")
            .current_dir(&self.paths.browser_runtime_dir).status().await.context("run npm install")?;
        if !status.success() { bail!("npm install failed with {status}"); }
        let status = Command::new(npx_command()).args(["playwright", "install", "chromium"])
            .current_dir(&self.paths.browser_runtime_dir).status().await.context("install Playwright Chromium")?;
        if !status.success() { bail!("Playwright Chromium install failed with {status}"); }
        Ok(())
    }

    pub fn runtime_ready(&self) -> bool {
        self.paths.browser_runtime_dir.join("node_modules/playwright/package.json").exists()
    }

    pub fn set_cdp_url(&self, url: &str) -> Result<()> {
        let parsed = url::Url::parse(url)?;
        if !matches!(parsed.scheme(), "http" | "https") { bail!("CDP endpoint must be http(s)"); }
        self.db.set_setting(CDP_SETTING, url)
    }

    pub fn cdp_url(&self) -> Result<String> {
        Ok(self.db.setting(CDP_SETTING)?.unwrap_or_else(|| "http://127.0.0.1:9222".into()))
    }

    pub async fn cdp_status(&self) -> Result<serde_json::Value> {
        let base = self.cdp_url()?;
        let url = format!("{}/json/version", base.trim_end_matches('/'));
        let response = reqwest::Client::new().get(&url).timeout(std::time::Duration::from_secs(3)).send().await?;
        if !response.status().is_success() { bail!("CDP endpoint returned {}", response.status()); }
        Ok(response.json().await?)
    }

    pub async fn launch_chrome(&self, port: u16, executable: Option<&Path>) -> Result<serde_json::Value> {
        std::fs::create_dir_all(&self.paths.chrome_profile_dir)?;
        let endpoint = format!("http://127.0.0.1:{port}");
        let profile = self.paths.chrome_profile_dir.to_string_lossy().to_string();
        let args = vec![
            format!("--remote-debugging-port={port}"),
            format!("--user-data-dir={profile}"),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "about:blank".into(),
        ];
        let mut errors = Vec::new();
        if let Some(exe) = executable {
            std::process::Command::new(exe).args(&args).spawn().with_context(|| format!("launch {}", exe.display()))?;
        } else {
            let mut launched = false;
            for candidate in chrome_candidates() {
                match std::process::Command::new(&candidate).args(&args).spawn() {
                    Ok(_) => { launched = true; break; }
                    Err(e) => errors.push(format!("{}: {e}", candidate.to_string_lossy())),
                }
            }
            if !launched { bail!("could not launch Chrome/Chromium; pass --executable. Tried: {}", errors.join("; ")); }
        }
        self.set_cdp_url(&endpoint)?;
        Ok(serde_json::json!({"endpoint": endpoint, "profile": self.paths.chrome_profile_dir, "message": "Chrome launched with a dedicated persistent jobdisco profile; log in normally, then keep the window open."}))
    }
}

fn materialize_runtime(paths: &AppPaths) -> Result<()> {
    std::fs::create_dir_all(&paths.browser_runtime_dir)?;
    write_if_changed(&paths.browser_runtime_dir.join("package.json"), PACKAGE_JSON)?;
    write_if_changed(&paths.browser_runtime_dir.join("playwright_worker.mjs"), WORKER_JS)?;
    Ok(())
}
fn write_if_changed(path: &Path, content: &str) -> Result<()> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) { std::fs::write(path, content)?; }
    Ok(())
}

struct BrowserWorker { child: Child, stdin: ChildStdin, stdout: BufReader<ChildStdout> }
impl BrowserWorker {
    async fn start(dir: &Path) -> Result<Self> {
        let mut child = Command::new(node_command()).arg("playwright_worker.mjs").current_dir(dir)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()
            .context("start Playwright worker")?;
        let stdin = child.stdin.take().context("worker stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("worker stdout")?);
        Ok(Self { child, stdin, stdout })
    }
    async fn request(&mut self, request: &WorkerRequest) -> Result<WorkerResult> {
        if let Some(status) = self.child.try_wait()? { bail!("browser worker exited: {status}"); }
        let mut line = serde_json::to_vec(request)?; line.push(b'\n');
        self.stdin.write_all(&line).await?; self.stdin.flush().await?;
        let mut response = String::new();
        let n = self.stdout.read_line(&mut response).await?;
        if n == 0 { bail!("browser worker closed stdout"); }
        let envelope: WorkerEnvelope = serde_json::from_str(&response)?;
        if !envelope.ok { bail!("browser worker: {}", envelope.error.unwrap_or_else(|| "unknown error".into())); }
        envelope.result.context("browser worker omitted result")
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkerRequest {
    id: String, op: String,
    #[serde(skip_serializing_if = "Option::is_none")] url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] cdp_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] expand: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")] timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")] max_clicks: Option<usize>,
}
#[derive(Deserialize)]
struct WorkerEnvelope { ok: bool, result: Option<WorkerResult>, error: Option<String> }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerResult { requested_url: String, final_url: String, status: Option<u16>, title: Option<String>, html: String, transport: String }

#[cfg(target_os = "windows")]
fn chrome_candidates() -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("chrome.exe"), PathBuf::from("msedge.exe")];
    for var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
        if let Some(root) = std::env::var_os(var) {
            let root = PathBuf::from(root);
            out.push(root.join("Google/Chrome/Application/chrome.exe"));
            out.push(root.join("Chromium/Application/chrome.exe"));
            out.push(root.join("Microsoft/Edge/Application/msedge.exe"));
        }
    }
    out
}
#[cfg(target_os = "macos")]
fn chrome_candidates() -> Vec<PathBuf> {
    vec![
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
        "/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge".into(),
    ]
}
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn chrome_candidates() -> Vec<PathBuf> {
    vec!["google-chrome".into(), "google-chrome-stable".into(), "chromium".into(), "chromium-browser".into(), "microsoft-edge".into()]
}
#[cfg(target_os = "windows")]
fn node_command() -> &'static str { "node.exe" }
#[cfg(not(target_os = "windows"))]
fn node_command() -> &'static str { "node" }
#[cfg(target_os = "windows")]
fn npm_command() -> &'static str { "npm.cmd" }
#[cfg(not(target_os = "windows"))]
fn npm_command() -> &'static str { "npm" }
#[cfg(target_os = "windows")]
fn npx_command() -> &'static str { "npx.cmd" }
#[cfg(not(target_os = "windows"))]
fn npx_command() -> &'static str { "npx" }
