// Dayforce public detail only. Do not regard this as complete board coverage:
// its separately advertised anonymous search POST was explicitly denied.
use crate::{extract::strip_html, http::validate_public_url, model::JobDraft};
use chrono::{DateTime, Utc};
use scraper::{Html, Selector};
use serde_json::{json, Value};
use url::Url;

#[derive(Debug)]
pub(crate) enum Detail {
    Open(JobDraft),
    Closed,
    Unverified,
}

pub(crate) fn is_surface(page_url: &str) -> bool {
    Url::parse(page_url).is_ok_and(|u| u.host_str() == Some("jobs.dayforcehcm.com"))
}
fn identity(url: &Url) -> Option<(&str, &str, u64)> {
    if url.host_str() != Some("jobs.dayforcehcm.com") || validate_public_url(url).is_err() {
        return None;
    }
    let parts = url.path_segments()?.collect::<Vec<_>>();
    let (client, board, id) = match parts.as_slice() {
        [client, board, "jobs", id] => (*client, *board, *id),
        ["en-US", client, board, "jobs", id] => (*client, *board, *id),
        _ => return None,
    };
    let safe = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if !safe(client) || !safe(board) || id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = id.parse().ok()?;
    if id == 0 {
        return None;
    }
    Some((client, board, id))
}

// A registered individual posting is a one-record source, never a whole
// employer board. Only its explicit closed state can authorize a zero snapshot.
pub(crate) async fn scan_known_detail(
    page_url: &str,
    http: &crate::http::HttpFetcher,
) -> anyhow::Result<Option<Vec<JobDraft>>> {
    use anyhow::{ensure, Context};
    let requested = Url::parse(page_url)?;
    let Some(expected) = identity(&requested) else {
        return Ok(None);
    };
    let response = http
        .get_text(page_url, crate::http::FetchOptions::html())
        .await?;
    let final_url = Url::parse(&response.final_url)?;
    ensure!(
        response.status == 200
            && identity(&final_url).is_some_and(|id| same_identity(expected, id)),
        "Dayforce posting redirect changed identity"
    );
    let doc = Html::parse_document(&response.body);
    match detail(&response.final_url, &doc).context("Dayforce detail identity missing")? {
        Detail::Open(j) => Ok(Some(vec![j])),
        Detail::Closed => Ok(Some(vec![])),
        Detail::Unverified => {
            anyhow::bail!("Dayforce posting status unverified; previous snapshot retained")
        }
    }
}

fn same_identity(a: (&str, &str, u64), b: (&str, &str, u64)) -> bool {
    a.0.eq_ignore_ascii_case(b.0) && a.1.eq_ignore_ascii_case(b.1) && a.2 == b.2
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k)?
        .as_str()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_owned)
}
fn eq(v: &Value, k: &str, expected: &str) -> Option<()> {
    v.get(k)?
        .as_str()?
        .eq_ignore_ascii_case(expected)
        .then_some(())
}
fn timestamp(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|s| s.with_timezone(&Utc))
}

pub(crate) fn detail(page_url: &str, doc: &Html) -> Option<Detail> {
    let url = Url::parse(page_url).ok()?;
    let id = identity(&url)?;
    Some(parse(&url, id, doc, Utc::now()).unwrap_or(Detail::Unverified))
}

fn parse(url: &Url, id: (&str, &str, u64), doc: &Html, now: DateTime<Utc>) -> Option<Detail> {
    let (client, board, posting_id) = id;
    let posting_string = posting_id.to_string();
    let sel = Selector::parse("script#__NEXT_DATA__[type='application/json']").ok()?;
    let mut scripts = doc.select(&sel);
    let data: Value = serde_json::from_str(&scripts.next()?.text().collect::<String>()).ok()?;
    if scripts.next().is_some() {
        return None;
    }
    if data.get("page")?.as_str()? != "/[clientNamespace]/[careerSiteXRefCode]/jobs/[id]" {
        return None;
    }
    if data.get("locale")?.as_str()? != "en-US" {
        return None;
    }
    let query = data.get("query")?;
    eq(query, "clientNamespace", client)?;
    eq(query, "careerSiteXRefCode", board)?;
    eq(query, "id", &posting_string)?;
    let props = data.pointer("/props/pageProps")?;
    // Unauthenticated applicant only; never process a signed-in/session response.
    if props.pointer("/session/status")?.as_str()? != "unauthenticated" {
        return None;
    }
    let job = props.get("jobData")?;
    if job.get("jobPostingId")?.as_u64()? != posting_id || job.get("isInternal")?.as_bool()? {
        return None;
    }
    let advertised = Url::parse(props.get("jobUrl")?.as_str()?).ok()?;
    if advertised.origin() != url.origin()
        || advertised.query().is_some()
        || advertised.fragment().is_some()
        || !same_identity(identity(&advertised)?, id)
    {
        return None;
    }
    let queries = props.pointer("/dehydratedState/queries")?.as_array()?;
    let mut sites = queries
        .iter()
        .filter(|q| q.pointer("/queryKey/0").and_then(Value::as_str) == Some("site-info"));
    let site = sites.next()?;
    if sites.next().is_some() || site.pointer("/state/status")?.as_str()? != "success" {
        return None;
    }
    let site_key = site.pointer("/queryKey/1")?;
    eq(site_key, "clientNamespace", client)?;
    eq(site_key, "careerSiteXRefCode", board)?;
    eq(site_key, "language", "en-US")?;
    eq(site_key, "jobPostingId", &posting_string)?;
    let site_data = site.pointer("/state/data")?;
    eq(site_data, "clientNamespace", client)?;
    eq(site_data, "jobBoardCode", board)?;
    eq(site_data, "cultureCode", "en-US")?;
    if site_data.get("isDisabled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let board_id = site_data.get("jobBoardId")?.as_u64()?;
    if board_id == 0 {
        return None;
    }
    let mut jobs = queries
        .iter()
        .filter(|q| q.pointer("/queryKey/0").and_then(Value::as_str) == Some("jobs"));
    let detail = jobs.next()?;
    if jobs.next().is_some()
        || detail.pointer("/state/status")?.as_str()? != "success"
        || detail.pointer("/state/data")? != job
    {
        return None;
    }
    let job_key = detail.pointer("/queryKey/1")?;
    eq(job_key, "clientNamespace", client)?;
    eq(job_key, "language", "en-US")?;
    if job_key.get("jobBoardId")?.as_u64()? != board_id {
        return None;
    }
    eq(detail.pointer("/queryKey/2")?, "id", &posting_string)?;
    // UI filters to postingStatus 1 and active posting timestamp range.
    // Status 4 was directly observed for expired/withdrawn detail pages; other
    // states are unfamiliar. Do not infer closure from any missing field.
    let status = job.get("postingStatus")?.as_u64()?;
    if status == 4 {
        return Some(Detail::Closed);
    }
    if status != 1 {
        return None;
    }
    let start = text(job, "postingStartTimestampUTC")?;
    if timestamp(&start)? > now {
        return None;
    }
    let expiry = job.get("postingExpiryTimestampUTC")?;
    if !expiry.is_null() && timestamp(expiry.as_str()?)? <= now {
        return Some(Detail::Closed);
    }
    let title = text(job, "jobTitle")?;
    let company = text(site_data, "candidateCorrespondenceClientName")?;
    let content = job.get("jobPostingContent")?;
    let description = [
        "jobDescriptionHeader",
        "jobDescription",
        "jobDescriptionFooter",
    ]
    .iter()
    .filter_map(|k| text(content, k))
    .map(|s| strip_html(&s))
    .filter(|s| !s.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    if description.split_whitespace().count() < 20 {
        return None;
    }
    let locs = job.get("postingLocations")?.as_array()?;
    let mut loc = Vec::new();
    for item in locs {
        let addr = text(item, "formattedAddress")?;
        if !loc.contains(&addr) {
            loc.push(addr);
        }
    }
    let location = (!loc.is_empty()).then(|| loc.join(" / "));
    let attrs = job.get("jobPostingAttributes")?.as_array()?;
    let attr = |name: &str| {
        attrs
            .iter()
            .find(|a| a.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|a| text(a, "value"))
    };
    let canonical = advertised.to_string();
    Some(Detail::Open(JobDraft {
        external_id: posting_string,
        canonical_url: canonical.clone(),
        // This public page contains the applicant-facing apply action.
        // Do not construct or request an application form endpoint.
        apply_url: canonical,
        company,
        title,
        description,
        location,
        remote: None,
        department: attr("JobFamily"),
        employment_type: None,
        compensation: None,
        published_at: Some(start),
        raw: json!({"extractor":"dayforce_public_detail","posting_status":status,"job_req_id":job.get("jobReqId")}),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    const URL: &str = "https://jobs.dayforcehcm.com/en-US/acme/CandidatePortal/jobs/42";
    fn fixture(status: u64, expiry: Value) -> Value {
        let job = json!({
            "jobPostingId":42,"jobReqId":11,"jobTitle":"Engineer",
            "isInternal":false,"postingStatus":status,
            "postingStartTimestampUTC":"2026-11-01T00:00:00+00:00","postingExpiryTimestampUTC":expiry,
            "jobPostingContent":{"jobDescriptionHeader":"<h2>About us</h2>","jobDescription":format!("<p>{}</p>","real engineer work experience ".repeat(12)), "jobDescriptionFooter":""},
            "postingLocations":[{"formattedAddress":"Pasadena, CA, USA"}],
            "jobPostingAttributes":[{"name":"JobFamily","value":"Engineering"}]
        });
        json!({
          "page":"/[clientNamespace]/[careerSiteXRefCode]/jobs/[id]","locale":"en-US",
          "query":{"clientNamespace":"acme","careerSiteXRefCode":"CandidatePortal","id":"42"},
          "props":{"pageProps":{
             "session":{"status":"unauthenticated"},"jobData":job,"jobUrl":"https://jobs.dayforcehcm.com/acme/CandidatePortal/jobs/42",
             "dehydratedState":{"queries":[
                  {"queryKey":["site-info",{"clientNamespace":"acme","careerSiteXRefCode":"CandidatePortal","language":"en-US","jobPostingId":"42"}],
                    "state":{"status":"success","data":{"clientNamespace":"acme","jobBoardCode":"candidateportal","cultureCode":"en-US","jobBoardId":1,"candidateCorrespondenceClientName":"ACME"}}},
                  {"queryKey":["jobs",{"clientNamespace":"acme","jobBoardId":1,"language":"en-US"},{"id":"42"}],"state":{"status":"success","data":job}}
             ]}
          }}
        })
    }
    fn run(v: Value) -> Detail {
        let url = Url::parse(URL).unwrap();
        let doc = Html::parse_document(&format!(
            "<script id=\"__NEXT_DATA__\" type=\"application/json\">{}</script>",
            v
        ));
        parse(
            &url,
            identity(&url).unwrap(),
            &doc,
            Utc.with_ymd_and_hms(2026, 12, 29, 0, 0, 0).unwrap(),
        )
        .unwrap_or(Detail::Unverified)
    }
    #[test]
    fn positive_and_negative_detail() {
        let Detail::Open(job) = run(fixture(1, Value::Null)) else {
            panic!("open fixture");
        };
        assert_eq!(job.external_id, "42");
        assert_eq!(job.company, "ACME");
        assert_eq!(job.location.as_deref(), Some("Pasadena, CA, USA"));
        assert!(!job.description.contains("<p>"));
        assert_eq!(job.apply_url, job.canonical_url);
        assert!(matches!(run(fixture(4, Value::Null)), Detail::Closed));
        assert!(matches!(
            run(fixture(1, json!("2026-12-01T00:00:00+00:00"))),
            Detail::Closed
        ));
        assert!(matches!(run(fixture(2, Value::Null)), Detail::Unverified));
        let mut invalid = fixture(1, Value::Null);
        invalid["props"]["pageProps"]["jobUrl"] =
            json!("https://jobs.dayforcehcm.com/other/CandidatePortal/jobs/42");
        assert!(matches!(run(invalid), Detail::Unverified));
        let mut invalid = fixture(1, Value::Null);
        invalid["props"]["pageProps"]["jobData"]["jobPostingId"] = json!(43);
        assert!(matches!(run(invalid), Detail::Unverified));
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "live public posting detail checks; status may change"]
async fn live_dayforce_details() {
    use crate::{
        config::RuntimeConfig,
        db::Db,
        extract::{extract_detail_job, extract_page},
        http::{FetchOptions, HttpFetcher},
    };
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("test.sqlite")).unwrap();
    let mut cfg = RuntimeConfig::load();
    cfg.public_only = true;
    cfg.min_host_delay = std::time::Duration::from_secs(1);
    let http = HttpFetcher::new(db, cfg).unwrap();
    for (url, open) in [
        (
            "https://jobs.dayforcehcm.com/en-US/cosm/candidateportal/jobs/6132",
            true,
        ),
        (
            "https://jobs.dayforcehcm.com/en-US/craftyapes/CANDIDATEPORTAL/jobs/276",
            false,
        ),
        (
            "https://jobs.dayforcehcm.com/xencor/externalcandidateportal/jobs/991",
            false,
        ),
    ] {
        let resp = http.get_text(url, FetchOptions::html()).await.unwrap();
        let result = extract_page(&resp.final_url, &resp.body);
        eprintln!(
            "{url}: jobs {}, closed {}",
            result.jobs.len(),
            result.explicitly_closed
        );
        assert_eq!(result.jobs.len(), usize::from(open));
        assert_eq!(result.explicitly_closed, !open);
        assert_eq!(
            extract_detail_job(&resp.final_url, &resp.body).is_some(),
            open
        );
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "live individual Dayforce sources; status may change"]
async fn live_dayforce_single_source_scan() {
    use crate::{
        browser::BrowserPool,
        config::{AppPaths, RuntimeConfig},
        db::Db,
        http::HttpFetcher,
        model::{AtsKind, FetchMode, TenantDraft},
        scanner::Scanner,
    };
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let paths = AppPaths {
        data_dir: p.into(),
        cache_dir: p.join("cache"),
        config_dir: p.join("config"),
        db_path: p.join("test.sqlite"),
        browser_runtime_dir: p.join("browser"),
        chrome_profile_dir: p.join("profile"),
    };
    let db = Db::open(&paths.db_path).unwrap();
    let mut cfg = RuntimeConfig::load();
    cfg.public_only = true;
    cfg.scheduler_enabled = false;
    cfg.min_host_delay = std::time::Duration::from_secs(1);
    let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
    let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
    let scanner = Scanner::new(db.clone(), http, browser, cfg);
    for (key, url, expected) in [
        (
            "cosm-single",
            "https://jobs.dayforcehcm.com/en-US/cosm/candidateportal/jobs/6132",
            1,
        ),
        (
            "craftyapes-single",
            "https://jobs.dayforcehcm.com/en-US/craftyapes/CANDIDATEPORTAL/jobs/276",
            0,
        ),
    ] {
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: key.into(),
                careers_url: url.into(),
                company_name: None,
                company_domain: None,
                discovered_from: "live-dayforce-single".into(),
                fetch_mode: FetchMode::Http,
                metadata: serde_json::Value::Null,
            })
            .unwrap();
        let r = scanner.scan_tenant(tenant).await;
        eprintln!("{key}: {} jobs; {:?}", r.jobs_seen, r.error);
        assert_eq!(r.error, None);
        assert_eq!(r.jobs_seen, expected);
    }
}
