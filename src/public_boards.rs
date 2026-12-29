//! Explicit public-site adapters. Only same-origin advertised job links are
//! fetched; completeness is checked before the scanner replaces a snapshot.
use crate::{
    extract::extract_page,
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use scraper::{ElementRef, Html, Selector};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

const FUSER: &str = "https://fuser.studio/careers";
const MAX_SCOPE_JOBS: usize = 100;

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("static CSS")
}
fn text(el: ElementRef<'_>) -> String {
    el.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn body_text(el: ElementRef<'_>) -> String {
    let blocks = selector("p,li,h2,h3,h4");
    let parts: Vec<_> = el
        .select(&blocks)
        .filter(|node| node.select(&blocks).next().is_none())
        .map(text)
        .filter(|s| !s.is_empty())
        .collect();
    let whole = text(el);
    if parts.join(" ") == whole {
        parts.join("\n")
    } else {
        // Do not drop standalone text or introductions outside block tags.
        whole
    }
}
fn same_origin(base: &Url, href: &str) -> Result<Url> {
    let u = base.join(href)?;
    validate_public_url(&u)?;
    ensure!(
        u.origin() == base.origin(),
        "off-origin job or pagination link"
    );
    Ok(u)
}
fn fuser_id(u: &Url) -> Option<String> {
    if u.scheme() != "https"
        || u.host_str() != Some("fuser.studio")
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return None;
    }
    let id = u.path().strip_prefix("/careers/")?;
    let parsed = uuid::Uuid::parse_str(id).ok()?;
    (parsed.to_string() == id).then(|| id.to_owned())
}

fn fuser_links(html: &str, limit: usize) -> Result<BTreeMap<String, Url>> {
    let board = Url::parse(FUSER)?;
    let doc = Html::parse_document(html);
    ensure!(
        doc.select(&selector("a[rel=next]")).next().is_none(),
        "unexpected Fuser pagination"
    );
    let mut result = BTreeMap::new();
    for card in doc.select(&selector("article")) {
        let el = card
            .select(&selector("h2 a[href^='/careers/']"))
            .next()
            .context("missing Fuser job card heading")?;
        let u = same_origin(
            &board,
            el.value().attr("href").context("missing Fuser href")?,
        )?;
        let id = fuser_id(&u).context("unrecognized Fuser job path")?;
        ensure!(!text(el).is_empty(), "empty job card");
        let apply = card
            .select(&selector("a[href^='https://jobs.ashbyhq.com/fuser/']"))
            .next()
            .and_then(|a| a.value().attr("href"))
            .context("missing advertised application form")?;
        ensure!(
            apply.trim_end_matches('/') == format!("https://jobs.ashbyhq.com/fuser/{id}"),
            "job card and apply IDs differ"
        );
        ensure!(result.insert(id, u).is_none(), "duplicate Fuser job card");
    }
    ensure!(
        !result.is_empty() && result.len() <= limit.min(MAX_SCOPE_JOBS),
        "Fuser list empty or exceeds cap"
    );
    Ok(result)
}
fn fuser_detail(url: &Url, html: &str) -> Result<JobDraft> {
    let id = fuser_id(url).context("unrecognized Fuser detail URL")?;
    let mut jobs = extract_page(url.as_str(), html).jobs;
    ensure!(jobs.len() == 1, "expected exactly one Fuser JobPosting");
    let mut job = jobs.remove(0);
    ensure!(
        job.company.eq_ignore_ascii_case("Fuser"),
        "unexpected Fuser employer"
    );
    ensure!(
        fuser_id(&Url::parse(&job.canonical_url)?) == Some(id.clone()),
        "Fuser detail id disagrees with listing"
    );
    ensure!(
        !job.title.trim().is_empty()
            && job.description.split_whitespace().count() >= 40
            && job.location.is_some(),
        "incomplete Fuser job description or location"
    );
    if let Some(raw) = job
        .raw
        .get("description")
        .and_then(serde_json::Value::as_str)
    {
        let fragment = Html::parse_fragment(raw);
        let description = body_text(fragment.root_element());
        if description.split_whitespace().count() >= 40 {
            job.description = description;
        }
    }
    job.external_id = id;
    job.canonical_url = url.to_string();
    // The listing independently identifies the matching Ashby application URL.
    // Record it, never crawl the application form or the denied vendor API.
    job.apply_url = format!("https://jobs.ashbyhq.com/fuser/{}", job.external_id);
    Ok(job)
}

// Explicit bounded local search scopes for these SAP SuccessFactors tenants;
// the generic whole-company feed could contain hundreds of global openings.
#[derive(Debug, Clone)]
struct SapScope {
    start: Url,
    company: &'static str,
}
fn sap_scope(careers: &str) -> Option<SapScope> {
    let u = Url::parse(careers).ok()?;
    if validate_public_url(&u).is_err() {
        return None;
    }
    let (company, path, location) = match u.host_str()? {
        "jobs.teradyne.com" if matches!(u.path(), "/Teradyne/search/" | "/Teradyne/search") => {
            ("Teradyne", "/Teradyne/search/", "Agoura Hills")
        }
        "jobs.ametek.com" if matches!(u.path(), "/" | "/search/" | "/search") => {
            ("AMETEK", "/search/", "Rosemead")
        }
        _ => return None,
    };
    let mut start = u;
    start.set_path(path);
    start.set_query(None);
    start.set_fragment(None);
    start
        .query_pairs_mut()
        .append_pair("q", "")
        .append_pair("locationsearch", location);
    Some(SapScope { start, company })
}
fn sap_id(scope: &SapScope, url: &Url) -> Option<String> {
    if url.origin() != scope.start.origin()
        || validate_public_url(url).is_err()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let prefix = if scope.company == "Teradyne" {
        "/Teradyne/job/"
    } else {
        "/job/"
    };
    let parts = url
        .path()
        .strip_prefix(prefix)?
        .trim_end_matches('/')
        .split('/')
        .collect::<Vec<_>>();
    if parts.len() != 2
        || parts[0].is_empty()
        || parts[1].is_empty()
        || !parts[1].bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(parts[1].to_owned())
}
#[derive(Debug)]
struct SapPage {
    total: usize,
    page: usize,
    pages: usize,
    first: usize,
    last: usize,
    jobs: BTreeMap<String, Url>,
    next: Option<Url>,
}
fn sap_page(scope: &SapScope, current: &Url, html: &str, limit: usize) -> Result<SapPage> {
    let doc = Html::parse_document(html);
    let table = doc
        .select(&selector("table#searchresults[aria-label]"))
        .next()
        .context("missing SuccessFactors results table")?;
    let label = table.value().attr("aria-label").context("missing count")?;
    let re = regex::Regex::new(r"Page (\d+) of (\d+), Results (\d+) to (\d+) of (\d+)$")?;
    let cap = re
        .captures(label)
        .context("missing trustworthy pagination count")?;
    let n =
        |i: usize| -> Result<usize> { Ok(cap.get(i).context("missing count")?.as_str().parse()?) };
    let (page, pages, first, last, total) = (n(1)?, n(2)?, n(3)?, n(4)?, n(5)?);
    ensure!(
        page > 0
            && page <= pages
            && first > 0
            && last >= first
            && last <= total
            && total <= limit.min(MAX_SCOPE_JOBS),
        "invalid or oversized SuccessFactors result scope"
    );
    let mut jobs = BTreeMap::new();
    for el in table.select(&selector("a.jobTitle-link[href]")) {
        let u = same_origin(
            current,
            el.value().attr("href").context("missing job href")?,
        )?;
        let id = sap_id(scope, &u).context("unexpected SuccessFactors job link")?;
        if let Some(previous) = jobs.insert(id, u.clone()) {
            ensure!(previous == u, "duplicate ID with conflicting URLs");
        }
    }
    ensure!(
        jobs.len() == last - first + 1,
        "SuccessFactors page count disagrees with unique posting links"
    );
    let next = if page < pages {
        let css = format!("a[title='Page {}'][href]", page + 1);
        let node = doc
            .select(&selector(&css))
            .next()
            .context("missing next result page")?;
        let u = same_origin(
            current,
            node.value().attr("href").context("missing next href")?,
        )?;
        ensure!(
            u.path() == scope.start.path() && u.fragment().is_none(),
            "unexpected pagination path"
        );
        let expect = scope.start.query_pairs().collect::<BTreeMap<_, _>>();
        let pairs = u.query_pairs().collect::<Vec<_>>();
        let query = pairs.iter().cloned().collect::<BTreeMap<_, _>>();
        ensure!(
            pairs.len() == query.len()
                && query.len() == expect.len() + 1
                && expect.iter().all(|(k, v)| query.get(k) == Some(v))
                && query.get("startrow").and_then(|x| x.parse::<usize>().ok()) == Some(last),
            "pagination changed the public search scope"
        );
        Some(u)
    } else {
        ensure!(last == total, "last page did not reach total");
        None
    };
    Ok(SapPage {
        total,
        page,
        pages,
        first,
        last,
        jobs,
        next,
    })
}

fn sap_detail(scope: &SapScope, url: &Url, html: &str) -> Result<JobDraft> {
    let id = sap_id(scope, url).context("invalid SuccessFactors detail URL")?;
    let doc = Html::parse_document(html);
    let posting = doc.select(&selector("[itemscope][itemtype='http://schema.org/JobPosting'],[itemscope][itemtype='https://schema.org/JobPosting']"))
        .next().context("missing SuccessFactors JobPosting microdata")?;
    let meta = |prop: &str| -> Option<String> {
        posting
            .select(&selector(&format!("meta[itemprop='{prop}'][content]")))
            .next()
            .and_then(|x| x.value().attr("content"))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let title = posting
        .select(&selector("[itemprop=title]"))
        .next()
        .map(text)
        .filter(|x| !x.is_empty())
        .context("missing posting title")?;
    let description = posting
        .select(&selector("[itemprop=description]"))
        .next()
        .map(body_text)
        .context("missing posting description")?;
    ensure!(
        description.split_whitespace().count() >= 40,
        "incomplete posting description"
    );
    let locality = meta("addressLocality").context("missing actual posting locality")?;
    let region = meta("addressRegion").context("missing actual posting region")?;
    let location = [Some(locality), Some(region), meta("addressCountry")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    let canonical = doc
        .select(&selector("link[rel=canonical][href]"))
        .next()
        .and_then(|x| x.value().attr("href"))
        .context("missing canonical job URL")?;
    let canonical = same_origin(url, canonical)?;
    ensure!(
        sap_id(scope, &canonical) == Some(id.clone()),
        "canonical posting ID changed"
    );
    let company = meta("hiringOrganization").unwrap_or_else(|| scope.company.into());
    let raw_date = meta("datePosted");
    let published_at = raw_date.as_deref().and_then(|date| {
        chrono::NaiveDateTime::parse_from_str(date, "%a %b %d %H:%M:%S UTC %Y")
            .ok()
            .map(|date| date.and_utc().to_rfc3339())
    });
    Ok(JobDraft {
        external_id: id,
        canonical_url: canonical.to_string(),
        apply_url: canonical.to_string(),
        company,
        title,
        description,
        location: Some(location),
        remote: None,
        department: None,
        employment_type: None,
        compensation: None,
        published_at,
        raw: serde_json::json!({"extractor":"successfactors_public_microdata","datePosted":raw_date}),
    })
}

async fn html(http: &HttpFetcher, url: &Url) -> Result<String> {
    let response = http.get_text(url.as_str(), FetchOptions::html()).await?;
    let final_url = Url::parse(&response.final_url)?;
    ensure!(
        response.status == 200
            && final_url.origin() == url.origin()
            && final_url.path() == url.path()
            && final_url.query() == url.query(),
        "unexpected public board/detail response"
    );
    Ok(response.body)
}

pub async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    limit: usize,
    max_pages: usize,
) -> Result<Option<Vec<JobDraft>>> {
    if tenant.careers_url.trim_end_matches('/') == FUSER {
        let board = Url::parse(FUSER)?;
        let links = fuser_links(&html(http, &board).await?, limit)?;
        let mut jobs = Vec::new();
        for url in links.values() {
            jobs.push(fuser_detail(url, &html(http, url).await?)?);
        }
        return Ok(Some(jobs));
    }
    let Some(scope) = sap_scope(&tenant.careers_url) else {
        return Ok(None);
    };
    let mut current = scope.start.clone();
    let mut links = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut expected = None;
    let mut page_no = 1;
    let mut next_first = 1;
    loop {
        ensure!(
            seen.len() < max_pages && seen.insert(current.to_string()),
            "pagination cap or loop"
        );
        let p = sap_page(&scope, &current, &html(http, &current).await?, limit)?;
        let counts = (p.total, p.pages);
        ensure!(
            p.page == page_no && p.first == next_first && expected.is_none_or(|v| v == counts),
            "listing changed during pagination"
        );
        expected = Some(counts);
        next_first = p.last + 1;
        for (id, url) in p.jobs {
            ensure!(
                links.insert(id, url).is_none(),
                "duplicate posting across pages"
            );
        }
        match p.next {
            Some(next) => {
                current = next;
                page_no += 1
            }
            None => break,
        }
    }
    ensure!(
        links.len() == expected.context("no listings")?.0,
        "incomplete SuccessFactors snapshot"
    );
    let mut jobs = Vec::new();
    for url in links.values() {
        jobs.push(sap_detail(&scope, url, &html(http, url).await?)?);
    }
    Ok(Some(jobs))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fuser_uuid_cards_and_detail_are_bound() {
        let id = "a0bf5a45-5b29-4ec4-923b-680ed78dc804";
        let listing=format!("<article><h2><a href='/careers/{id}'>Engineer</a></h2><a href='https://jobs.ashbyhq.com/fuser/{id}'>Apply</a></article><a href='/about'>About</a>");
        let links = fuser_links(&listing, 10).unwrap();
        assert_eq!(links.len(), 1);
        assert!(fuser_links("<a href='/careers/not-a-job'>Careers</a>", 10).is_err());
        let doc = format!(
            r#"<script type="application/ld+json">{{"@type":"JobPosting","title":"Engineer","description":"<p>{}</p><p>Requirements</p>","hiringOrganization":{{"name":"Fuser"}},"jobLocation":{{"address":{{"addressLocality":"Los Angeles","addressRegion":"CA"}}}},"url":"https://fuser.studio/careers/{id}"}}</script>"#,
            "word ".repeat(45)
        );
        let job = fuser_detail(links.get(id).unwrap(), &doc).unwrap();
        assert_eq!(job.external_id, id);
        assert_eq!(
            job.apply_url,
            format!("https://jobs.ashbyhq.com/fuser/{id}")
        );
        assert!(job.description.contains("\nRequirements"));
        assert!(fuser_detail(
            &Url::parse("https://fuser.studio/careers/66a932f4-4268-4232-b2c9-f6edbb2e2881")
                .unwrap(),
            &doc
        )
        .is_err());
    }
    #[test]
    fn successfactors_page_count_and_pagination_guards() {
        let sc = sap_scope("https://jobs.teradyne.com/Teradyne/search/").unwrap();
        let a = "<a class='jobTitle-link' href='/Teradyne/job/Role/12/'>A</a>";
        let page=format!("<table id='searchresults' aria-label='Search results for Agoura Hills. Page 1 of 2, Results 1 to 1 of 2'><tbody><tr><td>{a}{a}</td></tr></tbody></table><a title='Page 2' href='?q=&amp;locationsearch=Agoura+Hills&amp;startrow=1'>2</a>");
        let p = sap_page(&sc, &sc.start, &page, 10).unwrap();
        assert_eq!(p.jobs.len(), 1);
        assert_eq!(p.total, 2);
        assert!(p.next.is_some());
        assert!(sap_page(
            &sc,
            &sc.start,
            &page.replace("startrow=1", "startrow=2"),
            10
        )
        .is_err());
        assert!(sap_page(&sc, &sc.start, &page.replace("Agoura+Hills", "China"), 10).is_err());
        assert!(sap_page(
            &sc,
            &sc.start,
            &page.replace("Results 1 to 1", "Results 1 to 2"),
            10
        )
        .is_err());
        assert!(sap_page(
            &sc,
            &sc.start,
            &page.replace(
                "/Teradyne/job/Role/12/",
                "https://evil.example/Teradyne/job/Role/12/"
            ),
            10
        )
        .is_err());
    }
    #[test]
    fn successfactors_microdata_requires_matching_posting() {
        let sc = sap_scope("https://jobs.ametek.com/").unwrap();
        let url = Url::parse("https://jobs.ametek.com/job/Role/123/").unwrap();
        let page = format!(
            r#"<link rel="canonical" href="https://jobs.ametek.com/job/Role/123/"><div itemscope itemtype="http://schema.org/JobPosting"><meta itemprop="addressLocality" content="Rosemead"><meta itemprop="addressRegion" content="CA"><h1 itemprop="title">Engineer</h1><span itemprop="description" class="jobdescription"><p>{}</p><p>Qualifications</p></span></div>"#,
            "word ".repeat(45)
        );
        let job = sap_detail(&sc, &url, &page).unwrap();
        assert_eq!(job.external_id, "123");
        assert_eq!(job.location.as_deref(), Some("Rosemead, CA"));
        let alternate = page
            .replace("<h1 itemprop=\"title\">", "<h1><span itemprop=\"title\">")
            .replace("</h1>", "</span></h1>")
            .replace("class=\"jobdescription\"", "class=\"rtltextaligneligible\"");
        let alternate_job = sap_detail(&sc, &url, &alternate).unwrap();
        assert_eq!(alternate_job.title, job.title);
        assert_eq!(alternate_job.description, job.description);
        assert!(sap_detail(&sc, &url, &page.replace("/Role/123/", "/Role/999/")).is_err());
        assert!(sap_detail(&sc, &url, "<h1>Join us</h1>").is_err());
    }
}

/// Live acceptance is explicit and uses an isolated database and the same
/// guarded Scanner entry point as production; never contact these sites in CI.
#[cfg(test)]
#[tokio::test]
#[ignore = "live public boards; run explicitly with network access"]
async fn live_public_board_adapters() {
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
    cfg.global_concurrency = 3;
    cfg.per_host_concurrency = 1;
    cfg.min_host_delay = std::time::Duration::from_millis(1000);
    cfg.max_generic_jobs = 100;
    let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
    let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
    let scanner = Scanner::new(db.clone(), http, browser, cfg);
    let mut tasks = Vec::new();
    for (key, url, company) in [
        ("fuser-test", FUSER, "Fuser"),
        (
            "teradyne-test",
            "https://jobs.teradyne.com/Teradyne/search/",
            "Teradyne",
        ),
        ("ametek-test", "https://jobs.ametek.com/", "AMETEK"),
    ] {
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: key.into(),
                careers_url: url.into(),
                company_name: Some(company.into()),
                company_domain: None,
                discovered_from: "live-adapter-test".into(),
                fetch_mode: FetchMode::Http,
                metadata: serde_json::Value::Null,
            })
            .unwrap();
        let scanner = scanner.clone();
        tasks.push(tokio::spawn(
            async move { scanner.scan_tenant(tenant).await },
        ));
    }
    let mut failures = 0;
    for task in tasks {
        let result = task.await.unwrap();
        eprintln!(
            "{}: {} jobs, {} changed, {:?}; {:?}",
            result.tenant_key,
            result.jobs_seen,
            result.jobs_changed,
            result.transport,
            result.error
        );
        if result.error.is_some() || result.jobs_seen == 0 {
            failures += 1;
        }
    }
    assert_eq!(
        failures, 0,
        "live public board scan failure; previous state retained"
    );
}
