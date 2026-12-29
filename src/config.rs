use anyhow::{Context, Result};
use std::{env, path::{Path, PathBuf}, time::Duration};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub config_dir: PathBuf,
    pub db_path: PathBuf,
    pub browser_runtime_dir: PathBuf,
    pub chrome_profile_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self> {
        let data_dir = data_home()?.join("jobdisco");
        let cache_dir = cache_home()?.join("jobdisco");
        let config_dir = config_home()?.join("jobdisco");
        let paths = Self {
            db_path: data_dir.join("jobdisco.sqlite"),
            browser_runtime_dir: data_dir.join("browser-runtime"),
            chrome_profile_dir: data_dir.join("chrome-profile"),
            data_dir,
            cache_dir,
            config_dir,
        };
        for dir in [&paths.data_dir, &paths.cache_dir, &paths.config_dir] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        Ok(paths)
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub user_agent: String,
    pub global_concurrency: usize,
    pub per_host_concurrency: usize,
    pub min_host_delay: Duration,
    pub scan_interval: Duration,
    pub scheduler_tick: Duration,
    pub scheduler_enabled: bool,
    pub public_only: bool,
    pub public_chrome: bool,
    pub browser_workers: usize,
    pub http_timeout: Duration,
    pub max_generic_pages: usize,
    pub max_generic_jobs: usize,
}

impl RuntimeConfig {
    pub fn load() -> Self {
        Self {
            user_agent: env::var("JOBDISCO_USER_AGENT").unwrap_or_else(|_| "jobdisco/0.1 (local job discovery agent)".into()),
            global_concurrency: env_usize("JOBDISCO_GLOBAL_CONCURRENCY", 24).max(1),
            per_host_concurrency: env_usize("JOBDISCO_PER_HOST_CONCURRENCY", 2).clamp(1, 8),
            min_host_delay: Duration::from_millis(env_u64("JOBDISCO_MIN_HOST_DELAY_MS", 850)),
            scan_interval: Duration::from_secs(env_u64("JOBDISCO_SCAN_INTERVAL_SECS", 30 * 60)),
            scheduler_tick: Duration::from_secs(env_u64("JOBDISCO_SCHEDULER_TICK_SECS", 30).max(1)),
            scheduler_enabled: !env::var("JOBDISCO_AUTO_SCAN").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off")),
            public_only: env::var("JOBDISCO_PUBLIC_ONLY").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on")),
            public_chrome: env::var("JOBDISCO_PUBLIC_CHROME").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on")),
            browser_workers: env_usize("JOBDISCO_BROWSER_WORKERS", 2).clamp(1, 8),
            http_timeout: Duration::from_secs(env_u64("JOBDISCO_HTTP_TIMEOUT_SECS", 35)),
            max_generic_pages: env_usize("JOBDISCO_MAX_GENERIC_PAGES", 30).clamp(1, 200),
            max_generic_jobs: env_usize("JOBDISCO_MAX_GENERIC_JOBS", 2000).clamp(1, 20_000),
        }
    }
}

fn env_usize(name: &str, default: usize) -> usize { env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default) }
fn env_u64(name: &str, default: u64) -> u64 { env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default) }

fn home() -> Result<PathBuf> {
    env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")).map(PathBuf::from).context("HOME/USERPROFILE is not set")
}

fn data_home() -> Result<PathBuf> {
    if let Some(p) = env::var_os("XDG_DATA_HOME") { return Ok(PathBuf::from(p)); }
    #[cfg(target_os = "windows")]
    if let Some(p) = env::var_os("LOCALAPPDATA") { return Ok(PathBuf::from(p)); }
    #[cfg(target_os = "macos")]
    { return Ok(home()?.join("Library/Application Support")); }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { Ok(home()?.join(".local/share")) }
}
fn cache_home() -> Result<PathBuf> {
    if let Some(p) = env::var_os("XDG_CACHE_HOME") { return Ok(PathBuf::from(p)); }
    #[cfg(target_os = "windows")]
    if let Some(p) = env::var_os("LOCALAPPDATA") { return Ok(PathBuf::from(p).join("Cache")); }
    #[cfg(target_os = "macos")]
    { return Ok(home()?.join("Library/Caches")); }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { Ok(home()?.join(".cache")) }
}
fn config_home() -> Result<PathBuf> {
    if let Some(p) = env::var_os("XDG_CONFIG_HOME") { return Ok(PathBuf::from(p)); }
    #[cfg(target_os = "windows")]
    if let Some(p) = env::var_os("APPDATA") { return Ok(PathBuf::from(p)); }
    #[cfg(target_os = "macos")]
    { return Ok(home()?.join("Library/Preferences")); }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    { Ok(home()?.join(".config")) }
}

pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    Ok(())
}
