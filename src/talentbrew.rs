//! Two independently public employer-hosted TalentBrew category boards.
//! Follow only their advertised HTML pager and role pages, never the
//! separate Workday/Oracle application destination.
use crate::{
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use chrono::{NaiveDate, Utc};
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use std::collections::BTreeSet;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Sony,
    Cedars,
}
#[derive(Debug, Clone, Copy)]
struct Board {
    kind: Kind,
    host: &'static str,
    org: &'static str,
    facet: &'static str,
    slug: &'static str,
    company: &'static str,
    json_company: &'static str,
}
const SONY: Board = Board {
    kind: Kind::Sony,
    host: "www.sonypicturesjobs.com",
    org: "22978",
    facet: "8857024",
    slug: "technology-infosec-jobs",
    company: "Sony Pictures Entertainment",
    json_company: "SPE",
};
const CEDARS: Board = Board {
    kind: Kind::Cedars,
    host: "careers.cshs.org",
    org: "252",
    facet: "8196432",
    slug: "information-technology-jobs",
    company: "Cedars-Sinai",
    json_company: "Cedars-Sinai",
};
impl Board {
    fn url(self) -> Result<Url> {
        Ok(Url::parse(&format!(
            "https://{}/category/{}/{}/{}/1",
            self.host, self.slug, self.org, self.facet
        ))?)
    }
    fn page(self, n: usize) -> Result<Url> {
        if n == 1 {
            return self.url();
        }
        Ok(Url::parse(&format!("{}/{n}", self.url()?))?)
    }
    fn matching_path(self, u: &Url) -> bool {
        u.host_str() == Some(self.host)
            && u.query().is_none()
            && u.fragment().is_none()
            && validate_public_url(u).is_ok()
    }
    fn job_id<'a>(self, u: &'a Url) -> Option<&'a str> {
        if !self.matching_path(u) {
            return None;
        }
        let p = u.path().trim_matches('/').split('/').collect::<Vec<_>>();
        match p.as_slice() {
            ["job", location, slug, org, id]
                if !location.is_empty() && !slug.is_empty() && *org == self.org && digits(id) =>
            {
                Some(id)
            }
            _ => None,
        }
    }
    fn key(self) -> String {
        format!("talentbrew-{}-{}", self.org, self.facet)
    }
}
fn digits(v: &str) -> bool {
    !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
}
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
fn one<'a>(doc: &'a Html, css: &str) -> Result<ElementRef<'a>> {
    let s = sel(css);
    let mut iter = doc.select(&s);
    let r = iter
        .next()
        .with_context(|| format!("missing TalentBrew {css}"))?;
    ensure!(iter.next().is_none(), "ambiguous TalentBrew {css}");
    Ok(r)
}
fn child<'a>(e: ElementRef<'a>, css: &str) -> Result<ElementRef<'a>> {
    let s = sel(css);
    let mut iter = e.select(&s);
    let r = iter
        .next()
        .with_context(|| format!("missing TalentBrew {css}"))?;
    ensure!(iter.next().is_none(), "ambiguous TalentBrew {css}");
    Ok(r)
}
fn attr<'a>(e: ElementRef<'a>, k: &str) -> Result<&'a str> {
    e.value()
        .attr(k)
        .with_context(|| format!("TalentBrew missing {k}"))
}
fn board_for(u: &Url) -> Option<Board> {
    [SONY, CEDARS]
        .into_iter()
        .find(|b| b.matching_path(u) && b.url().is_ok_and(|canonical| u == &canonical))
}
pub(crate) fn detect(u: &Url) -> Option<(String, String)> {
    // A detail URL alone cannot establish category membership.
    let b = board_for(u)?;
    Some((b.key(), b.url().ok()?.to_string()))
}
#[derive(Debug)]
struct Row {
    id: String,
    url: Url,
    title: String,
    location: String,
    req: Option<String>,
    department: Option<String>,
    employment: Option<String>,
    workplace: Option<String>,
}
struct Page {
    total: usize,
    pages: usize,
    rows: Vec<Row>,
    next: Option<Url>,
}
fn listing(board: Board, n: usize, html: &str) -> Result<Page> {
    let doc = Html::parse_document(html);
    let root = one(&doc, "#search-results")?;
    ensure!(
        attr(root, "data-organization-ids")? == board.org
            && attr(root, "data-facet-term")? == board.facet
            && attr(root, "data-facet-type")? == "1"
            && attr(root, "data-current-page")?.parse::<usize>()? == n,
        "TalentBrew board/facet/page identity mismatch"
    );
    for (k, v) in [
        ("data-keywords", ""),
        ("data-location", ""),
        ("data-active-facet-id", "0"),
        ("data-sort-criteria", "0"),
        ("data-sort-direction", "0"),
    ] {
        ensure!(
            attr(root, k)? == v,
            "TalentBrew unexpected filter or sort: {k}"
        );
    }
    let total = attr(root, "data-total-job-results")?.parse::<usize>()?;
    let per = attr(root, "data-records-per-page")?.parse::<usize>()?;
    let pages = attr(root, "data-total-pages")?.parse::<usize>()?;
    ensure!(
        total > 0
            && per == 15
            && attr(root, "data-total-results")?.parse::<usize>()? == total
            && pages == total.div_ceil(per)
            && n <= pages,
        "TalentBrew unknown empty or mismatched counts"
    );
    let list = child(root, "#search-results-list")?;
    let current = board.page(n)?;
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for a in list.select(&sel("li a[data-job-id]")) {
        let id = attr(a, "data-job-id")?;
        let url = current.join(attr(a, "href")?)?;
        ensure!(
            board.job_id(&url) == Some(id) && seen.insert(id.to_owned()),
            "TalentBrew duplicate/off-board listing row"
        );
        let title = compact(child(a, "h2")?);
        let (location, req, department, employment, workplace) = match board.kind {
            Kind::Sony => (
                compact(child(a, ".job-location strong")?),
                None,
                Some(compact(child(a, ".division")?)),
                Some(compact(child(a, ".job-type")?)),
                a.select(&sel(".remote-field")).next().map(compact),
            ),
            Kind::Cedars => (
                compact(child(a, ".job-location")?),
                Some(
                    compact(child(a, ".job-id")?)
                        .strip_prefix("Req ID: ")
                        .context("missing Cedars listing requisition")?
                        .to_owned(),
                ),
                Some(compact(child(a, ".job-categories")?)),
                None,
                None,
            ),
        };
        ensure!(
            !title.is_empty() && !location.is_empty() && req.as_deref().is_none_or(digits),
            "TalentBrew incomplete row"
        );
        rows.push(Row {
            id: id.into(),
            url,
            title,
            location,
            req,
            department,
            employment,
            workplace,
        });
    }
    ensure!(
        rows.len() == per.min(total - (n - 1) * per),
        "TalentBrew incomplete page"
    );
    let a = child(root, "a.next")?;
    let next = current.join(attr(a, "href")?)?;
    let disabled = a.value().classes().any(|c| c == "disabled");
    let next = if n < pages {
        ensure!(
            !disabled
                && a.value().attr("aria-hidden") != Some("true")
                && next == board.page(n + 1)?,
            "TalentBrew invalid next page"
        );
        Some(next)
    } else {
        ensure!(
            disabled && a.value().attr("aria-hidden") == Some("true") && next == current,
            "TalentBrew terminal pager mismatch"
        );
        None
    };
    Ok(Page {
        total,
        pages,
        rows,
        next,
    })
}
fn verify_job_node(board: Board, row: &Row, node: ElementRef<'_>) -> Result<()> {
    ensure!(
        attr(node, "data-job-id")? == row.id && attr(node, "data-org-id")? == board.org,
        "TalentBrew posting marker mismatch"
    );
    Ok(())
}
fn apply_matches(board: Board, url: &Url, req: &str) -> bool {
    if validate_public_url(url).is_err() || url.query().is_some() {
        return false;
    }
    match board.kind {
        Kind::Sony => {
            let p = url.path().trim_matches('/').split('/').collect::<Vec<_>>();
            url.host_str() == Some("spe.wd1.myworkdayjobs.com")
                && url.fragment().is_none()
                && matches!(p.as_slice(),["SonyPicturesEntertainment","job",_location,slug,"apply"] if slug.rsplit_once('_').is_some_and(|(_,id)|id==req || id.strip_prefix(req).and_then(|tail|tail.strip_prefix('-')).is_some_and(digits)))
        }
        Kind::Cedars => {
            url.host_str() == Some("jobs.cshs.org")
                && url.path() == "/"
                && url.fragment()
                    == Some(format!("en/sites/CX_2001/job/{req}/apply/email").as_str())
        }
    }
}
fn normalized_location(s: &str) -> String {
    s.replace(", California", ", CA")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn detail(board: Board, row: &Row, html: &str) -> Result<JobDraft> {
    let doc = Html::parse_document(html);
    let canonical = Url::parse(attr(one(&doc, "link[rel=canonical]")?, "href")?)?;
    ensure!(
        canonical == row.url && board.job_id(&canonical) == Some(row.id.as_str()),
        "TalentBrew canonical identity changed"
    );
    let header = one(&doc, "#ajd-header")?;
    let content = one(&doc, "section.job-description[data-job-id]")?;
    verify_job_node(board, row, header)?;
    verify_job_node(board, row, content)?;
    ensure!(
        compact(child(header, ".ajd_header__job-title")?) == row.title,
        "TalentBrew detail title mismatch"
    );
    let mut metadata = Vec::new();
    for node in doc.select(&sel("script[type='application/ld+json']")) {
        let j: Value = serde_json::from_str(&node.text().collect::<String>())?;
        if j.get("@type").and_then(Value::as_str) == Some("JobPosting") {
            metadata.push(j);
        }
    }
    ensure!(
        metadata.len() == 1,
        "TalentBrew missing/ambiguous JSON-LD posting"
    );
    let m = &metadata[0];
    ensure!(
        m.get("title").and_then(Value::as_str) == Some(&row.title)
            && m.get("url").and_then(Value::as_str) == Some(canonical.as_str())
            && m.pointer("/hiringOrganization/name")
                .and_then(Value::as_str)
                == Some(board.json_company),
        "TalentBrew structured identity mismatch"
    );
    let req = m
        .pointer("/identifier/value")
        .and_then(Value::as_str)
        .context("TalentBrew missing requisition")?;
    ensure!(
        match board.kind {
            Kind::Sony => req.strip_prefix("JR").is_some_and(digits),
            Kind::Cedars => digits(req),
        } && row.req.as_deref().is_none_or(|r| r == req),
        "TalentBrew requisition mismatch"
    );
    let visible_req = compact(child(content, ".job-id.job-info")?);
    ensure!(
        visible_req
            == format!(
                "{} {req}",
                match board.kind {
                    Kind::Sony => "REQ ID",
                    Kind::Cedars => "Job ID",
                }
            ),
        "TalentBrew visible requisition mismatch"
    );
    let locations = m
        .get("jobLocation")
        .and_then(Value::as_array)
        .context("TalentBrew missing structured location")?;
    let locs = locations
        .iter()
        .map(|l| -> Result<String> {
            let city = l
                .pointer("/address/addressLocality")
                .and_then(Value::as_str)
                .context("missing TalentBrew city")?;
            let region = l
                .pointer("/address/addressRegion")
                .and_then(Value::as_str)
                .context("missing TalentBrew region")?;
            Ok(normalized_location(&format!("{city}, {region}")))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        locs.len() == 1 && locs[0] == normalized_location(&row.location),
        "TalentBrew detail location mismatch"
    );
    let mut apply = BTreeSet::new();
    for link in doc.select(&sel("a.job-apply[data-selector-name='job-apply-link']")) {
        ensure!(
            attr(link, "data-job-id")? == row.id
                && attr(link, "data-job-organization-id")? == board.org
                && matches!(compact(link).as_str(), "Apply" | "Apply Now"),
            "TalentBrew CTA identity mismatch"
        );
        let dest = Url::parse(attr(link, "href")?)?;
        ensure!(
            attr(link, "data-apply-url")? == dest.as_str() && apply_matches(board, &dest, req),
            "TalentBrew CTA destination mismatch"
        );
        apply.insert(dest.to_string());
    }
    ensure!(
        apply.len() == 1,
        "TalentBrew missing or ambiguous application destination"
    );
    let visible_date = compact(child(content, ".job-date.job-info")?);
    let date = NaiveDate::parse_from_str(
        visible_date
            .strip_prefix("Date posted ")
            .context("missing TalentBrew visible date")?,
        "%m/%d/%Y",
    )?;
    let structured = NaiveDate::parse_from_str(
        m.get("datePosted")
            .and_then(Value::as_str)
            .context("missing TalentBrew posted date")?,
        "%Y-%m-%d",
    )?;
    ensure!(
        (structured - date).num_days().abs() <= 1 && date <= Utc::now().date_naive(),
        "TalentBrew posted date mismatch"
    );
    if let Some(raw) = m.get("validThrough") {
        let raw = raw.as_str().context("invalid TalentBrew validThrough")?;
        let current = Utc::now();
        let open = if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
            date >= current.date_naive()
        } else {
            chrono::DateTime::parse_from_rfc3339(raw)?.with_timezone(&Utc) > current
        };
        ensure!(open, "TalentBrew posting expired");
    }
    let description = compact(child(
        content,
        ".ats-description:not(.ajd_job-details__ats-description)",
    )?);
    ensure!(description.len() >= 30, "TalentBrew missing description");
    let employment = m
        .get("employmentType")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    ensure!(
        row.employment
            .as_ref()
            .is_none_or(|e| employment.as_ref() == Some(e)),
        "TalentBrew employment mismatch"
    );
    let remote = if row.title.ends_with(" - Remote") {
        Some(true)
    } else {
        None
    };
    Ok(JobDraft {
        external_id: row.id.clone(),
        canonical_url: canonical.to_string(),
        apply_url: apply.into_iter().next().unwrap(),
        company: board.company.into(),
        title: row.title.clone(),
        description,
        location: Some(row.location.clone()),
        remote,
        department: row.department.clone(),
        employment_type: employment,
        compensation: None,
        published_at: Some(date.to_string()),
        raw: serde_json::json!({"extractor":"talentbrew_public_html","requisition":req,"structured_date_posted":structured.to_string(),"workplace":row.workplace}),
    })
}
async fn get(http: &HttpFetcher, u: &Url) -> Result<String> {
    let r = http.get_text(u.as_str(), FetchOptions::html()).await?;
    ensure!(
        r.status == 200 && Url::parse(&r.final_url)? == *u,
        "TalentBrew unexpected response or redirect"
    );
    Ok(r.body)
}
pub(crate) async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    limit: usize,
    max_pages: usize,
) -> Result<Option<Vec<JobDraft>>> {
    let u = Url::parse(&tenant.careers_url)?;
    let Some(board) = board_for(&u) else {
        return Ok(None);
    };
    let mut all = Vec::new();
    let mut ids = BTreeSet::new();
    let mut expected = None;
    for n in 1..=max_pages {
        let page = listing(board, n, &get(http, &board.page(n)?).await?)?;
        ensure!(
            page.total <= limit && page.pages <= max_pages,
            "TalentBrew board exceeds configured cap"
        );
        if let Some(previous) = expected {
            ensure!(
                previous == (page.total, page.pages),
                "TalentBrew counts changed during scan"
            );
        } else {
            expected = Some((page.total, page.pages));
        }
        for row in page.rows {
            ensure!(
                ids.insert(row.id.clone()),
                "TalentBrew duplicate posting across pages"
            );
            all.push(row);
        }
        if page.next.is_none() {
            ensure!(all.len() == page.total, "TalentBrew partial category");
            let mut jobs = Vec::new();
            for row in all {
                jobs.push(
                    detail(board, &row, &get(http, &row.url).await?)
                        .with_context(|| format!("TalentBrew detail {}", row.url))?,
                );
            }
            return Ok(Some(jobs));
        }
    }
    anyhow::bail!("TalentBrew exceeded page cap")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture_page(board: Board, n: usize, total: usize, ids: &[usize]) -> String {
        let rows=ids.iter().map(|id|{
            let extra=match board.kind{
                Kind::Sony=>r#"<span class="job-type">Full time</span><span class="division">Corporate</span><span class="job-location"><strong>Culver City, California</strong><span class="remote-field">(Hybrid)</span></span>"#.to_owned(),
                Kind::Cedars=>format!(r#"<span class="job-location">Los Angeles, CA</span><span class="job-id">Req ID: {id}</span><span class="job-categories">IT</span>"#)
            };
            format!(r#"<li><a data-job-id="{id}" href="/job/local/engineer/{org}/{id}"><h2>Engineer {id}</h2>{extra}</a></li>"#,org=board.org)
        }).collect::<String>();
        let pages = total.div_ceil(15);
        let (next, cls, hidden) = if n < pages {
            (board.page(n + 1).unwrap(), "next", "")
        } else {
            (
                board.page(n).unwrap(),
                "next disabled",
                "aria-hidden=\"true\"",
            )
        };
        format!(
            r#"<section id="search-results" data-organization-ids="{org}" data-facet-term="{facet}" data-facet-type="1" data-current-page="{n}" data-keywords="" data-location="" data-active-facet-id="0" data-sort-criteria="0" data-sort-direction="0" data-total-job-results="{total}" data-total-results="{total}" data-total-pages="{pages}" data-records-per-page="15"><section id="search-results-list"><ul>{rows}</ul></section><a class="{cls}" href="{next}" {hidden}>Next</a></section>"#,
            org = board.org,
            facet = board.facet
        )
    }
    fn fixture_detail(board: Board, row: &Row) -> String {
        let (req,location,region,employment,dest,req_label)=match board.kind{
            Kind::Sony=>(format!("JR{}",row.id),"Culver City","California","Full time",format!("https://spe.wd1.myworkdayjobs.com/SonyPicturesEntertainment/job/Culver-City/Engineer_JR{}/apply",row.id),"REQ ID"),
            Kind::Cedars=>(row.id.clone(),"Los Angeles","CA","Full-time regular",format!("https://jobs.cshs.org/#en/sites/CX_2001/job/{}/apply/email",row.id),"Job ID")
        };
        format!(
            r#"<link rel="canonical" href="{url}"><script type="application/ld+json">{{"@type":"JobPosting","url":"{url}","title":"{title}","hiringOrganization":{{"name":"{company}"}},"identifier":{{"value":"{req}"}},"datePosted":"2026-12-01","employmentType":"{employment}","jobLocation":[{{"address":{{"addressLocality":"{location}","addressRegion":"{region}"}}}}]}}</script><section id="ajd-header" data-org-id="{org}" data-job-id="{id}"><h1 class="ajd_header__job-title">{title}</h1><a class="job-apply" data-selector-name="job-apply-link" data-job-id="{id}" data-job-organization-id="{org}" data-apply-url="{dest}" href="{dest}">Apply</a></section><section class="job-description" data-org-id="{org}" data-job-id="{id}"><span class="job-id job-info">{req_label} {req}</span><span class="job-date job-info">Date posted 12/01/2026</span><div class="ats-description"><p>Maintain and design software.</p><h2>Qualifications</h2><p>Experience equivalent to a degree.</p></div></section>"#,
            url = row.url,
            title = row.title,
            company = board.json_company,
            org = board.org,
            id = row.id
        )
    }
    #[test]
    fn category_pagination_and_identity() {
        for board in [SONY, CEDARS] {
            assert_eq!(detect(&board.url().unwrap()).unwrap().0, board.key());
            assert!(detect(&board.page(2).unwrap()).is_none());
            let p = fixture_page(board, 1, 16, &(1..=15).collect::<Vec<_>>());
            let page = listing(board, 1, &p).unwrap();
            assert_eq!(page.total, 16);
            assert_eq!(page.rows.len(), 15);
            assert_eq!(page.next, Some(board.page(2).unwrap()));
            let next = fixture_page(board, 2, 16, &[16]);
            assert!(listing(board, 2, &next).unwrap().next.is_none());
            assert!(listing(
                board,
                1,
                &p.replace("data-current-page=\"1\"", "data-current-page=\"2\"")
            )
            .is_err());
            assert!(listing(
                board,
                1,
                &p.replace(
                    "data-total-job-results=\"16\"",
                    "data-total-job-results=\"15\""
                )
            )
            .is_err());
            assert!(listing(
                board,
                1,
                &p.replace("data-job-id=\"2\"", "data-job-id=\"1\"")
            )
            .is_err());
            assert!(listing(
                board,
                1,
                &p.replace("data-keywords=\"\"", "data-keywords=\"engineer\"")
            )
            .is_err());
            assert!(listing(board, 1, &fixture_page(board, 1, 16, &[1])).is_err());
            assert!(listing(
                board,
                1,
                &p.replace("class=\"next\"", "class=\"next disabled\"")
            )
            .is_err());
        }
    }
    #[test]
    fn detail_scope_and_apply_matching() {
        for board in [SONY, CEDARS] {
            let p = listing(board, 2, &fixture_page(board, 2, 16, &[16])).unwrap();
            let row = &p.rows[0];
            let html = fixture_detail(board, row);
            let j = detail(board, row, &html).unwrap();
            assert_eq!(j.external_id, "16");
            assert!(j.description.contains("Qualifications"));
            assert!(!j.description.contains("<p>"));
            assert!(detail(
                board,
                row,
                &html.replace("data-job-id=\"16\"", "data-job-id=\"17\"")
            )
            .is_err());
            assert!(detail(board, row, &html.replace("Engineer 16", "Engineer 17")).is_err());
            if board.kind == Kind::Sony {
                assert!(detail(board, row, &html.replace("_JR16/apply", "_JR16-1/apply")).is_ok());
                assert!(
                    detail(board, row, &html.replace("_JR16/apply", "_JR160-1/apply")).is_err()
                );
                assert!(
                    detail(board, row, &html.replace("_JR16/apply", "_JR16-foo/apply")).is_err()
                );
            }
            assert!(detail(
                board,
                row,
                &html.replace("class=\"job-apply\"", "class=\"not-apply\"")
            )
            .is_err());
            assert!(detail(
                board,
                row,
                &html
                    .replace("spe.wd1.myworkdayjobs.com", "example.org")
                    .replace("jobs.cshs.org", "example.org")
            )
            .is_err());
            assert!(detail(
                board,
                row,
                &html.replace(
                    "\"datePosted\":",
                    "\"validThrough\":\"2020-01-01\",\"datePosted\":"
                )
            )
            .is_err());
        }
    }
    #[tokio::test]
    #[ignore = "live scoped Sony public category"]
    async fn live_talentbrew_sony() {
        live_category(SONY).await;
    }
    #[tokio::test]
    #[ignore = "live scoped Cedars public category"]
    async fn live_talentbrew_cedars() {
        live_category(CEDARS).await;
    }
    async fn live_category(board: Board) {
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
        cfg.max_generic_jobs = 100;
        cfg.max_generic_pages = 10;
        let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
        let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
        let scanner = Scanner::new(db.clone(), http, browser, cfg);
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: board.key(),
                careers_url: board.url().unwrap().to_string(),
                company_name: Some(board.company.into()),
                company_domain: None,
                discovered_from: "live-talentbrew".into(),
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
