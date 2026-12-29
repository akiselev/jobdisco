//! Scoped public JobAps LACCD board. External postings only; never fetch
//! application forms or promotional-only recruitment.
use crate::{
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

const BOARD: &str = "https://www.jobapscloud.com/laccd/jobboard.asp";
const HOST: &str = "www.jobapscloud.com";
fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("static selector")
}
fn compact(e: ElementRef<'_>) -> String {
    e.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn one<'a>(doc: &'a Html, s: &str) -> Result<ElementRef<'a>> {
    let selector = sel(s);
    let mut it = doc.select(&selector);
    let e = it.next().with_context(|| format!("missing JobAps {s}"))?;
    ensure!(it.next().is_none(), "ambiguous JobAps {s}");
    Ok(e)
}
fn child<'a>(e: ElementRef<'a>, s: &str) -> Result<ElementRef<'a>> {
    let selector = sel(s);
    let mut it = e.select(&selector);
    let x = it.next().with_context(|| format!("missing JobAps {s}"))?;
    ensure!(it.next().is_none(), "ambiguous JobAps {s}");
    Ok(x)
}
fn attr<'a>(e: ElementRef<'a>, k: &str) -> Result<&'a str> {
    e.value()
        .attr(k)
        .with_context(|| format!("missing JobAps {k}"))
}
fn host(u: &Url) -> bool {
    u.host_str() == Some(HOST) && validate_public_url(u).is_ok() && u.fragment().is_none()
}
fn board(u: &Url) -> bool {
    host(u) && u.path().eq_ignore_ascii_case("/laccd/jobboard.asp") && u.query().is_none()
}
fn recruitment(u: &Url, apply: bool) -> Option<String> {
    if !host(u)
        || !u.path().eq_ignore_ascii_case(if apply {
            "/laccd/newregpages/termsofuse.asp"
        } else {
            "/laccd/sup/bulpreview.asp"
        })
    {
        return None;
    }
    let mut args = BTreeMap::new();
    for (k, v) in u.query_pairs() {
        if args
            .insert(k.to_ascii_lowercase(), v.into_owned())
            .is_some()
        {
            return None;
        }
    }
    if args.len() != 3 {
        return None;
    }
    let keys = if apply {
        ["recruitnum1", "recruitnum2", "recruitnum3"]
    } else {
        ["r1", "r2", "r3"]
    };
    let parts = keys
        .iter()
        .zip([2, 4, 3])
        .map(|(k, len)| {
            args.get(*k)
                .filter(|v| v.len() == len && v.bytes().all(|b| b.is_ascii_digit()))
                .map(String::as_str)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join("-"))
}
pub(crate) fn detect(u: &Url) -> Option<(String, String)> {
    if board(u) || recruitment(u, false).is_some() {
        Some(("jobaps-laccd".into(), BOARD.into()))
    } else {
        None
    }
}
#[derive(Debug)]
struct Row {
    id: String,
    url: Url,
    apply: Url,
    title: String,
    location: Option<String>,
    salary: String,
    deadline: String,
}
fn listing(html: &str, limit: usize) -> Result<Vec<Row>> {
    let doc = Html::parse_document(html);
    let base = Url::parse(BOARD)?;
    ensure!(
        compact(one(&doc, "#EmpDiv5")?) == "Jobs Open To All",
        "JobAps external section identity changed"
    );
    let count = compact(one(&doc, ".QuickLinks a[href='#EmpDiv5']")?);
    let total = count
        .strip_prefix("Jobs Open To All (")
        .and_then(|s| s.strip_suffix(')'))
        .context("invalid JobAps external count")?
        .parse::<usize>()?;
    ensure!(
        total > 0 && total <= limit,
        "JobAps empty/over-limit external listing"
    );
    let table = one(&doc, "table#BeginJobListing.JobListing")?;
    ensure!(
        attr(table, "aria-label")?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            == "Jobs Open To All that match your search criteria.",
        "JobAps wrong table scope"
    );
    let mut rows = Vec::new();
    let mut ids = BTreeSet::new();
    for tr in table.select(&sel("tbody tr")) {
        let title_link = child(tr, "a.JobTitle[href]")?;
        let id_link = child(tr, "a.JobNum[href]")?;
        let id = compact(id_link);
        let title = compact(title_link);
        let url = base.join(attr(title_link, "href")?)?;
        ensure!(
            recruitment(&url, false).as_deref() == Some(&id)
                && base.join(attr(id_link, "href")?)? == url
                && ids.insert(id.clone()),
            "JobAps duplicate or mismatched recruitment"
        );
        ensure!(
            attr(title_link, "title")? == format!("{title}-{id}")
                && attr(id_link, "title")? == format!("{title}-{id}"),
            "JobAps linked title mismatch"
        );
        let props: Value = serde_json::from_str(attr(
            child(tr, "input[type=hidden][id^=rowJobProps_]")?,
            "value",
        )?)?;
        ensure!(
            props.get("url").and_then(Value::as_str) == Some(url.as_str())
                && props.get("link").and_then(Value::as_str) == Some(&title)
                && props.get("rn").and_then(Value::as_str) == Some(&id)
                && props.get("noapply").and_then(Value::as_str) == Some("0"),
            "JobAps hidden row identity or application state mismatch"
        );
        let apply = Url::parse(
            props
                .get("apply")
                .and_then(Value::as_str)
                .context("missing JobAps advertised application")?,
        )?;
        ensure!(
            recruitment(&apply, true).as_deref() == Some(&id),
            "JobAps advertised application identity mismatch"
        );
        let location = compact(child(tr, "td.Locs")?);
        let salary = compact(child(tr, "td.Salary")?);
        let deadline = compact(child(tr, "td.Deadline")?);
        ensure!(
            !title.is_empty() && !salary.is_empty() && !deadline.is_empty(),
            "JobAps incomplete row"
        );
        rows.push(Row {
            id,
            url,
            apply,
            title,
            location: (!location.is_empty()).then_some(location),
            salary,
            deadline,
        });
    }
    ensure!(rows.len() == total, "JobAps partial/changed listing count");
    Ok(rows)
}
fn fields(doc: &Html) -> Result<BTreeMap<String, String>> {
    let t = one(doc, "#JobBulletin table.DetailTable")?;
    let mut m = BTreeMap::new();
    for tr in t.select(&sel("tr")) {
        let k = compact(child(tr, "th")?);
        let v = compact(child(tr, "td")?);
        ensure!(
            !k.is_empty() && m.insert(k, v).is_none(),
            "duplicate JobAps bulletin field"
        );
    }
    Ok(m)
}
fn deadline_check(list: &str, detail: &str, now: DateTime<Utc>) -> Result<()> {
    if list == "Continuous" {
        ensure!(
            detail == "Continuous",
            "JobAps continuous deadline mismatch"
        );
        return Ok(());
    }
    let date = NaiveDate::parse_from_str(list, "%m/%d/%Y")?;
    let d = NaiveDateTime::parse_from_str(detail, "%m/%d/%Y %I:%M:%S %p")?;
    ensure!(date == d.date(), "JobAps deadline changed");
    // Pacific deadline: use earliest possible UTC (PDT) rather than
    // claiming that an uncertain final-hour position is still active.
    ensure!(
        now < (d + Duration::hours(7)).and_utc(),
        "JobAps expired or ambiguous near-deadline position"
    );
    Ok(())
}
fn detail(row: &Row, html: &str, now: DateTime<Utc>) -> Result<JobDraft> {
    let doc = Html::parse_document(html);
    ensure!(
        compact(one(&doc, "#JobBulletinTitle")?) == row.title
            && compact(one(&doc, "#JobBulletinNum")?) == row.id,
        "JobAps detail identity changed"
    );
    let m = fields(&doc)?;
    let field = |k: &str| {
        m.get(k)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .with_context(|| format!("missing JobAps bulletin {k}"))
    };
    let kind = field("Job Type")?;
    ensure!(
        matches!(
            kind,
            "Open Only" | "Open & Promotional (Dual)" | "Open and Promotional"
        ),
        "JobAps not open to public candidates"
    );
    ensure!(
        field("Salary")? == row.salary,
        "JobAps salary changed during scan"
    );
    ensure!(
        m.get("Location")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            == row.location.as_deref(),
        "JobAps location changed during scan"
    );
    let opened = NaiveDateTime::parse_from_str(field("Date Opened")?, "%m/%d/%Y %I:%M:%S %p")?;
    ensure!(
        (opened + Duration::hours(8)).and_utc() <= now,
        "JobAps application not yet open"
    );
    let deadline = field("Filing Deadline")?;
    deadline_check(&row.deadline, deadline, now)?;
    let control = one(&doc, "#JobBulletin .Controls a[href='#ClickToApply']")?;
    ensure!(
        compact(control) == "Apply",
        "JobAps application not available"
    );
    one(&doc, "#ClickToApply")?;
    let btn = one(&doc, "table.ApplyPanel button[onclick]")?;
    ensure!(
        compact(btn) == "Apply Online" && btn.value().attr("disabled").is_none(),
        "JobAps application not available"
    );
    // This observed onclick is only parsed as data, never executed.
    let dest = attr(btn, "onclick")?
        .strip_prefix("top.location='")
        .and_then(|s| s.strip_suffix('\''))
        .context("JobAps unknown application control")?;
    let dest = Url::parse(dest)?;
    ensure!(
        recruitment(&dest, true).as_deref() == Some(&row.id)
            && dest.path().eq_ignore_ascii_case(row.apply.path())
            && dest.query() == row.apply.query(),
        "JobAps application URL changed"
    );
    let description = compact(one(&doc, "#JobBulletinBody")?);
    ensure!(description.len() >= 30, "JobAps missing bulletin body");
    ensure!(
        !description.contains("ONLY accepting applications from current ACTIVE LACCD EMPLOYEES"),
        "JobAps bulletin explicitly limited to active employees"
    );
    Ok(JobDraft {
        external_id: row.id.clone(),
        canonical_url: row.url.to_string(),
        apply_url: dest.to_string(),
        company: "Los Angeles Community College District".into(),
        title: row.title.clone(),
        description,
        location: row.location.clone(),
        remote: None,
        department: None,
        employment_type: None,
        compensation: Some(row.salary.clone()),
        published_at: Some(opened.date().to_string()),
        raw: serde_json::json!({"extractor":"jobaps_laccd_public_html","recruitment_type":kind,"filing_deadline":deadline}),
    })
}
async fn get(http: &HttpFetcher, u: &Url) -> Result<String> {
    let r = http.get_text(u.as_str(), FetchOptions::html()).await?;
    ensure!(
        r.status == 200 && Url::parse(&r.final_url)? == *u,
        "JobAps unexpected response or redirect"
    );
    Ok(r.body)
}
pub(crate) async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    limit: usize,
) -> Result<Option<Vec<JobDraft>>> {
    let u = Url::parse(&tenant.careers_url)?;
    if !board(&u) {
        return Ok(None);
    }
    let canonical = Url::parse(BOARD)?;
    let rows = listing(&get(http, &canonical).await?, limit)?;
    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(
            detail(&row, &get(http, &row.url).await?, Utc::now())
                .with_context(|| format!("JobAps detail {}", row.url))?,
        );
    }
    Ok(Some(jobs))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture_list() -> String {
        r##"<div class="QuickLinks"><a href="#EmpDiv5">Jobs Open To All (1)</a><a href="#EmpDiv20">LACCD Promotional Only Opportunities (1)</a></div><h2 id="EmpDiv5">Jobs Open To All</h2><table class="JobListing" id="BeginJobListing" aria-label="Jobs Open To All  that match your search criteria."><tbody><tr><th><a class="JobTitle" href="https://www.jobapscloud.com/LACCD/sup/bulpreview.asp?R1=26&amp;R2=2442&amp;R3=001" title="Engineer-26-2442-001">Engineer</a><a class="JobNum" href="https://www.jobapscloud.com/LACCD/sup/bulpreview.asp?R1=26&amp;R2=2442&amp;R3=001" title="Engineer-26-2442-001">26-2442-001</a><input id="rowJobProps_1" type="hidden" value='{"url":"https://www.jobapscloud.com/LACCD/sup/bulpreview.asp?R1=26&amp;R2=2442&amp;R3=001","link":"Engineer","apply":"https://www.jobapscloud.com/LACCD/NewRegPages/TermsOfUse.asp?RecruitNum1=26&amp;RecruitNum2=2442&amp;RecruitNum3=001","rn":"26-2442-001","noapply":"0"}'></th><td class="Locs">Los Angeles</td><td class="Salary">$100,000</td><td class="Deadline">1/8/2027</td></tr></tbody></table><table id="Other"><tr><td>Promotional only, not a public job.</td></tr></table>"##.into()
    }
    fn fixture_detail() -> String {
        r##"<div id="JobBulletin"><h1 id="JobBulletinTitle">Engineer</h1><span id="JobBulletinNum">26-2442-001</span><table class="DetailTable"><tr><th>Date Opened</th><td>12/14/2026 08:00:00 AM</td></tr><tr><th>Filing Deadline</th><td>1/8/2027 4:00:00 PM</td></tr><tr><th>Location</th><td>Los Angeles</td></tr><tr><th>Salary</th><td>$100,000</td></tr><tr><th>Job Type</th><td>Open &amp; Promotional (Dual)</td></tr></table><div class="Controls"><a href="#ClickToApply">Apply</a></div><div id="JobBulletinBody"><h2>Qualifications</h2><p>Maintain complex technical systems and design new ones.</p></div><a id="ClickToApply"></a><table class="ApplyPanel"><tr><td><button onclick="top.location='https://www.jobapscloud.com/LACCD/newregpages/termsofuse.asp?RecruitNum1=26&amp;RecruitNum2=2442&amp;RecruitNum3=001'">Apply Online</button></td></tr></table></div>"##.into()
    }
    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-29T04:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }
    #[test]
    fn jobaps_external_count_and_identity() {
        let html = fixture_list();
        let rows = listing(&html, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "26-2442-001");
        assert_eq!(detect(&rows[0].url).unwrap().1, BOARD);
        assert!(detect(&rows[0].apply).is_none());
        assert!(listing(
            &html.replace("Jobs Open To All (1)", "Jobs Open To All (2)"),
            10
        )
        .is_err());
        assert!(listing(&html.replace("\"noapply\":\"0\"", "\"noapply\":\"1\""), 10).is_err());
        assert!(listing(&html.replace("RecruitNum3=001", "RecruitNum3=002"), 10).is_err());
        assert!(listing(&html, 0).is_err());
    }
    #[test]
    fn jobaps_detail_application_and_deadline() {
        let rows = listing(&fixture_list(), 10).unwrap();
        let row = &rows[0];
        let html = fixture_detail();
        let j = detail(row, &html, now()).unwrap();
        assert_eq!(j.external_id, "26-2442-001");
        assert!(detail(
            row,
            &html.replace("Open &amp; Promotional (Dual)", "Open and Promotional"),
            now()
        )
        .is_ok());
        assert!(j.description.contains("Qualifications"));
        assert!(detail(
            row,
            &html.replace("Open &amp; Promotional (Dual)", "Promotional Only"),
            now()
        )
        .is_err());
        assert!(detail(row, &html.replace("1/8/2027", "1/7/2027"), now()).is_err());
        assert!(detail(
            row,
            &html.replace("RecruitNum3=001", "RecruitNum3=002"),
            now()
        )
        .is_err());
        assert!(detail(row, &html.replace("Apply Online", "Closed"), now()).is_err());
        assert!(detail(row, &html.replace("12/14/2026", "12/31/2026"), now()).is_err());
        assert!(deadline_check("12/20/2026", "12/20/2026 4:00:00 PM", now()).is_err());
        assert!(deadline_check("Continuous", "Continuous", now()).is_ok());
    }
    #[tokio::test]
    #[ignore = "live public JobAps board"]
    async fn live_jobaps_laccd() {
        use crate::{
            browser::BrowserPool,
            config::{AppPaths, RuntimeConfig},
            db::Db,
            model::{AtsKind, FetchMode, TenantDraft},
            scanner::Scanner,
        };
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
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
        cfg.per_host_concurrency = 1;
        cfg.min_host_delay = std::time::Duration::from_secs(2);
        cfg.max_generic_jobs = 25;
        let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
        let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
        let scanner = Scanner::new(db.clone(), http, browser, cfg);
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: "jobaps-laccd".into(),
                careers_url: BOARD.into(),
                company_name: Some("Los Angeles Community College District".into()),
                company_domain: None,
                discovered_from: "live-jobaps".into(),
                fetch_mode: FetchMode::Http,
                metadata: Value::Null,
            })
            .unwrap();
        let r = scanner.scan_tenant(tenant).await;
        eprintln!(
            "{}: {} jobs, {} changed, {:?}; {:?}",
            r.tenant_key, r.jobs_seen, r.jobs_changed, r.transport, r.error
        );
        assert!(r.error.is_none() && r.jobs_seen > 0);
    }
}
