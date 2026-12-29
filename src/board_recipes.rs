//! Public, server-rendered boards outside the vendor JSON API path.
//! Each recipe defines the listing/card boundary and an identity rule. A
//! changed layout is a failed snapshot, not an empty authoritative board.
use crate::{
    extract::{extract_page, url_id},
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use scraper::{ElementRef, Html, Selector};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

#[cfg(test)]
const SILC: &str = "https://silc.com/join-us/";

fn sel(css: &str) -> Selector {
    Selector::parse(css).unwrap()
}
fn text(e: ElementRef<'_>) -> String {
    e.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn body_text(e: ElementRef<'_>) -> String {
    let blocks = sel("p,li,h2,h3,h4,h5");
    let parts = e
        .select(&blocks)
        .filter(|n| n.select(&blocks).next().is_none())
        .map(text)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let whole = text(e);
    if parts.join(" ") == whole {
        parts.join("\n")
    } else {
        // Do not drop standalone text or introductions outside block tags.
        whole
    }
}
fn known_host(u: &Url, suffix: &str) -> bool {
    u.scheme() == "https"
        && u.port_or_known_default() == Some(443)
        && u.host_str().is_some_and(|h| {
            h.strip_suffix(suffix)
                .is_some_and(|k| !k.is_empty() && !k.contains('.'))
        })
}
/// Canonical hosted board identity, accepting only a board URL or verified
/// posting-shaped path. Keep Generic wire compatibility for existing Jobs
/// registrations; the surface is explicit in discovery metadata.
pub(crate) fn hosted_board(u: &Url) -> Option<(&'static str, String)> {
    if known_host(u, ".breezy.hr") && (u.path() == "/" || breezy_id(u).is_some()) {
        return Some(("breezy", format!("https://{}/", u.host_str()?)));
    }
    if known_host(u, ".applytojob.com")
        && (matches!(u.path(), "/" | "/apply" | "/apply/") || jazz_id(u).is_some())
    {
        return Some(("jazzhr", format!("https://{}/apply", u.host_str()?)));
    }
    None
}

fn breezy_id(u: &Url) -> Option<&str> {
    if !known_host(u, ".breezy.hr") || u.fragment().is_some() {
        return None;
    }
    let path = u.path().strip_prefix("/p/")?;
    let (id, slug) = path.split_once('-')?;
    (id.len() == 12
        && id.bytes().all(|c| c.is_ascii_hexdigit())
        && !slug.is_empty()
        && !slug.contains('/'))
    .then_some(id)
}
fn jazz_id(u: &Url) -> Option<&str> {
    if !known_host(u, ".applytojob.com") || u.query().is_some() || u.fragment().is_some() {
        return None;
    }
    let (id, slug) = u.path().strip_prefix("/apply/")?.split_once('/')?;
    (!id.is_empty()
        && id.bytes().all(|c| c.is_ascii_alphanumeric())
        && !slug.is_empty()
        && !slug.contains('/'))
    .then_some(id)
}
fn checked_link(base: &Url, href: &str) -> Result<Url> {
    let u = base.join(href)?;
    validate_public_url(&u)?;
    ensure!(
        u.origin() == base.origin(),
        "posting link changed board origin"
    );
    Ok(u)
}

#[derive(Clone, Copy)]
enum Board {
    Breezy,
    Jazz,
}
impl Board {
    fn id(self, u: &Url) -> Option<&str> {
        match self {
            Self::Breezy => breezy_id(u),
            Self::Jazz => jazz_id(u),
        }
    }
    fn cards(self) -> &'static str {
        match self {
            Self::Breezy => ".position-wrap .position-details",
            Self::Jazz => ".jobs-list .list-group-item",
        }
    }
    fn links(self) -> &'static str {
        match self {
            Self::Breezy => "a[href]",
            Self::Jazz => ".list-group-item-heading a[href]",
        }
    }
    fn heading(self) -> &'static str {
        match self {
            Self::Breezy => "h2",
            Self::Jazz => ".list-group-item-heading",
        }
    }
}
fn links(kind: Board, base: &Url, html: &str, limit: usize) -> Result<BTreeMap<String, Url>> {
    let doc = Html::parse_document(html);
    ensure!(
        doc.select(&sel("a[rel=next], .pagination a, .load-more"))
            .next()
            .is_none(),
        "unexpected listing pagination"
    );
    let mut links = BTreeMap::new();
    for card in doc.select(&sel(kind.cards())) {
        let href = card
            .select(&sel(kind.links()))
            .next()
            .and_then(|n| n.value().attr("href"))
            .context("missing posting link")?;
        let heading = card
            .select(&sel(kind.heading()))
            .next()
            .map(text)
            .context("missing posting heading")?;
        ensure!(!heading.is_empty(), "empty posting heading");
        let u = checked_link(base, href)?;
        let id = kind
            .id(&u)
            .context("unrecognized posting identity")?
            .to_string();
        ensure!(u.query().is_none(), "unexpected posting query");
        if let Some(previous) = links.insert(id, u.clone()) {
            // Breezy repeats multi-location postings. Same ID + same URL is
            // harmless; a different URL for the same ID is ambiguous.
            ensure!(previous == u, "conflicting URLs for one posting");
        }
    }
    ensure!(
        !links.is_empty() && links.len() <= limit.min(100),
        "empty or oversized board snapshot"
    );
    Ok(links)
}
fn breezy_detail(url: &Url, html: &str) -> Result<JobDraft> {
    let id = breezy_id(url).context("invalid Breezy URL")?;
    let doc = Html::parse_document(html);
    let canonical = doc
        .select(&sel("link[rel=canonical][href]"))
        .next()
        .and_then(|n| n.value().attr("href"))
        .context("missing posting canonical")?;
    let canonical = checked_link(url, canonical)?;
    ensure!(canonical == *url, "canonical detail disagrees with listing");
    let field = |css: &str| {
        doc.select(&sel(css))
            .next()
            .map(text)
            .filter(|x| !x.is_empty())
    };
    let title = field("h1").context("missing visible posting title")?;
    let mut jobs = extract_page(url.as_str(), html).jobs;
    let mut j = if jobs.len() == 1 {
        let job = jobs.remove(0);
        ensure!(
            job.external_id == id
                && job.title == title
                && Url::parse(&job.canonical_url)
                    .is_ok_and(|u| u.origin() == url.origin() && breezy_id(&u) == Some(id)),
            "JSON-LD identity mismatch"
        );
        job
    } else {
        ensure!(
            jobs.is_empty()
                && doc
                    .select(&sel("script[type='application/ld+json']"))
                    .next()
                    .is_none(),
            "malformed or ambiguous structured posting"
        );
        let location = field("li.location").context("missing visible posting location")?;
        JobDraft {
            external_id: id.into(),
            canonical_url: url.to_string(),
            apply_url: url.to_string(),
            company: String::new(),
            title,
            description: String::new(),
            remote: location
                .to_ascii_lowercase()
                .contains("remote")
                .then_some(true),
            location: Some(location),
            department: field("li.department"),
            employment_type: field("li.type"),
            compensation: field("li.salary-range"),
            published_at: None,
            raw: serde_json::json!({"extractor":"breezy_visible_detail"}),
        }
    };
    let description = doc
        .select(&sel(".description"))
        .next()
        .map(body_text)
        .context("missing visible job description")?;
    ensure!(
        description.split_whitespace().count() >= 40,
        "incomplete job detail"
    );
    let mut application = BTreeSet::new();
    for link in doc.select(&sel("a[href]")) {
        let href = link.value().attr("href").unwrap_or("");
        if href == format!("{}/apply", url.path()) {
            application.insert(checked_link(url, href)?.to_string());
        }
    }
    ensure!(
        application.len() == 1,
        "missing or ambiguous public apply destination"
    );
    j.canonical_url = url.to_string();
    j.apply_url = application.pop_first().unwrap();
    j.description = description;
    Ok(j)
}

// Inline job cards support a shared employer application modal or a role-specific
// external link. No form contents are read or submitted. Where no stable ID is
// published, exact title + location is the provisional identity; duplicates
// fail the snapshot. Browser text-fragment is a navigation hint, not a fake URL.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InlineRecipe {
    board: String,
    company: String,
    cards: String,
    title: String,
    location: String,
    description: String,
    apply_links: String,
    title_attribute: Option<String>,
    shared_application: Option<String>,
    pagination: String,
}
fn inline_recipes() -> Result<Vec<InlineRecipe>> {
    Ok(serde_json::from_str(include_str!(
        "../assets/inline-boards.json"
    ))?)
}
fn parse_recipe_selector(s: &str) -> Result<Selector> {
    Selector::parse(s).map_err(|_| anyhow::anyhow!("invalid recipe selector: {s}"))
}
fn inline_jobs(
    recipe: &InlineRecipe,
    board: &Url,
    html: &str,
    limit: usize,
) -> Result<Vec<JobDraft>> {
    let doc = Html::parse_document(html);
    let paginated = parse_recipe_selector(&recipe.pagination)?;
    ensure!(
        doc.select(&sel("a[rel=next]")).next().is_none() && doc.select(&paginated).next().is_none(),
        "unexpected pagination"
    );
    let cards = parse_recipe_selector(&recipe.cards)?;
    let title_selector = parse_recipe_selector(&recipe.title)?;
    let location_selector = parse_recipe_selector(&recipe.location)?;
    let description_selector = parse_recipe_selector(&recipe.description)?;
    let apply_selector = parse_recipe_selector(&recipe.apply_links)?;
    let mut jobs = Vec::new();
    let mut seen = BTreeSet::new();
    for card in doc.select(&cards) {
        let field = |s: &Selector| -> Result<String> {
            let values = card
                .select(s)
                .map(text)
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>();
            ensure!(values.len() == 1, "missing or ambiguous inline job field");
            Ok(values.into_iter().next().unwrap())
        };
        let title = field(&title_selector)?;
        let location = field(&location_selector)?;
        if let Some(attr) = recipe.title_attribute.as_deref() {
            ensure!(
                card.value().attr(attr) == Some(title.as_str()),
                "card identity disagrees with heading"
            );
        }
        let sections = card.select(&description_selector).collect::<Vec<_>>();
        ensure!(
            sections.len() == 1,
            "missing or ambiguous inline job description"
        );
        let description = body_text(sections[0]);
        ensure!(
            description.split_whitespace().count() >= 40,
            "incomplete inline job description"
        );
        let id = url_id(&format!("{board}\n{title}\n{location}"));
        ensure!(
            seen.insert(id.clone()),
            "duplicate title/location on inline board"
        );
        let encode = |value: &str| {
            url::form_urlencoded::byte_serialize(value.as_bytes())
                .collect::<String>()
                .replace('+', "%20")
                .replace('-', "%2D")
                .replace(',', "%2C")
        };
        let canonical = format!("{board}#:~:text={},{}", encode(&title), encode(&location));
        let mut apply = BTreeSet::new();
        for a in card.select(&apply_selector) {
            let href = a.value().attr("href").context("missing application href")?;
            if href.starts_with('#') {
                ensure!(
                    recipe.shared_application.as_deref() == Some(href)
                        && doc.select(&parse_recipe_selector(href)?).next().is_some(),
                    "unknown inline application target"
                );
                apply.insert(canonical.clone());
            } else {
                let dest = board.join(href)?;
                validate_public_url(&dest)?;
                ensure!(
                    !dest.query_pairs().any(|(k, _)| [
                        "token", "session", "auth", "password", "secret"
                    ]
                    .iter()
                    .any(|s| k.to_ascii_lowercase().contains(s))),
                    "credential-like apply destination"
                );
                apply.insert(dest.to_string());
            }
        }
        ensure!(apply.len() <= 1, "ambiguous application destinations");
        jobs.push(JobDraft{external_id:id,canonical_url:canonical.clone(),apply_url:apply.pop_first().unwrap_or(canonical),
            company:recipe.company.clone(),title,description,location:Some(location),remote:None,department:None,
            employment_type:None,compensation:None,published_at:None,raw:serde_json::json!({"extractor":"inline_employer_cards","listing_url":board.as_str(),"identity":"title_location","application_mode":"manual_navigation"})});
    }
    ensure!(
        !jobs.is_empty() && jobs.len() <= limit,
        "empty or oversized inline board"
    );
    Ok(jobs)
}
#[cfg(test)]
fn silc_jobs(board: &Url, html: &str, limit: usize) -> Result<Vec<JobDraft>> {
    let recipe = inline_recipes()?
        .into_iter()
        .find(|r| r.board == SILC)
        .context("missing recipe")?;
    inline_jobs(&recipe, board, html, limit)
}
async fn html(http: &HttpFetcher, url: &Url) -> Result<String> {
    let rsp = http.get_text(url.as_str(), FetchOptions::html()).await?;
    ensure!(
        rsp.status == 200 && Url::parse(&rsp.final_url)? == *url,
        "unexpected public listing/detail response"
    );
    Ok(rsp.body)
}
pub async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    limit: usize,
) -> Result<Option<Vec<JobDraft>>> {
    let mut board = Url::parse(&tenant.careers_url)?;
    if let Some(recipe) = inline_recipes()?
        .into_iter()
        .find(|r| board.as_str().trim_end_matches('/') == r.board.trim_end_matches('/'))
    {
        board = Url::parse(&recipe.board)?;
        return Ok(Some(inline_jobs(
            &recipe,
            &board,
            &html(http, &board).await?,
            limit,
        )?));
    }
    let kind = if known_host(&board, ".breezy.hr") && board.path() == "/" {
        Board::Breezy
    } else if known_host(&board, ".applytojob.com")
        && matches!(board.path(), "/" | "/apply" | "/apply/")
    {
        board.set_path("/apply");
        Board::Jazz
    } else {
        return Ok(None);
    };
    ensure!(
        board.query().is_none() && board.fragment().is_none(),
        "unexpected board scope"
    );
    let listing = html(http, &board).await?;
    let urls = links(kind, &board, &listing, limit)?;
    let mut jobs = Vec::new();
    for url in urls.values() {
        let detail = html(http, url).await?;
        let mut j = match kind {
            Board::Breezy => breezy_detail(url, &detail),
            Board::Jazz => crate::local_boards::jazz_detail(url.as_str(), &detail),
        }
        .with_context(|| format!("detail {url}"))?;
        if j.company.is_empty() {
            j.company = tenant
                .company_name
                .clone()
                .unwrap_or_else(|| tenant.tenant_key.clone());
        }
        jobs.push(j);
    }
    Ok(Some(jobs))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouped_breezy_cards_deduplicate_and_validate_origin() {
        let base = Url::parse("https://acme.breezy.hr/").unwrap();
        let card="<ul class='position-wrap'><li class='position-details'><a href='/p/abcdef012345-role'><h2>Engineer</h2></a></li></ul>";
        assert_eq!(
            links(Board::Breezy, &base, &card.repeat(2), 10)
                .unwrap()
                .len(),
            1
        );
        assert!(links(
            Board::Breezy,
            &base,
            &card.replace("/p/", "https://other.breezy.hr/p/"),
            10
        )
        .is_err());
        assert!(links(
            Board::Breezy,
            &base,
            &format!("{card}<a rel='next' href='?page=2'>next</a>"),
            10
        )
        .is_err());
    }
    #[test]
    fn breezy_visible_detail_requires_canonical_and_matching_apply() {
        let u = Url::parse("https://acme.breezy.hr/p/abcdef012345-role").unwrap();
        let html=format!("<link rel='canonical' href='{u}'><h1>Engineer</h1><li class='location'>Pasadena, CA</li><div class='description'><p>{}</p></div><a href='/p/abcdef012345-role/apply'>Apply To Position</a>","word ".repeat(45));
        let job = breezy_detail(&u, &html).unwrap();
        assert_eq!(job.external_id, "abcdef012345");
        assert_eq!(job.apply_url, format!("{u}/apply"));
        assert!(breezy_detail(
            &u,
            &html.replace("/p/abcdef012345-role/apply", "/p/000000000000-role/apply")
        )
        .is_err());
        assert!(breezy_detail(
            &u,
            &format!("{html}<script type='application/ld+json'>broken</script>")
        )
        .is_err());
    }
    #[test]
    fn inline_cards_keep_role_identity_and_shared_form() {
        let base = Url::parse(SILC).unwrap();
        let card = |title: &str| {
            format!("<div class='item' data-title='{title}'><div class='heading'><strong class='ititle'>{title}</strong><strong class='ititle'>Monrovia, CA</strong></div><div class='hidden'><div class='dtext'><p>{}</p></div><div class='d-links'><a href='#popForm1'>Apply Now</a></div></div></div>","word ".repeat(45))
        };
        let shell = |cards: String| {
            format!("<div class='jtable'><div class='items'>{cards}</div></div><div id='popForm1'><form>not a job</form></div>")
        };
        let jobs = silc_jobs(&base, &shell(card("Engineer") + &card("Developer")), 10).unwrap();
        assert_ne!(jobs[0].external_id, jobs[1].external_id);
        assert_ne!(jobs[0].canonical_url, jobs[1].canonical_url);
        assert_eq!(jobs[0].apply_url, jobs[0].canonical_url);
        assert!(!jobs[0].description.contains("not a job"));
        assert!(silc_jobs(&base, &shell(card("Engineer") + &card("Engineer")), 10).is_err());
        let external = shell(card("Engineer")).replace(
            "href='#popForm1'",
            "href='https://jobs.lever.co/acme/123/apply'",
        );
        let j = silc_jobs(&base, &external, 10).unwrap().remove(0);
        assert_eq!(j.apply_url, "https://jobs.lever.co/acme/123/apply");
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "live public boards; run explicitly with network access"]
async fn live_expanded_boards() {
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
    cfg.min_host_delay = std::time::Duration::from_secs(1);
    cfg.max_generic_jobs = 100;
    let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
    let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
    let scanner = Scanner::new(db.clone(), http, browser, cfg);
    let mut tasks = Vec::new();
    for (key, url, company) in [
        ("silc-test", SILC, "SiLC Technologies"),
        ("voltify-test", "https://voltify.breezy.hr/", "Voltify"),
        (
            "throne-test",
            "https://thronelabs.breezy.hr/",
            "Throne Labs",
        ),
        (
            "offworld-test",
            "https://offworld.applytojob.com/apply/",
            "OffWorld",
        ),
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
        let r = task.await.unwrap();
        eprintln!(
            "{}: {} jobs, {} changed, {:?}; {:?}",
            r.tenant_key, r.jobs_seen, r.jobs_changed, r.transport, r.error
        );
        if r.error.is_some() || r.jobs_seen == 0 {
            failures += 1;
        }
    }
    assert_eq!(failures, 0, "live expanded board scan failed");
}
