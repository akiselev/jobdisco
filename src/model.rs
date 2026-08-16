use chrono::{DateTime, Utc};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[clap(rename_all = "kebab_case")]
pub enum AtsKind {
    Greenhouse,
    Lever,
    Ashby,
    Recruitee,
    Teamtailor,
    Personio,
    Workable,
    Smartrecruiters,
    Workday,
    Generic,
}

impl AtsKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Greenhouse => "greenhouse",
            Self::Lever => "lever",
            Self::Ashby => "ashby",
            Self::Recruitee => "recruitee",
            Self::Teamtailor => "teamtailor",
            Self::Personio => "personio",
            Self::Workable => "workable",
            Self::Smartrecruiters => "smartrecruiters",
            Self::Workday => "workday",
            Self::Generic => "generic",
        }
    }
}

impl fmt::Display for AtsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl FromStr for AtsKind {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(match value.to_ascii_lowercase().replace('-', "_").as_str() {
            "greenhouse" => Self::Greenhouse,
            "lever" => Self::Lever,
            "ashby" => Self::Ashby,
            "recruitee" => Self::Recruitee,
            "teamtailor" => Self::Teamtailor,
            "personio" => Self::Personio,
            "workable" => Self::Workable,
            "smartrecruiters" => Self::Smartrecruiters,
            "workday" => Self::Workday,
            "generic" => Self::Generic,
            other => anyhow::bail!("unknown ATS kind: {other}"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[clap(rename_all = "kebab_case")]
pub enum FetchMode { Auto, Http, Browser, Session }
impl FetchMode {
    pub fn as_str(self) -> &'static str { match self { Self::Auto => "auto", Self::Http => "http", Self::Browser => "browser", Self::Session => "session" } }
}
impl fmt::Display for FetchMode { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) } }
impl FromStr for FetchMode {
    type Err = anyhow::Error;
    fn from_str(v: &str) -> Result<Self, Self::Err> { Ok(match v { "auto" => Self::Auto, "http" => Self::Http, "browser" => Self::Browser, "session" => Self::Session, _ => anyhow::bail!("invalid fetch mode: {v}") }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[clap(rename_all = "kebab_case")]
pub enum JobStatus {
    New,
    Accepted,
    Rejected,
    Deferred,
    Tailoring,
    Ready,
    Applying,
    Submitted,
    Blocked,
    Closed,
    Withdrawn,
}
impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new", Self::Accepted => "accepted", Self::Rejected => "rejected",
            Self::Deferred => "deferred", Self::Tailoring => "tailoring", Self::Ready => "ready",
            Self::Applying => "applying", Self::Submitted => "submitted", Self::Blocked => "blocked",
            Self::Closed => "closed", Self::Withdrawn => "withdrawn",
        }
    }
}
impl fmt::Display for JobStatus { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) } }
impl FromStr for JobStatus {
    type Err = anyhow::Error;
    fn from_str(v: &str) -> Result<Self, Self::Err> {
        Ok(match v.to_ascii_lowercase().as_str() {
            "new" => Self::New, "accepted" => Self::Accepted, "rejected" => Self::Rejected,
            "deferred" => Self::Deferred, "tailoring" => Self::Tailoring, "ready" => Self::Ready,
            "applying" => Self::Applying, "submitted" => Self::Submitted, "blocked" => Self::Blocked,
            "closed" => Self::Closed, "withdrawn" => Self::Withdrawn,
            _ => anyhow::bail!("invalid job status: {v}"),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tenant {
    pub id: String,
    pub ats: AtsKind,
    pub tenant_key: String,
    pub careers_url: String,
    pub company_domain: Option<String>,
    pub company_name: Option<String>,
    pub discovered_from: String,
    pub fetch_mode: FetchMode,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub last_scanned_at: Option<DateTime<Utc>>,
    pub next_scan_at: Option<DateTime<Utc>>,
    pub active_job_count: i64,
    pub active: bool,
    pub failure_streak: i64,
    pub blocked_until: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct TenantDraft {
    pub ats: AtsKind,
    pub tenant_key: String,
    pub careers_url: String,
    pub company_domain: Option<String>,
    pub company_name: Option<String>,
    pub discovered_from: String,
    pub fetch_mode: FetchMode,
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub tenant_id: String,
    pub ats: AtsKind,
    pub tenant_key: String,
    pub external_id: String,
    pub canonical_url: String,
    pub apply_url: String,
    pub company: String,
    pub title: String,
    pub description: String,
    pub location: Option<String>,
    pub remote: Option<bool>,
    pub department: Option<String>,
    pub employment_type: Option<String>,
    pub compensation: Option<String>,
    pub published_at: Option<String>,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub active: bool,
    pub status: JobStatus,
    pub tags: Vec<String>,
    pub notes: Option<String>,
    pub raw: serde_json::Value,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobDraft {
    pub external_id: String,
    pub canonical_url: String,
    pub apply_url: String,
    pub company: String,
    pub title: String,
    pub description: String,
    pub location: Option<String>,
    pub remote: Option<bool>,
    pub department: Option<String>,
    pub employment_type: Option<String>,
    pub compensation: Option<String>,
    pub published_at: Option<String>,
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobQuery {
    pub tenant: Option<String>,
    pub status: Option<JobStatus>,
    pub active: Option<bool>,
    pub text: Option<String>,
    pub url: Option<String>,
    pub limit: usize,
    pub offset: usize,
    /// Keyset cursor (exclusive): only jobs strictly before `(last_seen_at, id)`
    /// in the canonical `last_seen_at DESC, id DESC` order are returned.
    /// Values are opaque strings matching the stored column text.
    pub before_last_seen_at: Option<String>,
    pub before_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageFetch {
    pub requested_url: String,
    pub final_url: String,
    pub status: Option<u16>,
    pub title: Option<String>,
    pub html: String,
    pub transport: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub tenant_id: String,
    pub ats: AtsKind,
    pub tenant_key: String,
    pub jobs_seen: usize,
    pub jobs_changed: usize,
    pub newly_discovered_tenants: usize,
    pub transport: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanSummary {
    pub attempted: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub jobs_seen: usize,
    pub jobs_changed: usize,
    pub tenants_discovered: usize,
    pub results: Vec<ScanResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusStats {
    pub tenants_total: i64,
    pub tenants_active: i64,
    pub jobs_total: i64,
    pub jobs_active: i64,
    pub jobs_new: i64,
    pub jobs_accepted: i64,
    pub jobs_submitted: i64,
}
