//! ACCO's first-party Oracle-synchronized, Pasadena-scoped public job board.
//! Follow only its advertised pagination and validate every listed detail.
use crate::{
    extract::strip_html,
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use chrono::NaiveDate;
use scraper::{ElementRef, Html, Selector};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

const BOARD: &str = "https://www.accoes.com/jobs/?jbl=Pasadena%2C+CA";
const PLACE: &str = "Pasadena, CA";
const FULL_PLACE: &str = "Pasadena, CA, United States";
fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("static CSS")
}
fn text(e: ElementRef<'_>) -> String {
    e.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn acco_origin(u: &Url) -> bool {
    validate_public_url(u).is_ok() && u.host_str() == Some("www.accoes.com")
}
fn board_page(u: &Url, expected: usize) -> bool {
    if !acco_origin(u) || u.path() != "/jobs/" || u.fragment().is_some() {
        return false;
    }
    let p = u.query_pairs().collect::<Vec<_>>();
    p.iter().filter(|(k, v)| k == "jbl" && v == PLACE).count() == 1
        && (if expected == 1 {
            p.len() == 1
        } else {
            p.len() == 2
                && p.iter()
                    .any(|(k, v)| k == "jbpage" && v == &expected.to_string())
        })
}
pub(crate) fn detect(u: &Url) -> Option<(String, String)> {
    board_page(u, 1).then(|| ("acco-pasadena".into(), BOARD.into()))
}
fn role_url(u: &Url) -> bool {
    acco_origin(u)
        && u.query().is_none()
        && u.fragment().is_none()
        && u.path_segments().is_some_and(|p| {
            let p = p.filter(|v| !v.is_empty()).collect::<Vec<_>>();
            p.len() == 2
                && p[0] == "jobs"
                && !p[1].is_empty()
                && p[1].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
#[derive(Debug, Clone)]
struct Row {
    url: Url,
    title: String,
    locations: Vec<String>,
    category: String,
    posted: NaiveDate,
}
struct Page {
    rows: Vec<Row>,
    total: usize,
    next: Option<Url>,
}
fn parse_date(s: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%B %e, %Y").context("invalid ACCO posted date")
}
fn listing(url: &Url, html: &str, number: usize, cap: usize) -> Result<Page> {
    ensure!(board_page(url, number), "ACCO listing changed scope");
    let doc = Html::parse_document(html);
    let scope = doc
        .select(&sel(".jb-filters input[name=jbl]"))
        .collect::<Vec<_>>();
    ensure!(
        scope.len() == 1 && scope[0].value().attr("value") == Some(PLACE),
        "ACCO listing missing exact Pasadena filter"
    );
    let total = text(
        doc.select(&sel("#entire-jobs-board strong"))
            .next()
            .context("ACCO total missing")?,
    )
    .parse::<usize>()
    .context("ACCO total invalid")?;
    ensure!(
        total > 0 && total <= cap,
        "ACCO board count {total} outside verified bounds"
    );
    let current = doc
        .select(&sel(".page-numbers.current"))
        .map(text)
        .collect::<Vec<_>>();
    if !current.is_empty() {
        ensure!(current == [number.to_string()], "ACCO unexpected page");
    }
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    let tables = doc.select(&sel(".jb-table tbody")).collect::<Vec<_>>();
    ensure!(tables.len() == 1, "ACCO listing table missing or ambiguous");
    for tr in tables[0].select(&sel("tr")) {
        let cells = tr.select(&sel("td")).collect::<Vec<_>>();
        ensure!(cells.len() == 4, "unknown ACCO row shape");
        let links = cells[0].select(&sel("a[href]")).collect::<Vec<_>>();
        ensure!(links.len() == 1, "ACCO ambiguous job link");
        let role = url.join(links[0].value().attr("href").unwrap())?;
        ensure!(
            role_url(&role) && seen.insert(role.to_string()),
            "invalid or duplicate ACCO role URL"
        );
        let title = text(links[0]);
        let category = text(cells[2]);
        let posted = parse_date(&text(cells[3]))?;
        let mut locations = cells[1]
            .select(&sel(".jb-location-tooltip-list > span"))
            .map(text)
            .collect::<Vec<_>>();
        if locations.is_empty() {
            locations.push(text(cells[1]));
        }
        ensure!(
            !title.is_empty()
                && !category.is_empty()
                && locations.iter().any(|l| l == FULL_PLACE)
                && locations.iter().all(|l| !l.is_empty()),
            "ACCO row does not establish Pasadena location"
        );
        rows.push(Row {
            url: role,
            title,
            locations,
            category,
            posted,
        });
    }
    ensure!(
        !rows.is_empty() && rows.len() <= total,
        "ACCO empty/incomplete listing"
    );
    let nexts = doc
        .select(&sel("a.next.page-numbers[href]"))
        .collect::<Vec<_>>();
    ensure!(nexts.len() <= 1, "ambiguous ACCO next link");
    let next = if let Some(a) = nexts.first() {
        let next = url.join(a.value().attr("href").unwrap())?;
        ensure!(
            board_page(&next, number + 1),
            "ACCO next link changes filter or skips page"
        );
        Some(next)
    } else {
        None
    };
    Ok(Page { rows, total, next })
}
fn next_element(h: ElementRef<'_>) -> Option<ElementRef<'_>> {
    let mut n = h.next_sibling();
    while let Some(node) = n {
        if let Some(el) = ElementRef::wrap(node) {
            return Some(el);
        }
        n = node.next_sibling();
    }
    None
}
fn detail(row: &Row, final_url: &Url, html: &str) -> Result<JobDraft> {
    ensure!(&row.url == final_url, "ACCO detail redirected");
    let doc = Html::parse_document(html);
    let canonical = doc
        .select(&sel("link[rel=canonical][href]"))
        .collect::<Vec<_>>();
    ensure!(
        canonical.len() == 1
            && final_url.join(canonical[0].value().attr("href").unwrap())? == row.url,
        "ACCO canonical mismatch"
    );
    let headings = doc.select(&sel(".entry h1")).map(text).collect::<Vec<_>>();
    ensure!(
        headings == [row.title.clone()],
        "ACCO detail title mismatch"
    );
    let headings = doc.select(&sel(".entry h2")).collect::<Vec<_>>();
    let desc = headings
        .iter()
        .filter(|h| text(**h) == "Job Description")
        .collect::<Vec<_>>();
    ensure!(
        desc.len() == 1,
        "ACCO description heading missing or ambiguous"
    );
    let body = next_element(**desc.first().unwrap()).context("ACCO missing description body")?;
    ensure!(
        body.value().name() == "div",
        "ACCO description container invalid"
    );
    let mut description = strip_html(&body.inner_html());
    // Some Oracle-sync posts advertise a location/work arrangement in a
    // separate Overview paragraph above Job Description. Preserve it.
    let overview = headings
        .iter()
        .filter(|h| text(**h) == "Overview")
        .collect::<Vec<_>>();
    ensure!(overview.len() <= 1, "ACCO multiple overview headings");
    if let Some(h) = overview.first() {
        let p = next_element(**h).context("ACCO missing overview")?;
        ensure!(p.value().name() == "p", "ACCO unknown overview container");
        let overview = text(p);
        ensure!(!overview.is_empty(), "ACCO blank overview");
        description = format!("{overview}\n\n{description}");
    }
    ensure!(
        description.split_whitespace().count() >= 20,
        "ACCO description missing or incomplete"
    );
    let mut meta = BTreeMap::new();
    let mut detail_locations: Option<Vec<String>> = None;
    for item in doc.select(&sel(".job_meta_data .meta_data .row")) {
        let label = text(
            item.select(&sel("strong"))
                .next()
                .context("ACCO field label")?,
        );
        if label == "Available Locations:" || label == "Location:" {
            let locations = if label == "Available Locations:" {
                item.select(&sel(".job-location-list > li"))
                    .map(text)
                    .collect::<Vec<_>>()
            } else {
                vec![text(
                    item.select(&sel(".num"))
                        .next()
                        .context("ACCO location value")?,
                )]
            };
            ensure!(
                detail_locations.is_none()
                    && !locations.is_empty()
                    && locations.iter().all(|l| !l.is_empty()),
                "ACCO duplicate or empty locations"
            );
            detail_locations = Some(locations);
            continue;
        }
        let val = text(
            item.select(&sel(".num"))
                .next()
                .context("ACCO field value")?,
        );
        ensure!(
            !val.is_empty() && meta.insert(label, val).is_none(),
            "ACCO duplicate or empty field"
        );
    }
    let locations = detail_locations.context("ACCO location missing")?;
    let dloc: BTreeSet<_> = locations.iter().collect();
    let lloc: BTreeSet<_> = row.locations.iter().collect();
    ensure!(
        dloc.len() == locations.len() && lloc.len() == row.locations.len() && dloc == lloc,
        "ACCO detail locations disagree with list"
    );
    let id = meta
        .get("Job Identification:")
        .context("ACCO missing Oracle requisition")?;
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "ACCO invalid requisition"
    );
    let category = meta.get("Job Category:").context("ACCO category missing")?;
    let posted = parse_date(meta.get("Posted Date:").context("ACCO date missing")?)?;
    ensure!(
        category.eq_ignore_ascii_case(&row.category) && posted == row.posted,
        "ACCO detail disagrees with listing scope/category/date: {} / {} vs {} / {}",
        row.category,
        row.posted,
        category,
        posted
    );
    let mut apply_urls = BTreeSet::new();
    for a in doc.select(&sel(".job_meta_data a[href], .entry a[href]")) {
        if text(a) != "Apply Now" {
            continue;
        }
        let apply = final_url.join(a.value().attr("href").unwrap())?;
        let path = format!("/hcmUI/CandidateExperience/en/sites/CX_1/job/{id}/apply/email");
        ensure!(
            validate_public_url(&apply).is_ok()
                && apply.host_str() == Some("ekkt.fa.us2.oraclecloud.com")
                && apply.path() == path
                && apply.query().is_none()
                && apply.fragment().is_none(),
            "ACCO invalid Oracle application destination"
        );
        apply_urls.insert(apply.to_string());
    }
    ensure!(
        apply_urls.len() == 1,
        "ACCO absent or ambiguous active Apply Now"
    );
    Ok(JobDraft {
        external_id: id.clone(),
        canonical_url: final_url.to_string(),
        apply_url: apply_urls.into_iter().next().unwrap(),
        company: "ACCO Engineered Systems".into(),
        title: row.title.clone(),
        description,
        location: Some(locations.join("; ")),
        remote: None,
        department: Some(category.clone()),
        employment_type: meta.get("Job Schedule:").cloned(),
        compensation: None,
        published_at: Some(posted.to_string()),
        raw: serde_json::json!({"surface":"acco-oracle-first-party","scope":PLACE,"requisition":id,"locations":row.locations}),
    })
}
pub(crate) async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    cap: usize,
    page_cap: usize,
) -> Result<Option<Vec<JobDraft>>> {
    let start = Url::parse(&tenant.careers_url)?;
    if detect(&start).is_none() {
        return Ok(None);
    }
    let mut url = start;
    let mut rows = Vec::new();
    let mut total = None;
    let mut seen = BTreeSet::new();
    for n in 1..=page_cap {
        let r = http.get_text(url.as_str(), FetchOptions::html()).await?;
        let page = listing(&Url::parse(&r.final_url)?, &r.body, n, cap)?;
        ensure!(
            *total.get_or_insert(page.total) == page.total,
            "ACCO advertised count changed"
        );
        for row in page.rows {
            ensure!(
                seen.insert(row.url.to_string()),
                "ACCO duplicate role across pages"
            );
            rows.push(row);
        }
        ensure!(rows.len() <= page.total, "ACCO too many rows");
        if let Some(next) = page.next {
            ensure!(
                n < page_cap && rows.len() < page.total,
                "ACCO page cap or extra pagination"
            );
            url = next;
        } else {
            ensure!(rows.len() == page.total, "ACCO incomplete listing");
            break;
        }
    }
    ensure!(total == Some(rows.len()), "ACCO incomplete snapshot");
    let mut jobs = Vec::new();
    let mut ids = BTreeSet::new();
    // HttpFetcher enforces the employer's robots Crawl-delay (10s observed).
    for row in rows {
        let r = http
            .get_text(row.url.as_str(), FetchOptions::html())
            .await?;
        let job = detail(&row, &Url::parse(&r.final_url)?, &r.body)
            .with_context(|| format!("ACCO detail {}", row.url))?;
        ensure!(
            ids.insert(job.external_id.clone()),
            "ACCO duplicate Oracle requisition"
        );
        jobs.push(job);
    }
    Ok(Some(jobs))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn list_html() -> String {
        r#"<div class="jb-filters"><input name="jbl" value="Pasadena, CA"></div><section id="entire-jobs-board"><strong>1</strong><table class="jb-table"><tbody><tr><td><a href="/jobs/devops/">Engineer</a></td><td>Pasadena, CA, United States</td><td>IT</td><td>December 22, 2026</td></tr></tbody></table></section>"#.into()
    }
    fn detail_html() -> String {
        format!(
            r#"<link rel="canonical" href="https://www.accoes.com/jobs/devops/"><div class="entry"><h1>Engineer</h1><h2>Job Description</h2><div><p>{}</p></div><a href="https://ekkt.fa.us2.oraclecloud.com/hcmUI/CandidateExperience/en/sites/CX_1/job/7154/apply/email">Apply Now</a></div><div class="job_meta_data"><div class="meta_data"><div class="row"><strong>Job Identification:</strong><span class="num">7154</span></div><div class="row"><strong>Location:</strong><span class="num">Pasadena, CA, United States</span></div><div class="row"><strong>Posted Date:</strong><span class="num">December 22, 2026</span></div><div class="row"><strong>Job Category:</strong><span class="num">IT</span></div></div></div>"#,
            "Software systems and automation engineer develops reliable production tools. "
                .repeat(5)
        )
    }
    #[test]
    fn acco_scope_title_and_apply() {
        let u = Url::parse(BOARD).unwrap();
        let p = listing(&u, &list_html(), 1, 100).unwrap();
        let r = &p.rows[0];
        let h = detail_html();
        let j = detail(r, &r.url, &h).unwrap();
        assert_eq!(j.external_id, "7154");
        assert_eq!(j.location.as_deref(), Some(FULL_PLACE));
        let overview = h.replace(
            "<h2>Job Description</h2>",
            "<h2>Overview</h2><p>Four days onsite.</p><h2>Job Description</h2>",
        );
        assert!(detail(r, &r.url, &overview)
            .unwrap()
            .description
            .starts_with("Four days onsite."));

        let mut multi = r.clone();
        multi.locations.push("Concord, CA, United States".into());
        let mh = h.replace("<strong>Location:</strong><span class=\"num\">Pasadena, CA, United States</span>", "<strong>Available Locations:</strong><ul class=\"job-location-list\"><li>Pasadena, CA, United States</li><li>Concord, CA, United States</li></ul>");
        assert!(detail(&multi, &r.url, &mh).is_ok());
        assert!(detail(r, &r.url, &mh).is_err());

        assert!(detail(r, &r.url, &h.replace(">IT</span>", ">It</span>")).is_ok());
        for invalid in [
            h.replace("7154/apply", "9999/apply"),
            h.replace("Apply Now", "Posting closed"),
            h.replace("Engineer</h1>", "Other</h1>"),
            h.replace("Pasadena, CA, United States", "Phoenix, AZ, United States"),
        ] {
            assert!(detail(r, &r.url, &invalid).is_err());
        }
        assert!(listing(
            &u,
            &list_html().replace("value=\"Pasadena, CA\"", "value=\"Phoenix, AZ\""),
            1,
            100
        )
        .is_err());
        assert!(listing(
            &u,
            &list_html().replace("<strong>1</strong>", "<strong>500</strong>"),
            1,
            100
        )
        .is_err());
    }
    #[test]
    #[ignore = "validates captured public pages in a supplied local fixture directory"]
    fn acco_captured_public_pages() {
        let dir = std::path::PathBuf::from(std::env::var("JOBDISCO_ACCO_FIXTURE_DIR").unwrap());
        let p1 = listing(
            &Url::parse(BOARD).unwrap(),
            &std::fs::read_to_string(dir.join("acco_pasadena.html")).unwrap(),
            1,
            100,
        )
        .unwrap();
        let p2 = listing(
            p1.next.as_ref().unwrap(),
            &std::fs::read_to_string(dir.join("acco_pasadena_2.html")).unwrap(),
            2,
            100,
        )
        .unwrap();
        let rows = p1.rows.into_iter().chain(p2.rows).collect::<Vec<_>>();
        assert_eq!(rows.len(), p1.total);
        assert_eq!(p1.total, p2.total);
        assert_eq!(
            rows.iter()
                .map(|r| r.url.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            rows.len()
        );
        let r = rows
            .iter()
            .find(|r| r.url.path() == "/jobs/devops-automation-engineer/")
            .unwrap();
        let j = detail(
            r,
            &r.url,
            &std::fs::read_to_string(dir.join("acco_detail.html")).unwrap(),
        )
        .unwrap();
        assert_eq!(j.external_id, "7154");
        if let Ok(multi) = std::fs::read_to_string(dir.join("acco_multi.html")) {
            let row = rows
                .iter()
                .find(|r| r.url.path() == "/jobs/supervisor-virtual-construction-hydronics/")
                .unwrap();
            let parsed = detail(row, &row.url, &multi).unwrap();
            assert_eq!(parsed.external_id, "6844");
            assert_eq!(row.locations.len(), 22);
        }
        if let Ok(analyst) = std::fs::read_to_string(dir.join("acco_analyst.html")) {
            let row = rows
                .iter()
                .find(|r| r.url.path() == "/jobs/oracle-hcm-senior-cloud-functional-analyst/")
                .unwrap();
            let job = detail(row, &row.url, &analyst).unwrap();
            assert_eq!(job.external_id, "6736");
            assert!(job
                .description
                .starts_with("This position is four days onsite"));
        }

        println!(
            "ACCO {} unique public listing links; one detail {} matched",
            rows.len(),
            j.title
        );
    }
    #[tokio::test]
    #[ignore = "live public-only isolated scan, honors 10s employer crawl delay; takes ~10 minutes"]
    async fn live_acco_pasadena() {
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
        cfg.global_concurrency = 1;
        cfg.per_host_concurrency = 1;
        cfg.min_host_delay = std::time::Duration::from_secs(10);
        cfg.max_generic_jobs = 100;
        cfg.max_generic_pages = 5;
        let scanner = Scanner::new(
            db.clone(),
            HttpFetcher::new(db.clone(), cfg.clone()).unwrap(),
            BrowserPool::new(paths, db.clone(), 1).unwrap(),
            cfg,
        );
        let t = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: "acco-pasadena-test".into(),
                careers_url: BOARD.into(),
                company_domain: Some("accoes.com".into()),
                company_name: Some("ACCO Engineered Systems".into()),
                discovered_from: "test".into(),
                fetch_mode: FetchMode::Http,
                metadata: serde_json::Value::Null,
            })
            .unwrap();
        let receipt = scanner.scan_tenant(t).await;
        println!("{receipt:?}");
        assert!(receipt.error.is_none() && receipt.jobs_seen > 0);
    }
}
