//! PageUp public HTML boards. Follow only visible same-board pagination.
//! The "More Jobs" count is the remaining number of postings, not the total.
use crate::{
    extract::strip_html,
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use scraper::{ElementRef, Html, Selector};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

fn sel(css: &str) -> Selector {
    Selector::parse(css).expect("static selector")
}
fn compact(e: ElementRef<'_>) -> String {
    e.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn field(doc: &Html, css: &str) -> Option<String> {
    doc.select(&sel(css))
        .next()
        .map(compact)
        .filter(|s| !s.is_empty())
}
fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}
fn token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn parts(u: &Url) -> Option<(&str, &str, &str, Option<&str>)> {
    if u.host_str() != Some("careers.pageuppeople.com") || validate_public_url(u).is_err() {
        return None;
    }
    let p = u
        .path_segments()?
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    match p.as_slice() {
        [client, site, lang, "listing"] if digits(client) && token(site) && token(lang) => {
            Some((client, site, lang, None))
        }
        [client, site, lang, "job", id, slug]
            if digits(client) && token(site) && token(lang) && digits(id) && !slug.is_empty() =>
        {
            Some((client, site, lang, Some(id)))
        }
        _ => None,
    }
}
pub(crate) fn detect(u: &Url) -> Option<(String, String)> {
    let (client, site, lang, id) = parts(u)?;
    // An explicitly filtered listing is not interchangeable with a full board.
    if id.is_none() && (u.query().is_some() || u.fragment().is_some()) {
        return None;
    }
    Some((
        format!("pageup-{client}-{site}-{lang}"),
        format!("https://careers.pageuppeople.com/{client}/{site}/{lang}/listing/"),
    ))
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    url: Url,
    title: String,
    location: Option<String>,
}
struct Page {
    rows: Vec<Row>,
    next: Option<Url>,
    remaining: usize,
}
fn page(board: &Url, current: &Url, html: &str, page_no: usize) -> Result<Page> {
    let (client, site, lang, _) = parts(board).context("invalid PageUp board")?;
    let doc = Html::parse_document(html);
    let mut rows = BTreeMap::new();
    let table = doc
        .select(&sel("#search-results table"))
        .collect::<Vec<_>>();
    ensure!(table.len() == 1, "missing or ambiguous PageUp listing");
    // PageUp renders recent-jobs and search-results twice in the initial
    // document. The search-results table is canonical; no sidebar crawl.
    for tr in table[0].select(&sel("tr")) {
        let links = tr.select(&sel("a.job-link[href]")).collect::<Vec<_>>();
        if links.is_empty() {
            continue;
        }
        ensure!(links.len() == 1, "ambiguous PageUp row");
        let link = links[0];
        let url = current.join(link.value().attr("href").unwrap())?;
        let (c, s, l, id) = parts(&url).context("invalid PageUp posting link")?;
        let id = id.context("PageUp row has no job id")?.to_owned();
        ensure!(
            (c, s, l) == (client, site, lang) && url.query().is_none() && url.fragment().is_none(),
            "PageUp posting outside board"
        );
        let title = compact(link);
        ensure!(!title.is_empty(), "missing PageUp posting title");
        let location = tr
            .select(&sel(".location"))
            .next()
            .map(compact)
            .filter(|s| !s.is_empty());
        ensure!(
            rows.insert(
                id,
                Row {
                    url,
                    title,
                    location
                }
            )
            .is_none(),
            "duplicate PageUp job id"
        );
    }
    ensure!(!rows.is_empty(), "empty or unreadable PageUp listing");
    let links = doc
        .select(&sel("#search-results a.more-link"))
        .collect::<Vec<_>>();
    ensure!(links.len() <= 1, "ambiguous PageUp next link");
    let (next, remaining) = if let Some(link) = links.first() {
        let count = link
            .select(&sel(".count"))
            .next()
            .context("missing PageUp remaining count")
            .and_then(|e| {
                compact(e)
                    .parse::<usize>()
                    .context("invalid PageUp remaining count")
            })?;
        let next = current.join(
            link.value()
                .attr("href")
                .context("missing PageUp next href")?,
        )?;
        let q = next.query_pairs().collect::<Vec<_>>();
        let next_no = page_no
            .checked_add(1)
            .context("PageUp page overflow")?
            .to_string();
        let page_items = link
            .value()
            .attr("data-page-items")
            .context("missing PageUp page size")?;
        ensure!(
            page_items.parse::<usize>()? == rows.len() && count > 0,
            "PageUp page size/count mismatch"
        );
        ensure!(
            next.origin() == board.origin()
                && next.path() == board.path()
                && next.fragment().is_none()
                && q.len() == 2
                && q.iter().any(|(k, v)| k == "page" && v == &next_no)
                && q.iter().any(|(k, v)| k == "page-items" && v == page_items)
                && link.value().attr("data-page") == Some(next_no.as_str()),
            "PageUp invalid pagination"
        );
        (Some(next), count)
    } else {
        (None, 0)
    };
    Ok(Page {
        rows: rows.into_values().collect(),
        next,
        remaining,
    })
}
fn apply_id(url: &Url, client: &str, id: &str) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if validate_public_url(url).is_err()
        || url.fragment().is_some()
        || !host
            .strip_prefix("secure.dc")
            .and_then(|v| v.strip_suffix(".pageuppeople.com"))
            .is_some_and(digits)
        || url.path() != format!("/apply/{client}/gateway/default.aspx")
    {
        return false;
    }
    let q = url.query_pairs().collect::<Vec<_>>();
    q.iter().filter(|(k, _)| k == "c").count() == 1
        && q.iter().any(|(k, v)| k == "c" && v == "apply")
        && q.iter().filter(|(k, _)| k == "lJobID").count() == 1
        && q.iter().any(|(k, v)| k == "lJobID" && v == id)
}
fn detail(row: &Row, html: &str, company: &str) -> Result<JobDraft> {
    let (client, _, _, id) = parts(&row.url).context("missing PageUp identity")?;
    let id = id.context("missing PageUp job id")?;
    let doc = Html::parse_document(html);
    ensure!(
        field(&doc, "#job-content h2").as_deref() == Some(row.title.as_str()),
        "PageUp detail title changed"
    );
    let description = doc
        .select(&sel("#job-content #job-details"))
        .next()
        .map(|e| strip_html(&e.inner_html()))
        .context("missing PageUp description")?;
    ensure!(
        description.split_whitespace().count() >= 20,
        "empty PageUp description"
    );
    let mut applies = BTreeSet::new();
    for a in doc.select(&sel("#job-content a.apply-link[href]")) {
        let url = row.url.join(a.value().attr("href").unwrap())?;
        ensure!(
            apply_id(&url, client, id),
            "PageUp application link does not match posting"
        );
        applies.insert(url.to_string());
    }
    ensure!(
        applies.len() == 1,
        "missing or ambiguous PageUp application link"
    );
    let date = |css: &str| {
        doc.select(&sel(css))
            .next()
            .and_then(|e| e.value().attr("datetime"))
            .map(str::to_owned)
    };
    let closed = date("#job-content .close-date time, #job-content .closing-date time");
    if let Some(ref d) = closed {
        let close =
            chrono::DateTime::parse_from_rfc3339(d).context("invalid PageUp closing date")?;
        ensure!(
            close > chrono::Utc::now(),
            "PageUp listing includes expired posting"
        );
    }
    Ok(JobDraft {
        external_id: id.into(),
        canonical_url: row.url.to_string(),
        apply_url: applies.into_iter().next().unwrap(),
        company: company.into(),
        title: row.title.clone(),
        description,
        location: field(&doc, "#job-content .location").or_else(|| row.location.clone()),
        remote: None,
        department: field(&doc, "#job-content .categories"),
        employment_type: field(&doc, "#job-content .work-type"),
        compensation: None,
        published_at: date("#job-content .open-date time"),
        raw: serde_json::json!({"extractor":"pageup_public_html","requisition":field(&doc,"#job-content .job-externalJobNo"),"closing_at":closed}),
    })
}
async fn get(http: &HttpFetcher, url: &Url) -> Result<String> {
    let r = http.get_text(url.as_str(), FetchOptions::html()).await?;
    ensure!(
        r.status == 200 && Url::parse(&r.final_url)? == *url,
        "unexpected PageUp response"
    );
    Ok(r.body)
}
pub(crate) async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    limit: usize,
    max_pages: usize,
) -> Result<Option<Vec<JobDraft>>> {
    let requested = Url::parse(&tenant.careers_url)?;
    let Some((_, _, _, id)) = parts(&requested) else {
        return Ok(None);
    };
    if id.is_some() {
        return Ok(None);
    }
    let (_, canonical) =
        detect(&requested).context("PageUp filtered board is not a complete source")?;
    let board = Url::parse(&canonical)?;
    let mut current = board.clone();
    let mut rows = Vec::new();
    let mut all = BTreeSet::new();
    let mut expected_total = None;
    for n in 1..=max_pages {
        let p = page(&board, &current, &get(http, &current).await?, n)?;
        for row in p.rows {
            let id = parts(&row.url).unwrap().3.unwrap().to_owned();
            ensure!(all.insert(id), "duplicate PageUp job across pages");
            rows.push(row);
        }
        let total = rows
            .len()
            .checked_add(p.remaining)
            .context("PageUp count overflow")?;
        ensure!(
            total <= limit,
            "PageUp board exceeds job cap: {total}/{limit}"
        );
        if let Some(expected) = expected_total {
            ensure!(
                total == expected,
                "PageUp advertised job count changed during scan"
            );
        } else {
            expected_total = Some(total);
        }
        if let Some(next) = p.next {
            ensure!(n < max_pages, "PageUp board exceeds page cap");
            current = next;
        } else {
            let mut out = Vec::new();
            let company = tenant.company_name.as_deref().unwrap_or(&tenant.tenant_key);
            for row in rows {
                out.push(
                    detail(&row, &get(http, &row.url).await?, company)
                        .with_context(|| format!("PageUp detail {}", row.url))?,
                );
            }
            return Ok(Some(out));
        }
    }
    anyhow::bail!("PageUp pagination incomplete");
}

#[cfg(test)]
#[test]
fn pageup_counts_and_posting_identity() {
    let b = Url::parse("https://careers.pageuppeople.com/123/ac/en-us/listing/").unwrap();
    let list = r#"<div id="search-results"><table><tr><td><a class="job-link" href="/123/ac/en-us/job/42/engineer">Engineer</a></td><td class="location">Pasadena</td></tr></table><a class="more-link" data-page="2" data-page-items="1" href="?page=2&amp;page-items=1"><span class="count">2</span></a></div>"#;
    let p = page(&b, &b, list, 1).unwrap();
    assert_eq!(p.remaining, 2);
    assert_eq!(p.rows.len(), 1);
    assert!(page(&b, &b, &list.replace("page=2", "page=3"), 1).is_err());
    assert!(page(&b, &b, &list.replace("/123/ac/", "/123/other/"), 1).is_err());
    assert!(detect(&b.join("?page=2").unwrap()).is_none());
    let d = format!(
        r#"<div id="job-content"><h2>Engineer</h2><div id="job-details">{}</div><a class="apply-link" href="https://secure.dc4.pageuppeople.com/apply/123/gateway/default.aspx?c=apply&amp;lJobID=42">Apply now</a></div>"#,
        "technical work ".repeat(20)
    );
    let j = detail(&p.rows[0], &d, "Example").unwrap();
    assert_eq!(j.external_id, "42");
    assert_eq!(j.location.as_deref(), Some("Pasadena"));
    assert!(detail(&p.rows[0], &d.replace("lJobID=42", "lJobID=43"), "Example").is_err());
    assert!(detail(
        &p.rows[0],
        &d.replace("secure.dc4.pageuppeople.com", "example.org"),
        "Example"
    )
    .is_err());
}

#[cfg(test)]
#[tokio::test]
#[ignore = "live public boards; run explicitly with network access"]
async fn live_pageup_boards() {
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
    cfg.min_host_delay = std::time::Duration::from_secs(1);
    cfg.max_generic_jobs = 200;
    cfg.max_generic_pages = 12;
    let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
    let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
    let scanner = Scanner::new(db.clone(), http.clone(), browser, cfg);
    // Test the complete advertised pagination without needlessly retrieving
    // 136 unrelated job descriptions as part of a live parser check.
    let board = Url::parse("https://careers.pageuppeople.com/873/la/en-us/listing/").unwrap();
    let (mut current, mut seen, mut total) = (board.clone(), BTreeSet::new(), None);
    for n in 1..=12 {
        let x = page(&board, &current, &get(&http, &current).await.unwrap(), n).unwrap();
        for r in x.rows {
            assert!(seen.insert(parts(&r.url).unwrap().3.unwrap().to_owned()));
        }
        let t = seen.len() + x.remaining;
        if let Some(expected) = total {
            assert_eq!(t, expected);
        } else {
            total = Some(t);
        }
        if let Some(next) = x.next {
            current = next;
        } else {
            break;
        }
    }
    assert_eq!(total, Some(seen.len()));
    eprintln!(
        "Cal State LA: {} unique advertised listings across complete pagination",
        seen.len()
    );
    for (key, url, company) in [(
        "universal-test",
        "https://careers.pageuppeople.com/852/pr/en-us/listing/",
        "Universal Studios Hollywood",
    )] {
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: key.into(),
                careers_url: url.into(),
                company_name: Some(company.into()),
                company_domain: None,
                discovered_from: "live-pageup".into(),
                fetch_mode: FetchMode::Http,
                metadata: serde_json::Value::Null,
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
