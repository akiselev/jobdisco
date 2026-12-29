//! District-scoped public EDJOIN anonymous portal listing + posting detail.
use crate::{
    extract::strip_html,
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeSet;
use url::Url;

const HOST: &str = "www.edjoin.org";
#[derive(Clone, Copy)]
struct District {
    slug: &'static str,
    id: u64,
    name: &'static str,
}
const DISTRICTS: [District; 2] = [
    District {
        slug: "pasadenaunified",
        id: 311,
        name: "Pasadena Unified School District",
    },
    District {
        slug: "spusd",
        id: 307,
        name: "South Pasadena Unified School District",
    },
];
fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("static selector")
}
fn compact(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn text(e: scraper::ElementRef<'_>) -> String {
    compact(&e.text().collect::<Vec<_>>().join(" "))
}
fn scope(u: &Url) -> Option<District> {
    if validate_public_url(u).is_err()
        || u.host_str() != Some(HOST)
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return None;
    }
    DISTRICTS
        .into_iter()
        .find(|d| u.path().trim_matches('/').eq_ignore_ascii_case(d.slug))
}
pub(crate) fn detect(u: &Url) -> Option<(String, String)> {
    let d = scope(u)?;
    Some((
        format!("edjoin-{}", d.id),
        format!("https://{HOST}/{}", d.slug),
    ))
}
fn verify_portal(d: District, u: &Url, html: &str) -> Result<()> {
    ensure!(
        scope(u).is_some_and(|x| x.id == d.id),
        "EDJOIN portal scope changed"
    );
    let doc = Html::parse_document(html);
    let title = doc
        .select(&sel("title"))
        .next()
        .context("EDJOIN missing portal title")?;
    ensure!(
        text(title) == format!("{} Job Portal", d.name),
        "EDJOIN district title mismatch"
    );
    let marker = format!("var districtID = {};", d.id);
    let name = format!("var district = '{}';", d.name);
    ensure!(
        doc.select(&sel("script:not([src])")).any(|e| {
            let s = e.text().collect::<String>();
            s.contains(&marker)
                && s.contains(&name)
                && s.contains("var loginID = 0;")
                && s.contains("var catID = 0;")
        }),
        "EDJOIN missing anonymous, unfiltered district identity"
    );
    ensure!(
        doc.select(&sel("script[src]")).any(|e| e
            .value()
            .attr("src")
            .is_some_and(|s| s.starts_with("/bundles/portal?"))),
        "EDJOIN public portal frontend missing"
    );
    let template = doc
        .select(&sel("#jobs-template"))
        .next()
        .context("EDJOIN listing template missing")?
        .text()
        .collect::<String>();
    ensure!(
        template.contains("/Home/JobPosting/<%- item.postingID %>"),
        "EDJOIN detail URL template changed"
    );
    Ok(())
}
fn list_url(d: District, n: usize) -> String {
    format!(
        "https://{HOST}/Home/LoadJobsPortalList?rows=10&page={n}&catID=0&districtID={}",
        d.id
    )
}
fn to_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}
fn str_field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("EDJOIN missing {k}"))
}
fn ms_date(s: &str) -> Result<DateTime<Utc>> {
    let ms = s
        .strip_prefix("/Date(")
        .and_then(|x| x.strip_suffix(")/"))
        .context("unexpected EDJOIN date format")?
        .parse::<i64>()?;
    DateTime::from_timestamp_millis(ms).context("invalid EDJOIN date")
}
#[derive(Debug, Clone)]
struct Row {
    id: u64,
    title: String,
    city: String,
    posted: DateTime<Utc>,
    deadline: DateTime<Utc>,
    flag: String,
    kind: Option<String>,
}
struct Page {
    rows: Vec<Row>,
    total: usize,
    pages: usize,
}
fn parse_list(d: District, n: usize, j: &Value, max: usize) -> Result<Page> {
    let search = &j["search"];
    ensure!(
        to_u64(&search["districtID"]) == Some(d.id)
            && to_u64(&search["catID"]) == Some(0)
            && to_u64(&search["ApplicantID"]) == Some(0)
            && to_u64(&search["rows"]) == Some(10)
            && to_u64(&search["page"]) == Some(n as u64)
            && search["sort"].as_str() == Some("postingDate")
            && search["order"].as_str() == Some("desc"),
        "EDJOIN listing scope/anonymous page mismatch"
    );
    let total = to_u64(&j["totalRecords"]).context("EDJOIN totalRecords missing")? as usize;
    let pages = to_u64(&j["totalPages"]).context("EDJOIN totalPages missing")? as usize;
    ensure!(
        total > 0 && total <= max && pages == total.div_ceil(10) && n <= pages,
        "EDJOIN unknown empty or cap/count mismatch"
    );
    let data = j["data"].as_array().context("EDJOIN missing records")?;
    ensure!(
        data.len() == (total - (n - 1) * 10).min(10)
            && to_u64(&j["displayRecords"]) == Some(data.len() as u64),
        "EDJOIN incomplete page"
    );
    let mut ids = BTreeSet::new();
    let mut rows = Vec::new();
    for r in data {
        let id = to_u64(&r["postingID"]).context("EDJOIN posting ID missing")?;
        let title = compact(str_field(r, "positionTitle")?);
        let city = compact(str_field(r, "city")?);
        ensure!(
            id > 0
                && ids.insert(id)
                && str_field(r, "districtName")? == d.name
                && r["onlineApp"].as_bool() == Some(true),
            "EDJOIN invalid district row / non-online application / duplicate"
        );
        let posted = ms_date(str_field(r, "postingDate")?)?;
        let deadline = ms_date(str_field(r, "displayUntil")?)?;
        let flag = str_field(r, "displayFlag")?.to_owned();
        ensure!(
            matches!(flag.as_str(), "By Date" | "Until Filled" | "Continuous"),
            "EDJOIN unknown posting deadline status"
        );
        rows.push(Row {
            id,
            title,
            city,
            posted,
            deadline,
            flag,
            kind: r["FullTimePartTime"].as_str().map(str::to_owned),
        });
    }
    Ok(Page { rows, total, pages })
}
fn detail(d: District, row: &Row, u: &Url, html: &str, now: DateTime<Utc>) -> Result<JobDraft> {
    let expected = Url::parse(&format!("https://{HOST}/Home/JobPosting/{}", row.id))?;
    ensure!(u == &expected, "EDJOIN posting redirect/scope changed");
    let doc = Html::parse_document(html);
    let canonical = doc
        .select(&sel("link[rel=canonical][href]"))
        .collect::<Vec<_>>();
    ensure!(
        canonical.len() == 1 && u.join(canonical[0].value().attr("href").unwrap())? == expected,
        "EDJOIN canonical mismatch"
    );
    let title = doc
        .select(&sel(".contain h2"))
        .any(|e| text(e) == format!("{} at {}", row.title, d.name) || text(e) == row.title);
    ensure!(title, "EDJOIN visible title mismatch");
    let mut jobs = Vec::new();
    for s in doc.select(&sel("script[type='application/ld+json']")) {
        if let Ok(v) = serde_json::from_str::<Value>(&s.text().collect::<String>()) {
            if v["@type"].as_str() == Some("JobPosting") {
                jobs.push(v)
            }
        }
    }
    ensure!(jobs.len() == 1, "EDJOIN missing/ambiguous JobPosting");
    let j = &jobs[0];
    let org = &j["hiringOrganization"];
    ensure!(
        to_u64(&j["identifier"]["value"]) == Some(row.id)
            && j["identifier"]["name"].as_str() == Some(d.name)
            && org["name"].as_str() == Some(d.name)
            && scope(&Url::parse(str_field(org, "sameAs")?)?).is_some_and(|x| x.id == d.id)
            && compact(str_field(j, "title")?) == row.title,
        "EDJOIN detail identity mismatch"
    );
    ensure!(
        j["directApply"].as_bool() == Some(true)
            && doc
                .select(&sel("button#btnapply"))
                .any(|e| text(e) == "APPLY"
                    && e.value().attr("disabled").is_none()
                    && e.value().attr("aria-disabled") != Some("true")
                    && !e
                        .value()
                        .attr("style")
                        .is_some_and(|s| s.replace(' ', "").contains("display:none"))),
        "EDJOIN no public Apply control"
    );
    let posted = DateTime::parse_from_rfc3339(str_field(j, "datePosted")?)?.with_timezone(&Utc);
    let deadline = DateTime::parse_from_rfc3339(str_field(j, "validThrough")?)?.with_timezone(&Utc);
    ensure!(
        // The list encodes the California calendar date as UTC midnight,
        // whereas detail JSON-LD encodes the actual UTC instant at local midnight.
        posted.date_naive() == row.posted.date_naive()
            && matches!((posted - row.posted).num_seconds(), 0 | 25200 | 28800)
            && deadline == row.deadline
            && posted <= now
            && deadline > now,
        "EDJOIN posting date/deadline mismatch or closed"
    );
    let desc = strip_html(str_field(j, "description")?);
    ensure!(
        desc.split_whitespace().count() >= 20,
        "EDJOIN description too short"
    );
    let loc = j["jobLocation"]
        .as_array()
        .context("EDJOIN job location missing")?;
    let mut cities = BTreeSet::new();
    let mut found = false;
    for x in loc {
        let a = &x["address"];
        let city = str_field(a, "addressLocality")?;
        let region = str_field(a, "addressRegion")?;
        found |= city.eq_ignore_ascii_case(&row.city);
        cities.insert(format!("{city}, {region}"));
    }
    ensure!(found && !cities.is_empty(), "EDJOIN location mismatch");
    let salary = j.get("baseSalary").and_then(|s| {
        let currency = s["currency"].as_str()?;
        let v = &s["value"];
        let unit = v["unitText"].as_str()?;
        let amount =
            if let (Some(min), Some(max)) = (v["minValue"].as_f64(), v["maxValue"].as_f64()) {
                format!("{min}–{max}")
            } else {
                v["value"].as_f64()?.to_string()
            };
        Some(format!("{currency} {amount} / {unit}"))
    });
    Ok(JobDraft {
        external_id: row.id.to_string(),
        canonical_url: expected.to_string(),
        apply_url: expected.to_string(),
        company: d.name.into(),
        title: row.title.clone(),
        description: desc,
        location: Some(cities.into_iter().collect::<Vec<_>>().join("; ")),
        remote: None,
        department: None,
        employment_type: row.kind.clone(),
        compensation: salary,
        published_at: Some(posted.to_rfc3339()),
        raw: serde_json::json!({"surface":"edjoin-public","district_id":d.id,"posting_id":row.id,"deadline":deadline.to_rfc3339(),"deadline_type":row.flag}),
    })
}
pub(crate) async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    cap: usize,
    max_pages: usize,
) -> Result<Option<Vec<JobDraft>>> {
    let portal = Url::parse(&tenant.careers_url)?;
    let Some(d) = scope(&portal) else {
        return Ok(None);
    };
    let r = http.get_text(portal.as_str(), FetchOptions::html()).await?;
    verify_portal(d, &Url::parse(&r.final_url)?, &r.body)?;
    let mut rows = Vec::new();
    let mut ids = BTreeSet::new();
    let mut expected = None;
    for n in 1..=max_pages {
        let url = list_url(d, n);
        let r = http
            .get_text(
                &url,
                FetchOptions {
                    robots: true,
                    ..FetchOptions::api()
                },
            )
            .await?;
        ensure!(
            Url::parse(&r.final_url)? == Url::parse(&url)?,
            "EDJOIN listing endpoint redirect"
        );
        let j: Value = serde_json::from_str(&r.body).context("EDJOIN public list JSON")?;
        let page = parse_list(d, n, &j, cap)?;
        ensure!(
            page.pages <= max_pages
                && *expected.get_or_insert((page.total, page.pages)) == (page.total, page.pages),
            "EDJOIN totals changed or cap reached"
        );
        for row in page.rows {
            ensure!(ids.insert(row.id), "EDJOIN repeated posting across pages");
            rows.push(row);
        }
        if n == page.pages {
            break;
        }
    }
    ensure!(
        expected.is_some_and(|(total, _)| total == rows.len()),
        "EDJOIN incomplete inventory"
    );
    let mut jobs = Vec::new();
    for row in rows {
        let u = format!("https://{HOST}/Home/JobPosting/{}", row.id);
        let r = http.get_text(&u, FetchOptions::html()).await?;
        jobs.push(
            detail(d, &row, &Url::parse(&r.final_url)?, &r.body, Utc::now())
                .with_context(|| format!("EDJOIN posting {}", row.id))?,
        );
    }
    Ok(Some(jobs))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edjoin_scope_and_counts() {
        let d = DISTRICTS[0];
        let j = serde_json::json!({"search":{"districtID":"311","catID":"0","ApplicantID":0,"rows":10,"page":1,"sort":"postingDate","order":"desc"},"totalRecords":1,"totalPages":1,"displayRecords":1,"data":[{"postingID":123,"positionTitle":"Engineer","districtName":d.name,"city":"Pasadena","onlineApp":true,"postingDate":"/Date(1797811200000)/","displayUntil":"/Date(1799362800000)/","displayFlag":"By Date"}]});
        assert_eq!(parse_list(d, 1, &j, 10).unwrap().rows[0].id, 123);
        assert!(parse_list(DISTRICTS[1], 1, &j, 10).is_err());
        assert!(parse_list(d, 2, &j, 10).is_err());
        let mut bad = j.clone();
        bad["totalRecords"] = 2.into();
        assert!(parse_list(d, 1, &bad, 10).is_err());
        assert!(detect(
            &Url::parse("https://www.edjoin.org/pasadenaunified?districtID=1").unwrap()
        )
        .is_none());
    }
    #[test]
    #[ignore = "uses captured public employer pages; specify EDJOIN_FIXTURE_DIR"]
    fn captured_edjoin() {
        let dir = std::path::PathBuf::from(std::env::var("EDJOIN_FIXTURE_DIR").unwrap());
        let d = DISTRICTS[0];
        verify_portal(
            d,
            &Url::parse("https://www.edjoin.org/pasadenaunified").unwrap(),
            &std::fs::read_to_string(dir.join("edjoin.html")).unwrap(),
        )
        .unwrap();
        let mut rows = Vec::new();
        for (n, file) in [
            "portal-list.json",
            "portal-list-2.json",
            "portal-list-3.json",
        ]
        .into_iter()
        .enumerate()
        {
            let j =
                serde_json::from_str(&std::fs::read_to_string(dir.join(file)).unwrap()).unwrap();
            rows.extend(parse_list(d, n + 1, &j, 100).unwrap().rows);
        }
        assert_eq!(rows.len(), 30);
        assert_eq!(rows.iter().map(|r| r.id).collect::<BTreeSet<_>>().len(), 30);
        let row = rows.iter().find(|r| r.id == 2305155).unwrap();
        let u = Url::parse("https://www.edjoin.org/Home/JobPosting/2305155").unwrap();
        let html = std::fs::read_to_string(dir.join("detail.html")).unwrap();
        let job = detail(
            d,
            row,
            &u,
            &html,
            DateTime::parse_from_rfc3339("2026-12-29T04:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        )
        .unwrap();
        assert_eq!(job.external_id, "2305155");
        assert!(job.description.contains("structured cabling"));
        assert_eq!(job.compensation.as_deref(), Some("USD 31.4 / HOUR"));
        assert!(detail(
            d,
            row,
            &u,
            &html.replace("id=\"btnapply\"", "id=\"other\""),
            Utc::now()
        )
        .is_err());
        let d = DISTRICTS[1];
        verify_portal(
            d,
            &Url::parse("https://www.edjoin.org/spusd").unwrap(),
            &std::fs::read_to_string(dir.join("spusd.html")).unwrap(),
        )
        .unwrap();
        let j = serde_json::from_str(&std::fs::read_to_string(dir.join("sp-list.json")).unwrap())
            .unwrap();
        assert_eq!(parse_list(d, 1, &j, 100).unwrap().rows.len(), 10);
        println!(
            "30 PUSD distinct listings and 10 SPUSD; one real detail, strict captured negative"
        );
    }
    #[tokio::test]
    #[ignore = "live bounded isolated EDJOIN scan"]
    async fn live_edjoin() {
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
            db_path: p.join("jobs.sqlite"),
            browser_runtime_dir: p.join("browser"),
            chrome_profile_dir: p.join("profile"),
        };
        let db = Db::open(&paths.db_path).unwrap();
        let mut cfg = RuntimeConfig::load();
        cfg.public_only = true;
        cfg.scheduler_enabled = false;
        cfg.global_concurrency = 1;
        cfg.per_host_concurrency = 1;
        cfg.min_host_delay = std::time::Duration::from_secs(2);
        cfg.max_generic_jobs = 100;
        cfg.max_generic_pages = 5;
        let scanner = Scanner::new(
            db.clone(),
            HttpFetcher::new(db.clone(), cfg.clone()).unwrap(),
            BrowserPool::new(paths, db.clone(), 1).unwrap(),
            cfg,
        );
        for d in DISTRICTS {
            let t = db
                .upsert_tenant(&TenantDraft {
                    ats: AtsKind::Generic,
                    tenant_key: format!("edjoin-{}", d.id),
                    careers_url: format!("https://{HOST}/{}", d.slug),
                    company_domain: None,
                    company_name: Some(d.name.into()),
                    discovered_from: "test".into(),
                    fetch_mode: FetchMode::Http,
                    metadata: Value::Null,
                })
                .unwrap();
            let receipt = scanner.scan_tenant(t).await;
            println!("{receipt:?}");
            assert!(receipt.error.is_none() && receipt.jobs_seen > 0);
        }
    }
}
