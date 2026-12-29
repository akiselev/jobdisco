//! Public NEOGOV agency listing, as requested by its own careers shell.
//! Only unfiltered external agency boards; no applications or sign-in calls.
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

const HOST: &str = "www.governmentjobs.com";
const ROWS_PER_PAGE: usize = 10;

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
fn exactly_one<'a>(doc: &'a Html, css: &str) -> Result<ElementRef<'a>> {
    let selector = sel(css);
    let mut all = doc.select(&selector);
    let result = all
        .next()
        .with_context(|| format!("missing NEOGOV {css}"))?;
    ensure!(all.next().is_none(), "ambiguous NEOGOV {css}");
    Ok(result)
}
fn one_child<'a>(node: ElementRef<'a>, css: &str) -> Result<ElementRef<'a>> {
    let selector = sel(css);
    let mut all = node.select(&selector);
    let result = all
        .next()
        .with_context(|| format!("missing NEOGOV {css}"))?;
    ensure!(all.next().is_none(), "ambiguous NEOGOV {css}");
    Ok(result)
}
fn agency_token(s: &str) -> bool {
    !s.is_empty()
        && !matches!(s, "home" | "jobs" | "search" | "index" | "applications")
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}
fn host(u: &Url) -> bool {
    u.host_str() == Some(HOST) && validate_public_url(u).is_ok()
}
fn parts(u: &Url) -> Vec<&str> {
    u.path()
        .trim_end_matches('/')
        .trim_start_matches('/')
        .split('/')
        .collect()
}
fn board_agency(u: &Url) -> Option<&str> {
    if !host(u) || u.query().is_some() || u.fragment().is_some() {
        return None;
    }
    match parts(u).as_slice() {
        ["careers", agency] if agency_token(agency) => Some(agency),
        _ => None,
    }
}
fn detail_parts(u: &Url) -> Option<(&str, &str)> {
    if !host(u) || u.query().is_some() || u.fragment().is_some() {
        return None;
    }
    match parts(u).as_slice() {
        ["careers", agency, "jobs", id, slug]
            if agency_token(agency)
                && !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_digit())
                && !slug.is_empty() =>
        {
            Some((agency, id))
        }
        _ => None,
    }
}
pub(crate) fn detect(u: &Url) -> Option<(String, String)> {
    // A public job link has its owning agency in the path. Do not treat
    // promotional/transfer or filtered listing URLs as unfiltered boards.
    let agency = board_agency(u).or_else(|| detail_parts(u).map(|(a, _)| a))?;
    Some((
        format!("neogov-{agency}"),
        format!("https://{HOST}/careers/{agency}"),
    ))
}
fn list_url(agency: &str, page: usize, sort: &str) -> Result<Url> {
    let mut u = Url::parse(&format!("https://{HOST}/careers/home/index"))?;
    u.query_pairs_mut().append_pair("agency", agency);
    if page > 1 {
        u.query_pairs_mut().append_pair("page", &page.to_string());
    }
    let (field, direction) = sort
        .split_once('|')
        .context("NEOGOV default sort invalid")?;
    ensure!(
        matches!(
            field,
            "PositionTitle" | "PostingDate" | "ClosingDate" | "Salary"
        ) && matches!(direction, "Ascending" | "Descending"),
        "NEOGOV unknown sort"
    );
    u.query_pairs_mut().append_pair("sort", field).append_pair(
        "isDescendingSort",
        if direction == "Descending" {
            "true"
        } else {
            "false"
        },
    );
    Ok(u)
}
fn verify_shell(agency: &str, html: &str) -> Result<String> {
    let doc = Html::parse_document(html);
    let banner = exactly_one(&doc, ".agency-banner-heading")?;
    ensure!(!compact(banner).is_empty(), "NEOGOV agency heading missing");
    let link = one_child(banner, "a[href]")?;
    ensure!(
        link.value().attr("href") == Some(format!("/careers/{agency}").as_str()),
        "NEOGOV agency shell identity changed"
    );
    exactly_one(&doc, "#job-list-container")?;
    ensure!(
        doc.select(&sel("script[src]")).any(|n| n
            .value()
            .attr("src")
            .is_some_and(|s| s.starts_with("/bundles/scripts/AgencyPages/search?"))),
        "NEOGOV public listing frontend not identified"
    );
    let sort = exactly_one(&doc, "#manage-bar[data-default-sort-type]")?
        .value()
        .attr("data-default-sort-type")
        .context("NEOGOV missing sort")?
        .to_owned();
    list_url(agency, 1, &sort)?; // validate only actual public frontend sort values
    Ok(sort)
}
#[derive(Debug)]
struct Row {
    id: String,
    url: Url,
    title: String,
    location: String,
    status: Option<String>,
}
struct Page {
    total: usize,
    rows: Vec<Row>,
    more: bool,
}
fn listing(agency: &str, page: usize, sort: &str, html: &str) -> Result<Page> {
    let doc = Html::parse_document(html);
    let total = compact(exactly_one(&doc, "#job-postings-number")?)
        .replace(',', "")
        .parse::<usize>()?;
    // The empty-board layout has not been independently verified.
    ensure!(total > 0, "NEOGOV empty listing not independently verified");
    let before = (page - 1)
        .checked_mul(ROWS_PER_PAGE)
        .context("NEOGOV page overflow")?;
    ensure!(before < total, "NEOGOV page beyond count");
    let current = list_url(agency, page, sort)?;
    let current_links = doc.select(&sel("a[aria-current=page]")).collect::<Vec<_>>();
    ensure!(
        !current_links.is_empty(),
        "missing NEOGOV current-page marker"
    );
    for a in current_links {
        ensure!(
            compact(a).parse::<usize>()? == page
                && current.join(
                    a.value()
                        .attr("href")
                        .context("NEOGOV pagination missing URL")?
                )? == current,
            "NEOGOV pagination identity changed"
        );
    }
    let list = exactly_one(&doc, "ul.job-listing-container")?;
    let mut ids = BTreeSet::new();
    let mut rows = Vec::new();
    for li in list.select(&sel("li.list-item[data-job-id]")) {
        let id = li
            .value()
            .attr("data-job-id")
            .context("missing NEOGOV row ID")?;
        let link = one_child(li, "h3.job-item-link-container a.item-details-link[href]")?;
        let url = current.join(link.value().attr("href").unwrap())?;
        ensure!(
            detail_parts(&url) == Some((agency, id)) && ids.insert(id.to_owned()),
            "invalid, duplicate or cross-agency NEOGOV posting"
        );
        let title = compact(link);
        let location = compact(one_child(li, "ul.list-meta > li:first-child")?);
        let statuses = li
            .select(&sel(".list-entry-ends"))
            .map(compact)
            .collect::<Vec<_>>();
        ensure!(statuses.len() <= 1, "NEOGOV ambiguous listing status");
        let status = statuses.into_iter().next().filter(|s| !s.is_empty());
        ensure!(
            !title.is_empty() && !location.is_empty(),
            "incomplete NEOGOV listing row"
        );
        rows.push(Row {
            id: id.into(),
            url,
            title,
            location,
            status,
        });
    }
    ensure!(
        rows.len() == ROWS_PER_PAGE.min(total - before),
        "NEOGOV visible job count doesn't match advertised count"
    );
    let more = before + rows.len() < total;
    let next = doc.select(&sel("a[rel=next]")).collect::<Vec<_>>();
    ensure!(!next.is_empty(), "missing NEOGOV next-page control");
    for a in next {
        ensure!(
            a.value().attr("aria-disabled") == Some(if more { "false" } else { "true" }),
            "NEOGOV next-page state conflicts with count"
        );
        if more {
            // The two responsive pager copies link to the applications UI,
            // but the careers frontend explicitly requests /careers/home/index
            // with agency and page. Validate the numeric pager signal without
            // fetching the applications URL.
            let u = current.join(a.value().attr("href").context("missing NEOGOV next page")?)?;
            let q = u.query_pairs().collect::<Vec<_>>();
            ensure!(
                u.origin() == current.origin()
                    && u.path() == "/applications/index"
                    && u.fragment().is_none()
                    && q.len() == 1
                    && q[0].0 == "page"
                    && q[0].1.as_ref().parse::<usize>()? == page + 1,
                "NEOGOV next page target mismatch"
            );
        } else {
            ensure!(
                a.value().attr("href").is_none(),
                "NEOGOV terminal page has active next link"
            );
        }
    }
    Ok(Page { total, rows, more })
}
fn summary_fields(summary: ElementRef<'_>) -> Result<BTreeMap<String, String>> {
    let mut fields = BTreeMap::new();
    for block in summary.select(&sel(".term-block")) {
        let label = compact(one_child(block, ".term-description")?);
        let value = compact(one_child(block, ".span8")?);
        ensure!(
            !label.is_empty() && fields.insert(label, value).is_none(),
            "duplicate NEOGOV detail field"
        );
    }
    Ok(fields)
}
fn date(s: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%m/%d/%Y").context("invalid NEOGOV date")
}
fn check_closing(
    closing: Option<&str>,
    status: Option<&str>,
    meta: &Value,
    now: DateTime<Utc>,
) -> Result<()> {
    let Some(closing) = closing else {
        ensure!(
            status.is_none() && meta.get("validThrough").is_none(),
            "NEOGOV missing closing date despite advertised status"
        );
        return Ok(());
    };
    if closing == "Continuous" {
        ensure!(
            status == Some("Continuous") && meta.get("validThrough").is_none(),
            "NEOGOV continuous status mismatch"
        );
        return Ok(());
    }
    ensure!(
        status.is_some_and(|s| s.starts_with("Closes in ") || s == "Closes today"),
        "NEOGOV listing/detail closing status mismatch"
    );
    let dt = NaiveDateTime::parse_from_str(closing, "%m/%d/%Y %I:%M %p Pacific")
        .context("unrecognized NEOGOV closing time")?;
    // Reject conservatively within the possible one-hour Pacific DST
    // ambiguity; never claim that a past deadline is open.
    let earliest_utc = (dt + Duration::hours(7)).and_utc();
    ensure!(
        now < earliest_utc,
        "NEOGOV posting expired or within deadline ambiguity"
    );
    if let Some(value) = meta.get("validThrough") {
        let value = value
            .as_str()
            .context("invalid NEOGOV JSON-LD validThrough")?;
        ensure!(
            NaiveDate::parse_from_str(value, "%Y-%m-%d")? == dt.date(),
            "NEOGOV structured closing date mismatch"
        );
    }
    Ok(())
}
fn future_window(notice: &str, closing: &str, now: DateTime<Utc>) -> Result<bool> {
    const PREFIX: &str = "Please note that applications will ONLY be accepted ";
    let notice = notice
        .strip_prefix(PREFIX)
        .context("NEOGOV unexpected application-window notice")?;
    let (start, end) = notice
        .split_once(", through ")
        .context("NEOGOV application window missing end")?;
    let (end, time) = end
        .rsplit_once(", at ")
        .context("NEOGOV application window missing closing time")?;
    let start = NaiveDate::parse_from_str(start, "%A, %B %d, %Y")?;
    let end = NaiveDate::parse_from_str(end, "%A, %B %d, %Y")?;
    let time = chrono::NaiveTime::parse_from_str(
        &time.trim_end_matches('.').to_ascii_uppercase(),
        "%I:%M %p",
    )?;
    ensure!(
        start <= end
            && end.and_time(time)
                == NaiveDateTime::parse_from_str(closing, "%m/%d/%Y %I:%M %p Pacific")?,
        "NEOGOV application window conflicts with deadline"
    );
    Ok(now.date_naive() < start)
}
fn detail(row: &Row, html: &str, now: DateTime<Utc>) -> Result<Option<JobDraft>> {
    let doc = Html::parse_document(html);
    let (agency, id) = detail_parts(&row.url).context("invalid NEOGOV detail identity")?;
    let summary = exactly_one(&doc, ".summary.container[data-job-id]")?;
    ensure!(
        summary.value().attr("data-job-id") == Some(id)
            && row.id == id
            && summary.value().attr("data-job-source") == Some("0"),
        "NEOGOV public detail identity changed"
    );
    let printing_link = Url::parse(
        summary
            .value()
            .attr("data-printing-url")
            .context("missing NEOGOV printing identity")?,
    )?;
    ensure!(
        host(&printing_link)
            && printing_link.path() == format!("/careers/{agency}/jobs/newprint/{id}")
            && printing_link.query().is_none()
            && printing_link.fragment().is_none(),
        "NEOGOV detail agency mismatch"
    );
    ensure!(
        compact(one_child(summary, "h1.title")?) == row.title,
        "NEOGOV detail title changed"
    );
    let mut metadata = Vec::new();
    for node in doc.select(&sel("script[type='application/ld+json']")) {
        let value: Value = serde_json::from_str(&node.text().collect::<String>())?;
        if value.get("@type").and_then(Value::as_str) == Some("JobPosting") {
            metadata.push(value);
        }
    }
    ensure!(
        metadata.len() == 1,
        "missing/ambiguous NEOGOV JobPosting structured record"
    );
    let meta = &metadata[0];
    ensure!(
        meta.get("title").and_then(Value::as_str).map(str::trim) == Some(row.title.as_str())
            && meta.get("directApply").and_then(Value::as_bool) == Some(true),
        "NEOGOV structured posting identity changed"
    );
    let company = meta
        .pointer("/hiringOrganization/name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .context("missing NEOGOV employer")?
        .to_owned();
    let fields = summary_fields(summary)?;
    let field = |k: &str| fields.get(k).filter(|s| !s.is_empty()).cloned();
    let location = field("Location").context("missing NEOGOV location")?;
    ensure!(
        summary.value().attr("data-location") == Some(location.as_str())
            && location == row.location,
        "NEOGOV detail/listing location mismatch"
    );
    let opening = date(&field("Opening Date").context("missing NEOGOV opening")?)?;
    let published = meta
        .get("datePosted")
        .and_then(Value::as_str)
        .context("missing NEOGOV datePosted")?;
    ensure!(
        NaiveDate::parse_from_str(published, "%Y-%m-%d")? == opening && opening <= now.date_naive(),
        "NEOGOV opening date mismatch"
    );
    let closing = field("Closing Date");
    let details = exactly_one(&doc, "#details-info")?;
    let description = compact(details);
    // A listed Police Trainee bulletin retains JSON-LD directApply=true
    // even when the employer explicitly stops accepting applications.
    // Only the exact scoped, leading status notice and both CTA absences
    // authorize exclusion. Missing CTA alone is not a closed job.
    let explicit_closed = description
        .starts_with("Currently not accepting applications at this time.")
        && details
            .select(&sel("strong"))
            .any(|e| compact(e) == "Currently not accepting applications at this time.");
    if explicit_closed
        && doc
            .select(&sel("#apply-button, #apply-button-footer"))
            .next()
            .is_none()
        && closing.is_none()
        && row.status.is_none()
        && meta.get("validThrough").is_none()
    {
        return Ok(None);
    }
    ensure!(!explicit_closed, "NEOGOV contradictory closure status");
    check_closing(closing.as_deref(), row.status.as_deref(), meta, now)?;
    // An incumbent agency can advertise a bulletin before the actual
    // application window. Its datePosted/opening date is the bulletin date,
    // not permission to deem an earlyApply-unavailable bulletin active.
    if doc
        .select(&sel("#apply-button, #apply-button-footer"))
        .next()
        .is_none()
    {
        let notices = details
            .select(&sel("u"))
            .map(compact)
            .filter(|s| s.starts_with("Please note that applications will ONLY be accepted "))
            .collect::<Vec<_>>();
        if notices.len() == 1
            && description.starts_with(&notices[0])
            && future_window(
                &notices[0],
                closing
                    .as_deref()
                    .context("NEOGOV missing future closing date")?,
                now,
            )?
        {
            return Ok(None);
        }
    }

    for css in ["#apply-button", "#apply-button-footer"] {
        let button = exactly_one(&doc, css)?;
        ensure!(
            button.value().name() == "button"
                && compact(button) == "Apply"
                && button.value().attr("disabled").is_none()
                && button.value().attr("aria-disabled") != Some("true"),
            "NEOGOV Apply not available"
        );
    }
    // The JSON-LD description is entity-escaped HTML; use the visible
    // detail tab instead, preventing markup leakage and retaining sections.
    ensure!(description.len() >= 30, "NEOGOV detail description missing");
    Ok(Some(JobDraft {
        external_id: id.into(),
        canonical_url: row.url.to_string(),
        apply_url: row.url.to_string(),
        company,
        title: row.title.clone(),
        description,
        location: Some(location),
        remote: None,
        department: field("Department").or_else(|| field("Cabinet")),
        employment_type: field("Job Type"),
        compensation: field("Salary"),
        published_at: Some(published.to_owned()),
        raw: serde_json::json!({"extractor":"neogov_public_html","job_number":field("Job Number"),"closing_date":closing}),
    }))
}
async fn get(http: &HttpFetcher, url: &Url) -> Result<String> {
    let r = http.get_text(url.as_str(), FetchOptions::html()).await?;
    ensure!(
        r.status == 200 && Url::parse(&r.final_url)? == *url,
        "NEOGOV unexpected response or redirect"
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
    if !host(&requested) {
        return Ok(None);
    }
    let agency = board_agency(&requested)
        .context("NEOGOV source must be unfiltered public agency board URL")?;
    let board = Url::parse(&format!("https://{HOST}/careers/{agency}"))?;
    let sort = verify_shell(agency, &get(http, &board).await?)?;
    let mut rows = Vec::new();
    let mut ids = BTreeSet::new();
    let mut expected = None;
    for n in 1..=max_pages {
        let page = listing(
            agency,
            n,
            &sort,
            &get(http, &list_url(agency, n, &sort)?).await?,
        )?;
        ensure!(
            page.total <= limit,
            "NEOGOV advertised count exceeds configured job cap"
        );
        if let Some(expected) = expected {
            ensure!(
                expected == page.total,
                "NEOGOV advertised count changed during scan"
            );
        } else {
            expected = Some(page.total);
        }
        for row in page.rows {
            ensure!(
                ids.insert(row.id.clone()),
                "duplicate NEOGOV job across pages"
            );
            rows.push(row);
        }
        if !page.more {
            ensure!(rows.len() == page.total, "NEOGOV partial listing");
            let mut jobs = Vec::new();
            for row in rows {
                if let Some(job) = detail(&row, &get(http, &row.url).await?, Utc::now())
                    .with_context(|| format!("NEOGOV detail {}", row.url))?
                {
                    jobs.push(job);
                }
            }
            return Ok(Some(jobs));
        }
    }
    anyhow::bail!("NEOGOV listing exceeded page cap")
}

#[cfg(test)]
mod tests {
    use super::*;
    const SORT: &str = "PositionTitle|Ascending";

    fn fixture_page(ids: &[usize], total: usize, current: usize) -> String {
        let rows = ids.iter().map(|id| format!(
            r#"<li class="list-item" data-job-id="{id}"><h3 class="job-item-link-container"><a class="item-details-link" href="/careers/acme/jobs/{id}/engineer">Engineer {id}</a></h3><ul class="list-meta"><li>Pasadena, CA</li></ul><span class="list-entry-ends">Continuous</span></li>"#
        )).collect::<String>();
        let href = list_url("acme", current, SORT).unwrap();
        let relative = format!("{}?{}", href.path(), href.query().unwrap()).replace('&', "&amp;");
        let next = if current * ROWS_PER_PAGE < total {
            format!(
                r#"<a rel="next" aria-disabled="false" href="/applications/index?page={}">Next</a>"#,
                current + 1
            )
        } else {
            r#"<a rel="next" aria-disabled="true">Next</a>"#.to_owned()
        };
        format!(
            r#"<span id="job-postings-number">{total}</span><ul class="job-listing-container">{rows}</ul><table><tr><th class="job-table-title" data-job-id="1">Duplicate responsive layout</th></tr></table><a aria-current="page" href="{relative}">{current}</a>{next}<a aria-current="page" href="{relative}">{current}</a>{next}"#
        )
    }
    fn fixture_detail(id: usize) -> String {
        let fields=[("Location","Pasadena, CA"),("Opening Date","10/1/2026"),("Closing Date","Continuous"),("Department","IT"),("Job Number","26-01"),("Job Type","Full-Time"),("Salary","$100,000 Annually")].iter()
            .map(|(label,value)|format!(r#"<div class="term-block"><div class="term-description">{label}</div><div class="span8">{value}</div></div>"#)).collect::<String>();
        format!(
            r#"<script type="application/ld+json">{{"@type":"JobPosting","title":"Engineer {id}","directApply":true,"datePosted":"2026-10-01","hiringOrganization":{{"name":"City of Acme"}},"description":"&lt;p&gt;Encoded&lt;/p&gt;"}}</script><div class="summary container" data-job-id="{id}" data-job-source="0" data-location="Pasadena, CA" data-printing-url="https://www.governmentjobs.com/careers/acme/jobs/newprint/{id}"><h1 class="title">Engineer {id}</h1>{fields}</div><div id="details-info"><p>Responsible for reliable technical systems.</p><h2>Qualifications</h2><p>Experience in engineering and related disciplines.</p></div><button id="apply-button">Apply</button><button id="apply-button-footer">Apply</button>"#
        )
    }
    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-29T04:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }
    #[test]
    fn agency_scope_and_pagination() {
        let u = Url::parse("https://www.governmentjobs.com/careers/acme/jobs/1/engineer").unwrap();
        assert_eq!(
            detect(&u).unwrap().1,
            "https://www.governmentjobs.com/careers/acme"
        );
        for u in [
            "https://www.governmentjobs.com/careers/acme/promotionaljobs",
            "https://www.governmentjobs.com/careers/acme?keyword=engineer",
            "https://www.governmentjobs.com/careers/home/index?agency=acme",
            "https://www.governmentjobs.com/careers/acme/jobs/newprint/1",
            "https://evil.example/careers/acme",
        ] {
            assert!(detect(&Url::parse(u).unwrap()).is_none(), "{u}");
        }
        let shell = r#"<h2 class="agency-banner-heading"><a href="/careers/acme">Acme</a></h2><div id="job-list-container"></div><div id="manage-bar" data-default-sort-type="PositionTitle|Ascending"></div><script src="/bundles/scripts/AgencyPages/search?v=1"></script>"#;
        assert_eq!(verify_shell("acme", shell).unwrap(), SORT);
        assert!(verify_shell("wrong", shell).is_err());
        let p = fixture_page(&(1..=10).collect::<Vec<_>>(), 11, 1);
        assert!(listing("acme", 1, SORT, &p).unwrap().more);
        let end = fixture_page(&[11], 11, 2);
        assert!(!listing("acme", 2, SORT, &end).unwrap().more);
        assert!(listing("acme", 2, SORT, &end.replace("page=2", "page=3")).is_err());
        assert!(listing("acme", 1, SORT, &p.replace("jobs/2/", "jobs/1/")).is_err());
        assert!(listing(
            "acme",
            1,
            SORT,
            &p.replace("/careers/acme/jobs/1/", "/careers/other/jobs/1/")
        )
        .is_err());
        assert!(listing(
            "acme",
            1,
            SORT,
            &p.replace("/applications/index?page=2", "/applications/index?page=3")
        )
        .is_err());
        assert!(listing("acme", 1, SORT, &fixture_page(&[1], 11, 1)).is_err());
    }
    #[test]
    fn public_detail_identity_and_closure() {
        let page = listing("acme", 1, SORT, &fixture_page(&[1], 1, 1)).unwrap();
        let mut row = page.rows.into_iter().next().unwrap();
        let html = fixture_detail(1);
        let job = detail(&row, &html, now()).unwrap().unwrap();
        assert_eq!(job.external_id, "1");
        assert!(job.description.contains("Qualifications"));
        assert!(!job.description.contains("&lt;"));
        assert!(detail(&row, &html.replace("newprint/1", "newprint/2"), now()).is_err());
        assert!(detail(
            &row,
            &html.replace(
                "<button id=\"apply-button\">",
                "<button disabled id=\"apply-button\">"
            ),
            now()
        )
        .is_err());
        assert!(detail(&row, &html.replace("Engineer 1", "Engineer 2"), now()).is_err());
        let closed=html.replace(r#"<div class="term-block"><div class="term-description">Closing Date</div><div class="span8">Continuous</div></div>"#,"")
            .replace(r#"<button id="apply-button">Apply</button><button id="apply-button-footer">Apply</button>"#,"")
            .replace("<p>Responsible","<p><strong>Currently not accepting applications at this time.</strong></p><p>Responsible");
        row.status = None;
        assert!(detail(&row, &closed, now()).unwrap().is_none());
        assert!(detail(
            &row,
            &closed.replace(
                "Currently not accepting applications at this time.",
                "No status."
            ),
            now()
        )
        .is_err());
        let open_no_date=html.replace(r#"<div class="term-block"><div class="term-description">Closing Date</div><div class="span8">Continuous</div></div>"#,"");
        assert!(detail(&row, &open_no_date, now()).unwrap().is_some());
        row.status = Some("Closes in 3 days".into());
        assert!(detail(
            &row,
            &html.replace("Continuous", "12/31/2026 5:00 PM Pacific"),
            now()
        )
        .unwrap()
        .is_some());
        assert!(detail(
            &row,
            &html.replace("Continuous", "12/20/2026 5:00 PM Pacific"),
            now()
        )
        .is_err());
    }

    #[test]
    fn future_application_window_requires_matching_deadline() {
        let notice="Please note that applications will ONLY be accepted Thursday, December 31, 2026, through Thursday, January 14, 2027, at 11:59 pm.";
        assert!(future_window(notice, "1/14/2027 11:59 PM Pacific", now()).unwrap());
        assert!(future_window(notice, "1/13/2027 11:59 PM Pacific", now()).is_err());
        let opened = DateTime::parse_from_rfc3339("2027-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(!future_window(notice, "1/14/2027 11:59 PM Pacific", opened).unwrap());
    }
    #[tokio::test]
    #[ignore = "live public agency scan with bounded local test DB"]
    async fn live_neogov_pasadena() {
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
        cfg.max_generic_pages = 12;
        let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
        let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
        let scanner = Scanner::new(db.clone(), http, browser, cfg);
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: "neogov-pasadena".into(),
                careers_url: "https://www.governmentjobs.com/careers/pasadena".into(),
                company_name: Some("City of Pasadena".into()),
                company_domain: None,
                discovered_from: "live-neogov-test".into(),
                fetch_mode: FetchMode::Http,
                metadata: Value::Null,
            })
            .unwrap();
        let r = scanner.scan_tenant(tenant).await;
        eprintln!(
            "Pasadena: {} jobs, {} changed, {:?}; {:?}",
            r.jobs_seen, r.jobs_changed, r.transport, r.error
        );
        assert!(r.error.is_none() && r.jobs_seen > 0);
    }
}
