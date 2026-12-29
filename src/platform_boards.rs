//! Public job-board payloads and server-rendered frames. Treat each source
//! as a complete snapshot or fail; no browser identities, credentials,
//! application-form requests, or script execution.
use crate::{
    extract::{extract_page, strip_html},
    http::{validate_public_url, FetchOptions, HttpFetcher},
    model::{JobDraft, Tenant},
};
use anyhow::{ensure, Context, Result};
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

fn sel(css: &str) -> Selector {
    Selector::parse(css).expect("static selector")
}
fn compact_text(e: ElementRef<'_>) -> String {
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
        .map(compact_text)
        .filter(|s| !s.is_empty())
}
fn value(v: &Value, key: &str) -> Option<String> {
    let x = v.get(key)?;
    match x {
        Value::String(s) => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
    .filter(|x| !x.is_empty())
}
fn known_host(u: &Url, suffix: &str) -> bool {
    u.scheme() == "https"
        && u.host_str().is_some_and(|h| {
            h.strip_suffix(suffix)
                .is_some_and(|k| !k.is_empty() && !k.contains('.'))
        })
        && validate_public_url(u).is_ok()
}
fn uuid(s: &str) -> Option<String> {
    let id = uuid::Uuid::parse_str(s).ok()?.to_string();
    (id == s.to_ascii_lowercase()).then_some(id)
}
fn pinpoint_posting(u: &Url) -> Option<String> {
    if !known_host(u, ".pinpointhq.com") {
        return None;
    }
    let parts = u
        .path_segments()?
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    match parts.as_slice() {
        ["postings", id] => uuid(id),
        [lang, "postings", id]
            if lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_alphabetic()) =>
        {
            uuid(id)
        }
        _ => None,
    }
}
fn pay_board(u: &Url) -> Option<String> {
    if u.host_str() != Some("recruiting.paylocity.com") || validate_public_url(u).is_err() {
        return None;
    }
    let parts = u
        .path_segments()?
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if parts.len() < 4
        || parts.len() > 5
        || !parts[0].eq_ignore_ascii_case("recruiting")
        || !parts[1].eq_ignore_ascii_case("jobs")
        || !parts[2].eq_ignore_ascii_case("all")
    {
        return None;
    }
    uuid(parts[3])
}
fn applicant_id(u: &Url) -> Option<&str> {
    if !known_host(u, ".applicantpro.com") || u.query().is_some() || u.fragment().is_some() {
        return None;
    }
    let id = u.path().strip_prefix("/iframe/")?.strip_suffix(".html")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}
fn bamboo_id(u: &Url) -> Option<&str> {
    if !known_host(u, ".bamboohr.com") {
        return None;
    }
    let id = u.path().strip_prefix("/careers/")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}
// Jobvite's public, unfiltered server-rendered listing. The tenant path
// must be exact; linked detail URLs identify jobs, not separate tenants.
fn jobvite_parts(u: &Url) -> Option<(&str, Option<&str>)> {
    if u.host_str() != Some("jobs.jobvite.com") || validate_public_url(u).is_err() {
        return None;
    }
    let parts = u
        .path_segments()?
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>();
    let parts = if parts.first() == Some(&"careers") {
        &parts[1..]
    } else {
        &parts[..]
    };
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    match parts {
        [tenant, "jobs"] | [tenant, "jobs", "viewall"] if valid(tenant) => Some((tenant, None)),
        [tenant, "job", id] if valid(tenant) && valid(id) => Some((tenant, Some(id))),
        _ => None,
    }
}
#[derive(Debug)]
struct JobviteRow {
    url: Url,
    title: String,
    location: Option<String>,
}
fn jobvite_rows(board: &Url, html: &str, limit: usize) -> Result<Vec<JobviteRow>> {
    let (tenant, _) = jobvite_parts(board).context("missing Jobvite board")?;
    let doc = Html::parse_document(html);
    let has_tables = doc.select(&sel("table.jv-job-list")).next().is_some();
    let has_cards = doc.select(&sel("div.jv-job-list")).next().is_some();
    ensure!(
        has_tables ^ has_cards,
        "missing or ambiguous Jobvite listing template"
    );
    ensure!(
        doc.select(&sel("a[rel='next'], .pagination, .jv-pagination"))
            .next()
            .is_none(),
        "unverified Jobvite pagination"
    );
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    // The older template has <tr> rows; the view-all layout has cards
    // with one link encompassing both name and location.
    let selection = if has_tables {
        "table.jv-job-list tr"
    } else {
        "div.jv-job-list li.row"
    };
    for row in doc.select(&sel(selection)) {
        let links = row
            .select(&sel(if has_tables {
                "td.jv-job-list-name a[href]"
            } else {
                "a[href]"
            }))
            .collect::<Vec<_>>();
        if links.is_empty() {
            ensure!(
                row.select(&sel(".jv-job-list-name")).next().is_none(),
                "missing Jobvite job link"
            );
            continue;
        }
        ensure!(links.len() == 1, "ambiguous Jobvite posting link");
        let url = same_origin(board, links[0].value().attr("href").unwrap())?;
        let (owner, id) = jobvite_parts(&url).context("invalid Jobvite posting URL")?;
        ensure!(
            owner == tenant && id.is_some() && url.query().is_none() && url.fragment().is_none(),
            "Jobvite posting outside board"
        );
        let id = id.unwrap().to_owned();
        ensure!(seen.insert(id), "duplicate Jobvite ID");
        let title = if has_tables {
            compact_text(links[0])
        } else {
            row.select(&sel(".jv-job-list-name"))
                .next()
                .map(compact_text)
                .context("missing Jobvite card title")?
        };
        ensure!(!title.is_empty(), "missing Jobvite title");
        let location = row
            .select(&sel(".jv-job-list-location"))
            .next()
            .map(compact_text)
            .filter(|s| !s.is_empty());
        rows.push(JobviteRow {
            url,
            title,
            location,
        });
    }
    // An unrecognized link outside the listing may indicate a different or
    // partially rendered template; do not assert a complete snapshot.
    for a in doc.select(&sel("a[href]")) {
        if let Ok(url) = board.join(a.value().attr("href").unwrap()) {
            if let Some((owner, Some(id))) = jobvite_parts(&url) {
                ensure!(
                    owner == tenant && seen.contains(id),
                    "Jobvite posting outside listing tables"
                );
            }
        }
    }
    ensure!(
        !rows.is_empty() && rows.len() <= limit,
        "empty or over-limit Jobvite listing"
    );
    Ok(rows)
}
// Some Jobvite tenants use /jobs as a marketing landing page and publish
// a separate explicit same-tenant View All link. Never guess that URL.
fn jobvite_view_all(board: &Url, body: &str) -> Result<Option<Url>> {
    let (tenant, _) = jobvite_parts(board).context("missing Jobvite board")?;
    let doc = Html::parse_document(body);
    let expected = format!("/{tenant}/jobs/viewall");
    let mut links = BTreeSet::new();
    for link in doc.select(&sel("a[href]")) {
        if let Ok(u) = board.join(link.value().attr("href").unwrap()) {
            if u.origin() == board.origin()
                && u.path() == expected
                && u.query().is_none()
                && u.fragment().is_none()
            {
                links.insert(u);
            }
        }
    }
    ensure!(links.len() <= 1, "ambiguous Jobvite view-all link");
    Ok(links.into_iter().next())
}
fn jobvite_detail(board: &Url, row: &JobviteRow, html: &str, company: &str) -> Result<JobDraft> {
    let doc = Html::parse_document(html);
    let (_, id) = jobvite_parts(&row.url).context("missing Jobvite identity")?;
    let id = id.context("missing Jobvite job ID")?;
    let visible_title = field(&doc, "h2.jv-header").context("missing Jobvite detail title")?;
    ensure!(visible_title == row.title, "Jobvite title changed");
    let mut postings = Vec::new();
    for node in doc.select(&sel("script[type='application/ld+json']")) {
        if let Ok(v) = serde_json::from_str::<Value>(&node.text().collect::<String>()) {
            if v.get("@type").and_then(Value::as_str) == Some("JobPosting") {
                postings.push(v);
            }
        }
    }
    ensure!(
        postings.len() == 1,
        "missing or ambiguous Jobvite posting metadata"
    );
    let post = &postings[0];
    ensure!(
        value(post, "identifier").as_deref() == Some(id)
            && value(post, "title").as_deref() == Some(row.title.as_str()),
        "Jobvite metadata identity changed"
    );
    let description = doc
        .select(&sel(".jv-job-detail-description"))
        .next()
        .map(|e| strip_html(&e.inner_html()))
        .context("missing Jobvite description")?;
    ensure!(
        description.split_whitespace().count() >= 20,
        "empty Jobvite description"
    );
    let apply = row.url.join(&format!("{id}/apply"))?;
    let advertised = doc
        .select(&sel(
            ".jv-job-detail-top-actions a[href], .jv-job-detail-bottom-actions a[href]",
        ))
        .filter_map(|a| board.join(a.value().attr("href")?).ok())
        .any(|u| u == apply);
    ensure!(advertised, "missing Jobvite apply link");
    let company = value(post, "hiringOrganization")
        .or_else(|| {
            post.get("hiringOrganization")
                .and_then(|v| value(v, "name"))
        })
        .unwrap_or_else(|| company.to_owned());
    Ok(JobDraft {
        external_id: id.into(),
        canonical_url: row.url.to_string(),
        apply_url: apply.to_string(),
        company,
        title: row.title.clone(),
        description,
        location: row.location.clone(),
        remote: None,
        department: value(post, "industry"),
        employment_type: value(post, "employmentType"),
        compensation: None,
        published_at: value(post, "datePosted"),
        raw: serde_json::json!({"extractor":"jobvite_public_html"}),
    })
}

/// Discover only public, explicit board shapes. A Paylocity job detail cannot
/// identify a tenant from its numeric ID; extract its View All Jobs link first.
pub(crate) fn detect(u: &Url) -> Option<(&'static str, String, String)> {
    let host = u.host_str()?;
    if let Some((tenant, _)) = jobvite_parts(u) {
        return Some((
            "jobvite",
            format!("jobvite-{}", tenant.to_ascii_lowercase()),
            format!("https://jobs.jobvite.com/{tenant}/jobs"),
        ));
    }
    if known_host(u, ".bamboohr.com")
        && host != "www.bamboohr.com"
        && (matches!(u.path(), "/careers" | "/careers/" | "/jobs" | "/jobs/")
            || bamboo_id(u).is_some())
    {
        return Some(("bamboohr", host.into(), format!("https://{host}/careers")));
    }

    if known_host(u, ".pinpointhq.com")
        && (matches!(u.path(), "/" | "/jobs" | "/en" | "/en/jobs") || pinpoint_posting(u).is_some())
    {
        return Some(("pinpoint", host.into(), format!("https://{host}/")));
    }
    if let Some(id) = pay_board(u) {
        return Some((
            "paylocity",
            format!("paylocity-{id}"),
            format!("https://{host}/Recruiting/Jobs/All/{id}"),
        ));
    }
    if known_host(u, ".applicantpro.com") && (u.path() == "/iframe/" || applicant_id(u).is_some()) {
        return Some((
            "applicantpro-iframe",
            host.into(),
            format!("https://{host}/iframe/"),
        ));
    }
    None
}
fn same_origin(base: &Url, href: &str) -> Result<Url> {
    let u = base.join(href)?;
    validate_public_url(&u)?;
    ensure!(u.origin() == base.origin(), "posting changed origin");
    Ok(u)
}
async fn get(http: &HttpFetcher, u: &Url, json: bool) -> Result<String> {
    let mut opts = if json {
        FetchOptions::api()
    } else {
        FetchOptions::html()
    };
    opts.robots = true;
    let r = http.get_text(u.as_str(), opts).await?;
    ensure!(
        r.status == 200 && Url::parse(&r.final_url)? == *u,
        "unexpected listing/detail response: {u}"
    );
    Ok(r.body)
}
// The exact advertised frontend feed is accepted only when the page says
// pagination is disabled and pageSize is null; no guessing unadvertised APIs.
fn pinpoint_feed(board: &Url, html: &str) -> Result<Url> {
    let doc = Html::parse_document(html);
    let nodes = doc
        .select(&sel(
            "script[type='application/json'][data-component-name='External::Jobs']",
        ))
        .collect::<Vec<_>>();
    ensure!(
        nodes.len() == 1,
        "missing or ambiguous Pinpoint job component"
    );
    let data: Value = serde_json::from_str(&nodes[0].text().collect::<String>())?;
    ensure!(
        data.get("showPagination").and_then(Value::as_bool) == Some(false)
            && data.get("pageSize").is_some_and(Value::is_null),
        "Pinpoint listing has unverified pagination"
    );
    let href = value(&data, "url").context("missing advertised posting feed")?;
    let u = same_origin(board, &href)?;
    ensure!(
        u.path() == "/postings.json" && u.query().is_none() && u.fragment().is_none(),
        "unexpected Pinpoint feed path"
    );
    Ok(u)
}
fn pinpoint_jobs(board: &Url, body: &str, company: &str, limit: usize) -> Result<Vec<JobDraft>> {
    let json: Value = serde_json::from_str(body)?;
    let rows = json
        .get("data")
        .and_then(Value::as_array)
        .context("missing Pinpoint data array")?;
    // Only the unpaginated data envelope observed in the actual public feed.
    ensure!(
        json.as_object().is_some_and(|o| o.len() == 1),
        "unexpected Pinpoint pagination/envelope"
    );
    ensure!(
        !rows.is_empty() && rows.len() <= limit.min(100),
        "empty or oversized Pinpoint snapshot"
    );
    let mut ids = BTreeSet::new();
    let mut urls = BTreeSet::new();
    let mut jobs = Vec::new();
    for r in rows {
        let id = value(r, "id").context("missing Pinpoint record id")?;
        let url = same_origin(board, &value(r, "url").context("missing posting URL")?)?;
        let pid = pinpoint_posting(&url).context("invalid Pinpoint posting URL")?;
        ensure!(
            url.query().is_none()
                && url.fragment().is_none()
                && value(r, "path").as_deref() == Some(url.path()),
            "posting path disagreement"
        );
        ensure!(
            ids.insert(id.clone()) && urls.insert(pid.clone()),
            "duplicate Pinpoint posting identity"
        );
        let title = value(r, "title").context("missing posting title")?;
        let desc = [
            "description",
            "key_responsibilities",
            "skills_knowledge_expertise",
            "benefits",
        ]
        .into_iter()
        .filter_map(|k| {
            value(r, k).map(|s| {
                let heading = match k {
                    "key_responsibilities" => "Responsibilities",
                    "skills_knowledge_expertise" => "Qualifications",
                    "benefits" => "Benefits",
                    _ => "",
                };
                format!("{heading}\n{}", strip_html(&s))
            })
        })
        .collect::<Vec<_>>()
        .join("\n");
        ensure!(
            desc.split_whitespace().count() >= 40,
            "incomplete Pinpoint job description"
        );
        let location = r.get("location").and_then(|v| value(v, "name"));
        let workplace = value(r, "workplace_type_text");
        let remote = workplace
            .as_deref()
            .and_then(|s| match s.to_ascii_lowercase().as_str() {
                "fully remote" => Some(true),
                "onsite" | "on-site" | "hybrid" => Some(false),
                _ => None,
            });
        let compensation = (r.get("compensation_visible").and_then(Value::as_bool) == Some(true))
            .then(|| value(r, "compensation"))
            .flatten();
        let department = r.pointer("/job/department").and_then(|v| value(v, "name"));
        jobs.push(JobDraft{external_id:pid,canonical_url:url.to_string(),apply_url:url.to_string(),company:company.into(),title,description:desc,
            location,remote,department,employment_type:value(r,"employment_type_text"),compensation,published_at:None,
            raw:serde_json::json!({"extractor":"pinpoint_public_feed","feed_record_id":id,"workplace_type":workplace})});
    }
    Ok(jobs)
}
#[derive(Clone, Debug)]
struct PayRow {
    id: String,
    title: String,
    department: Option<String>,
    published_at: Option<String>,
    remote: Option<bool>,
}
fn pay_rows(html: &str, limit: usize) -> Result<Vec<PayRow>> {
    let doc = Html::parse_document(html);
    let mut payload = None;
    for sc in doc.select(&sel("script")) {
        let t = sc.text().collect::<String>();
        if let Some((_, tail)) = t.split_once("window.pageData =") {
            ensure!(payload.is_none(), "ambiguous Paylocity bootstrap");
            // Parse a JSON value prefix, not arbitrary JavaScript.
            payload = Some(
                serde_json::Deserializer::from_str(tail.trim_start())
                    .into_iter::<Value>()
                    .next()
                    .context("missing bootstrap JSON")??,
            );
        }
    }
    let data = payload.context("missing public Paylocity bootstrap")?;
    ensure!(
        data.get("ShowInternal").and_then(Value::as_bool) == Some(false),
        "Paylocity board is not explicitly public"
    );
    let rows = data
        .get("Jobs")
        .and_then(Value::as_array)
        .context("missing public jobs array")?;
    ensure!(
        !rows.is_empty() && rows.len() <= limit.min(100),
        "empty or oversized Paylocity snapshot"
    );
    let mut ids = BTreeSet::new();
    let mut result = Vec::new();
    for r in rows {
        ensure!(
            r.get("IsInternal").and_then(Value::as_bool) == Some(false),
            "internal or unlabelled Paylocity posting"
        );
        let id = value(r, "JobId").context("missing Paylocity job id")?;
        ensure!(
            id.bytes().all(|b| b.is_ascii_digit()) && ids.insert(id.clone()),
            "duplicate or invalid job id"
        );
        let title = value(r, "JobTitle").context("missing Paylocity title")?;
        result.push(PayRow {
            id,
            title,
            department: value(r, "HiringDepartment"),
            published_at: value(r, "PublishedDate"),
            remote: r.get("IsRemote").and_then(Value::as_bool),
        });
    }
    Ok(result)
}
fn pay_detail(board: &Url, scope: &str, row: &PayRow, url: &Url, html: &str) -> Result<JobDraft> {
    let doc = Html::parse_document(html);
    // Details may belong to a subsidiary. The explicit parent-board link
    // must still match the requested parent tenant.
    let linked = doc
        .select(&sel("a[href]"))
        .filter_map(|a| a.value().attr("href"))
        .filter_map(|h| board.join(h).ok())
        .any(|u| pay_board(&u).as_deref() == Some(scope));
    ensure!(linked, "Paylocity detail has no matching source-board link");
    let title = field(&doc, ".job-preview-title").context("missing visible job title")?;
    ensure!(
        title == row.title,
        "Paylocity listing/detail title mismatch"
    );
    let mut jobs = extract_page(url.as_str(), html).jobs;
    ensure!(jobs.len() == 1, "expected one structured Paylocity posting");
    let mut j = jobs.remove(0);
    ensure!(
        j.title == title && j.description.split_whitespace().count() >= 40,
        "incomplete or mismatched Paylocity detail"
    );
    let company = field(&doc, "#LayoutLogoName").context("missing actual posting employer")?;
    let actual = field(&doc, ".preview-location")
        .map(|s| s.split('•').next().unwrap_or("").trim().to_owned())
        .filter(|s| !s.is_empty());
    let apply = doc
        .select(&sel("a[href]"))
        .filter_map(|a| a.value().attr("href"))
        .filter_map(|h| same_origin(url, h).ok())
        .filter(|u| {
            u.path()
                .eq_ignore_ascii_case(&format!("/Recruiting/Jobs/Apply/{}", row.id))
                && u.query().is_none()
                && u.fragment().is_none()
        })
        .collect::<BTreeSet<_>>();
    ensure!(
        apply.len() == 1,
        "missing or ambiguous paylocity apply link"
    );
    let structured_location = j.location.take();
    j.external_id = row.id.clone();
    j.canonical_url = url.to_string();
    j.apply_url = apply.into_iter().next().unwrap().to_string();
    j.company = company;
    j.location = actual;
    j.remote = row.remote;
    j.department = row.department.clone();
    j.published_at = row.published_at.clone().or(j.published_at);
    j.raw = serde_json::json!({"extractor":"paylocity_public_bootstrap","source_board":board.as_str(),"structured_address":structured_location});
    Ok(j)
}
#[derive(Clone, Debug)]
struct ApplicantRow {
    title: String,
    url: Url,
}
fn applicant_rows(board: &Url, html: &str, limit: usize) -> Result<Vec<ApplicantRow>> {
    let doc = Html::parse_document(html);
    ensure!(
        doc.select(&sel("a[rel=next],.pagination,.load-more"))
            .next()
            .is_none(),
        "unexpected ApplicantPro pagination"
    );
    let mut rows = BTreeMap::new();
    for a in doc.select(&sel(".job-listings a.list-group-item")) {
        let url = same_origin(
            board,
            a.value().attr("href").context("missing posting URL")?,
        )?;
        let id = applicant_id(&url)
            .context("invalid ApplicantPro identity")?
            .to_owned();
        let title = a
            .select(&sel("h4"))
            .next()
            .map(compact_text)
            .filter(|x| !x.is_empty())
            .context("missing ApplicantPro heading")?;
        ensure!(
            rows.insert(id, ApplicantRow { title, url }).is_none(),
            "duplicate ApplicantPro posting"
        );
    }
    ensure!(
        !rows.is_empty() && rows.len() <= limit.min(100),
        "empty or oversized ApplicantPro snapshot"
    );
    // General resume pool is not an advertised vacancy.
    Ok(rows
        .into_values()
        .filter(|r| !r.title.eq_ignore_ascii_case("General Applicant Submission"))
        .collect())
}
fn applicant_detail(row: &ApplicantRow, html: &str) -> Result<JobDraft> {
    let doc = Html::parse_document(html);
    let title = field(&doc, "title").context("missing ApplicantPro title")?;
    ensure!(
        title.starts_with(&format!("{} - ", row.title)),
        "ApplicantPro detail title mismatch"
    );
    let scope=doc.select(&sel("[itemscope][itemtype='http://schema.org/JobPosting'],[itemscope][itemtype='https://schema.org/JobPosting']")).next().context("missing JobPosting scope")?;
    let description = scope
        .select(&sel("[itemprop='description']"))
        .next()
        .map(compact_text)
        .context("missing public posting description")?;
    ensure!(
        description.split_whitespace().count() >= 40,
        "incomplete ApplicantPro job description"
    );
    let company=scope.select(&sel("[itemtype='http://schema.org/Organization'] [itemprop='name'],[itemtype='https://schema.org/Organization'] [itemprop='name']")).next().map(compact_text).filter(|s|!s.is_empty()).context("missing employer")?;
    let mut fields = BTreeMap::new();
    for tr in scope.select(&sel("table.present-data tr")) {
        let cells = tr.select(&sel("td")).map(compact_text).collect::<Vec<_>>();
        ensure!(cells.len() % 2 == 0, "invalid posting metadata table");
        for pair in cells.chunks_exact(2) {
            fields.insert(pair[0].clone(), pair[1].clone());
        }
    }
    let location = fields.remove("Location:").filter(|s| !s.is_empty());
    ensure!(location.is_some(), "missing ApplicantPro posting location");
    // Application is an inline POST form; the detail page is the manual
    // destination. Never access or submit the form endpoint.
    ensure!(
        doc.select(&sel("#apply_now")).next().is_some(),
        "missing visible application section"
    );
    Ok(JobDraft {
        external_id: applicant_id(&row.url).context("missing id")?.into(),
        canonical_url: row.url.to_string(),
        apply_url: row.url.to_string(),
        company,
        title: row.title.clone(),
        description,
        location,
        remote: None,
        department: fields.remove("Department:"),
        employment_type: fields.remove("Employment Type:"),
        compensation: fields.remove("Pay Rate:"),
        published_at: None,
        raw: serde_json::json!({"extractor":"applicantpro_public_iframe"}),
    })
}

#[derive(Debug, Clone)]
struct BambooRow {
    id: String,
    title: String,
    location_type: Option<String>,
    remote: Option<bool>,
}
fn bamboo_rows(json: &str, limit: usize) -> Result<Vec<BambooRow>> {
    let body: Value = serde_json::from_str(json)?;
    let rows = body
        .get("result")
        .and_then(Value::as_array)
        .context("missing BambooHR public result array")?;
    let count = body
        .pointer("/meta/totalCount")
        .and_then(Value::as_u64)
        .context("missing BambooHR totalCount")?;
    ensure!(
        count as usize == rows.len() && !rows.is_empty() && rows.len() <= limit.min(100),
        "incomplete, empty or oversized BambooHR snapshot"
    );
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for r in rows {
        let id = value(r, "id").context("missing BambooHR posting ID")?;
        ensure!(
            id.bytes().all(|b| b.is_ascii_digit()) && seen.insert(id.clone()),
            "invalid or duplicate BambooHR ID"
        );
        out.push(BambooRow {
            id,
            title: value(r, "jobOpeningName").context("missing job title")?,
            location_type: value(r, "locationType"),
            remote: r.get("isRemote").and_then(Value::as_bool),
        });
    }
    Ok(out)
}
fn bamboo_location(v: &Value) -> Option<String> {
    let parts = ["city", "state", "province", "addressCountry", "country"]
        .into_iter()
        .filter_map(|k| value(v, k))
        .filter(|s| s != "--")
        .collect::<Vec<_>>();
    let mut unique = Vec::new();
    for p in parts {
        if !unique.contains(&p) {
            unique.push(p)
        }
    }
    (!unique.is_empty()).then(|| unique.join(", "))
}
fn bamboo_detail(board: &Url, row: &BambooRow, body: &str, company: &str) -> Result<JobDraft> {
    let data: Value = serde_json::from_str(body)?;
    // The same public response also carries application field definitions.
    // Read only the advertised jobOpening object; never retain formFields.
    let posting = data
        .pointer("/result/jobOpening")
        .context("missing BambooHR jobOpening")?;
    let status = value(posting, "jobOpeningStatus").context("missing posting status")?;
    ensure!(
        status.eq_ignore_ascii_case("open"),
        "posting is not explicitly open"
    );
    let share = same_origin(
        board,
        &value(posting, "jobOpeningShareUrl").context("missing public posting URL")?,
    )?;
    ensure!(
        bamboo_id(&share) == Some(row.id.as_str())
            && share.query().is_none()
            && share.fragment().is_none(),
        "BambooHR detail/share identity mismatch"
    );
    let title = value(posting, "jobOpeningName").context("missing detail title")?;
    ensure!(title == row.title, "BambooHR listing/detail title mismatch");
    let description =
        strip_html(&value(posting, "description").context("missing job description")?);
    ensure!(
        description.split_whitespace().count() >= 40,
        "incomplete BambooHR description"
    );
    let location_type = value(posting, "locationType").or_else(|| row.location_type.clone());
    let loc = posting.get("location").and_then(bamboo_location);
    let remote_loc = posting.get("atsLocation").and_then(bamboo_location);
    // Do not turn unknown/hybrid into onsite. Type 1 is the public-board
    // remote location shape; prefer its stated geographic eligibility area.
    let remote = row
        .remote
        .or_else(|| (location_type.as_deref() == Some("1")).then_some(true));
    let location = if remote == Some(true) {
        remote_loc.or(loc)
    } else {
        loc.or(remote_loc)
    };
    Ok(JobDraft {
        external_id: row.id.clone(),
        canonical_url: share.to_string(),
        apply_url: share.to_string(),
        company: company.into(),
        title,
        description,
        location,
        remote,
        department: value(posting, "departmentLabel"),
        employment_type: value(posting, "employmentStatusLabel"),
        compensation: value(posting, "compensation"),
        published_at: value(posting, "datePosted"),
        raw: serde_json::json!({"extractor":"bamboohr_public_board","location_type":location_type}),
    })
}

pub async fn scan(
    tenant: &Tenant,
    http: &HttpFetcher,
    limit: usize,
) -> Result<Option<Vec<JobDraft>>> {
    let requested = Url::parse(&tenant.careers_url)?;
    let Some((surface, _, canonical)) = detect(&requested) else {
        return Ok(None);
    };
    // Never expand a registered individual posting into a full employer crawl.
    if pinpoint_posting(&requested).is_some()
        || applicant_id(&requested).is_some()
        || bamboo_id(&requested).is_some()
        || jobvite_parts(&requested).is_some_and(|(_, id)| id.is_some())
    {
        return Ok(None);
    }
    ensure!(
        requested.query().is_none() && requested.fragment().is_none(),
        "unexpected board query/fragment"
    );
    let board = Url::parse(&canonical)?;
    let html = get(http, &board, false).await?;
    match surface {
        "jobvite" => {
            let (board, html) = if let Some(view) = jobvite_view_all(&board, &html)? {
                let body = get(http, &view, false).await?;
                (view, body)
            } else {
                (board, html)
            };
            let rows = jobvite_rows(&board, &html, limit)?;
            let company = tenant.company_name.as_deref().unwrap_or(&tenant.tenant_key);
            let mut jobs = Vec::new();
            for row in rows {
                jobs.push(
                    jobvite_detail(&board, &row, &get(http, &row.url, false).await?, company)
                        .with_context(|| format!("detail {}", row.url))?,
                );
            }
            Ok(Some(jobs))
        }
        "bamboohr" => {
            let list = board.join("/careers/list")?;
            let rows = bamboo_rows(&get(http, &list, true).await?, limit)?;
            let company = tenant.company_name.as_deref().unwrap_or(&tenant.tenant_key);
            let mut jobs = Vec::new();
            for row in rows {
                let detail = board.join(&format!("/careers/{}/detail", row.id))?;
                jobs.push(
                    bamboo_detail(&board, &row, &get(http, &detail, true).await?, company)
                        .with_context(|| format!("detail {detail}"))?,
                );
            }
            Ok(Some(jobs))
        }
        "pinpoint" => {
            let feed = pinpoint_feed(&board, &html)?;
            let company = tenant.company_name.as_deref().unwrap_or(&tenant.tenant_key);
            Ok(Some(pinpoint_jobs(
                &board,
                &get(http, &feed, true).await?,
                company,
                limit,
            )?))
        }
        "paylocity" => {
            let scope = pay_board(&board).context("missing board UUID")?;
            let rows = pay_rows(&html, limit)?;
            let mut jobs = Vec::new();
            for row in rows {
                let url = board.join(&format!("/Recruiting/Jobs/Details/{}", row.id))?;
                jobs.push(
                    pay_detail(&board, &scope, &row, &url, &get(http, &url, false).await?)
                        .with_context(|| format!("detail {url}"))?,
                );
            }
            Ok(Some(jobs))
        }
        "applicantpro-iframe" => {
            let rows = applicant_rows(&board, &html, limit)?;
            ensure!(!rows.is_empty(), "no actual vacancies in ApplicantPro list");
            let mut jobs = Vec::new();
            for row in rows {
                jobs.push(
                    applicant_detail(&row, &get(http, &row.url, false).await?)
                        .with_context(|| format!("detail {}", row.url))?,
                );
            }
            Ok(Some(jobs))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinpoint_feed_and_identity_fail_closed() {
        let board = Url::parse("https://acme.pinpointhq.com/").unwrap();
        let html = r#"<script type="application/json" data-component-name="External::Jobs">{"url":"/postings.json","showPagination":false,"pageSize":null}</script>"#;
        assert_eq!(
            pinpoint_feed(&board, html).unwrap().path(),
            "/postings.json"
        );
        assert!(pinpoint_feed(&board, &html.replace("false", "true")).is_err());
        assert!(pinpoint_feed(
            &board,
            &html.replace("/postings.json", "https://other.com/postings.json")
        )
        .is_err());
        let id = "50b8f7d7-891b-42dd-82a3-8879328d46dc";
        let item = serde_json::json!({"id":"42","title":"Engineer","url":format!("{board}en/postings/{id}"),"path":format!("/en/postings/{id}"),"description":"word ".repeat(45),"skills_knowledge_expertise":"The qualifications","compensation_visible":false,"compensation":"$1000","workplace_type_text":"Hybrid","location":{"name":"Pasadena, CA"}});
        let data = serde_json::json!({"data":[item.clone()]});
        let j = pinpoint_jobs(&board, &data.to_string(), "Acme", 10)
            .unwrap()
            .remove(0);
        assert_eq!(j.external_id, id);
        assert_eq!(j.compensation, None);
        assert!(j.description.contains("The qualifications"));
        assert!(pinpoint_jobs(
            &board,
            &serde_json::json!({"data":[item.clone(),item]}).to_string(),
            "Acme",
            10
        )
        .is_err());
    }
    #[test]
    fn paylocity_public_scope_identity_and_visible_metadata() {
        let board=Url::parse("https://recruiting.paylocity.com/Recruiting/Jobs/All/97018aeb-2740-4480-b511-306af87c33c1").unwrap();
        let scope = pay_board(&board).unwrap();
        let bootstrap = r#"<script>window.pageData = {"ShowInternal":false,"Jobs":[{"JobId":123,"JobTitle":"Engineer","IsInternal":false,"HiringDepartment":"Engineering","IsRemote":false}]}; window.someOtherCode();</script>"#;
        let rows = pay_rows(bootstrap, 10).unwrap();
        assert!(pay_rows(
            &bootstrap.replace("\"ShowInternal\":false", "\"ShowInternal\":true"),
            10
        )
        .is_err());
        assert!(pay_rows(
            &bootstrap.replace("\"IsInternal\":false", "\"IsInternal\":true"),
            10
        )
        .is_err());
        let url = board.join("/Recruiting/Jobs/Details/123").unwrap();
        let html = format!(
            r#"<script type="application/ld+json">{{"@type":"JobPosting","title":"Engineer","description":"{}","hiringOrganization":{{"name":"Parent"}},"jobLocation":{{"address":{{"addressLocality":"Wrong city"}}}}}}</script><span class="job-preview-title">Engineer</span><h2 id="LayoutLogoName">Subsidiary</h2><div class="preview-location">Pasadena, CA • Engineering</div><a href="{board}">All Jobs</a><a href="/Recruiting/Jobs/Apply/123">Apply</a>"#,
            "word ".repeat(45)
        );
        let j = pay_detail(&board, &scope, &rows[0], &url, &html).unwrap();
        assert_eq!(j.company, "Subsidiary");
        assert_eq!(j.location.as_deref(), Some("Pasadena, CA"));
        assert_eq!(j.external_id, "123");
        assert!(pay_detail(
            &board,
            &scope,
            &rows[0],
            &url,
            &html.replace(&scope, "00000000-0000-0000-0000-000000000000")
        )
        .is_err());
    }
    #[test]
    fn applicantpro_iframe_is_not_a_form_crawler() {
        let board = Url::parse("https://acme.applicantpro.com/iframe/").unwrap();
        let row=applicant_rows(&board,"<div class='job-listings'><a class='list-group-item' href='/iframe/123.html'><h4>Engineer</h4></a></div>",10).unwrap().remove(0);
        let html=format!("<title>Engineer - Pasadena, CA - Acme Jobs</title><div itemscope itemtype='http://schema.org/JobPosting'><table class='present-data'><tr><td>Location:</td><td>Pasadena, CA</td></tr></table><div itemprop='description'>{}</div><div itemtype='http://schema.org/Organization'><span itemprop='name'>Acme</span></div><h2 id='apply_now'>Apply Now</h2><form action='/account/' method='post'>private form</form></div>","word ".repeat(45));
        let job = applicant_detail(&row, &html).unwrap();
        assert_eq!(job.apply_url, row.url.as_str());
        assert!(!job.description.contains("private form"));
        assert!(applicant_detail(
            &row,
            &html.replace("Engineer - Pasadena", "Manager - Pasadena")
        )
        .is_err());
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "live public boards; run explicitly with network access"]
async fn live_platform_boards() {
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
    for (key,url,company) in [
        ("pinpoint-test","https://astrolab.pinpointhq.com/","Astrolab"),
        ("paylocity-test","https://recruiting.paylocity.com/Recruiting/Jobs/All/97018aeb-2740-4480-b511-306af87c33c1","Votaw Precision Technologies"),
        ("applicantpro-test","https://bastiontechnologies.applicantpro.com/iframe/","Bastion Technologies"),
    ]{
        let tenant=db.upsert_tenant(&TenantDraft{ats:AtsKind::Generic,tenant_key:key.into(),careers_url:url.into(),company_name:Some(company.into()),company_domain:None,
            discovered_from:"live-platform-test".into(),fetch_mode:FetchMode::Http,metadata:Value::Null}).unwrap();
        let scanner=scanner.clone();tasks.push(tokio::spawn(async move{scanner.scan_tenant(tenant).await}));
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
    assert_eq!(failures, 0, "live platform scan failed");
}

#[cfg(test)]
#[test]
fn bamboo_count_and_share_identity() {
    let board = Url::parse("https://acme.bamboohr.com/careers").unwrap();
    let list = r#"{"meta":{"totalCount":1},"result":[{"id":"42","jobOpeningName":"Engineer","locationType":"1"}]}"#;
    let rows = bamboo_rows(list, 10).unwrap();
    assert!(bamboo_rows(&list.replace("\"totalCount\":1", "\"totalCount\":2"), 10).is_err());
    let detail = serde_json::json!({"result":{"jobOpening":{"jobOpeningShareUrl":"https://acme.bamboohr.com/careers/42","jobOpeningName":"Engineer","jobOpeningStatus":"Open","description":"word ".repeat(45),"location":{"city":null},"atsLocation":{"country":"United States","state":"California"}},"formFields":{"sensitive":"do not retain"}}});
    let j = bamboo_detail(&board, &rows[0], &detail.to_string(), "Acme").unwrap();
    assert_eq!(j.external_id, "42");
    assert_eq!(j.location.as_deref(), Some("California, United States"));
    assert_eq!(j.remote, Some(true));
    assert!(!j.raw.to_string().contains("formFields"));
    assert!(bamboo_detail(
        &board,
        &rows[0],
        &detail.to_string().replace("/42", "/43"),
        "Acme"
    )
    .is_err());
    assert!(bamboo_detail(
        &board,
        &rows[0],
        &detail.to_string().replace("\"Open\"", "\"Closed\""),
        "Acme"
    )
    .is_err());
}

#[cfg(test)]
#[tokio::test]
#[ignore = "live public BambooHR boards"]
async fn live_bamboohr_boards() {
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
    cfg.global_concurrency = 2;
    cfg.per_host_concurrency = 1;
    cfg.min_host_delay = std::time::Duration::from_secs(1);
    cfg.max_generic_jobs = 100;
    let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
    let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
    let scanner = Scanner::new(db.clone(), http, browser, cfg);
    let mut tasks = Vec::new();
    for (key, url, company) in [
        (
            "zenlayer-test",
            "https://zenlayer.bamboohr.com/careers",
            "Zenlayer",
        ),
        (
            "u10-test",
            "https://u10.bamboohr.com/careers",
            "Mathnasium U10",
        ),
    ] {
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: key.into(),
                careers_url: url.into(),
                company_name: Some(company.into()),
                company_domain: None,
                discovered_from: "live-bamboo-test".into(),
                fetch_mode: FetchMode::Http,
                metadata: Value::Null,
            })
            .unwrap();
        let scanner = scanner.clone();
        tasks.push(tokio::spawn(
            async move { scanner.scan_tenant(tenant).await },
        ));
    }
    let mut failures = 0;
    for t in tasks {
        let r = t.await.unwrap();
        eprintln!(
            "{}: {} jobs, {} changed, {:?}; {:?}",
            r.tenant_key, r.jobs_seen, r.jobs_changed, r.transport, r.error
        );
        if r.error.is_some() || r.jobs_seen == 0 {
            failures += 1;
        }
    }
    assert_eq!(failures, 0, "live BambooHR scan failed");
}

#[cfg(test)]
#[test]
fn jobvite_board_and_detail_identity() {
    let board = Url::parse("https://jobs.jobvite.com/acme/jobs").unwrap();
    assert_eq!(detect(&board).unwrap().1, "jobvite-acme");
    assert!(detect(&Url::parse("https://jobs.jobvite.com/acme/job/ABC/apply").unwrap()).is_none());
    let list = r#"<table class="jv-job-list"><tr><td class="jv-job-list-name"><a href="/acme/job/ABC">Engineer</a></td><td class="jv-job-list-location">Pasadena, CA</td></tr></table>"#;
    let rows = jobvite_rows(&board, list, 1).unwrap();
    assert_eq!(rows.len(), 1);
    let card = r#"<div class="jv-job-list"><ul><li class="row"><a href="/acme/job/ABC"><div class="jv-job-list-name">Engineer</div><div class="jv-job-list-location">Pasadena, CA</div></a></li></ul></div>"#;
    let cards = jobvite_rows(&board, card, 1).unwrap();
    assert_eq!(cards[0].title, "Engineer");
    let view = jobvite_view_all(
        &board,
        r#"<a href="/acme/jobs/viewall">View opportunities</a>"#,
    )
    .unwrap()
    .unwrap();
    assert_eq!(view.path(), "/acme/jobs/viewall");
    assert!(jobvite_view_all(
        &board,
        r#"<a href="/other/jobs/viewall">View opportunities</a>"#
    )
    .unwrap()
    .is_none());
    assert!(jobvite_rows(&board, list, 0).is_err());
    assert!(jobvite_rows(&board, &list.replace("/acme/job/", "/other/job/"), 2).is_err());
    assert!(jobvite_rows(
        &board,
        &format!("{list}<a rel='next' href='?page=2'>Next</a>"),
        2
    )
    .is_err());
    assert!(jobvite_rows(
        &board,
        &format!("{list}<a href='/acme/job/DEF'>Hidden</a>"),
        2
    )
    .is_err());
    let detail = format!(
        r#"<h2 class="jv-header">Engineer</h2><script type="application/ld+json">{{"@type":"JobPosting","identifier":"ABC","title":"Engineer","hiringOrganization":"Acme"}}</script><div class="jv-job-detail-description"><p>{}</p></div><div class="jv-job-detail-top-actions"><a href="/acme/job/ABC/apply">Apply</a></div>"#,
        "qualified engineer ".repeat(20)
    );
    let job = jobvite_detail(&board, &rows[0], &detail, "Acme").unwrap();
    assert_eq!(job.external_id, "ABC");
    assert_eq!(job.apply_url, "https://jobs.jobvite.com/acme/job/ABC/apply");
    assert!(!job.description.contains("<p>"));
    assert!(jobvite_detail(
        &board,
        &rows[0],
        &detail.replace("/apply", "/not-apply"),
        "Acme"
    )
    .is_err());
    assert!(jobvite_detail(
        &board,
        &rows[0],
        &detail.replace("\"ABC\"", "\"DEF\""),
        "Acme"
    )
    .is_err());
}

#[cfg(test)]
#[tokio::test]
#[ignore = "live public BambooHR boards"]
async fn live_jobvite_boards() {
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
    cfg.global_concurrency = 2;
    cfg.per_host_concurrency = 1;
    cfg.min_host_delay = std::time::Duration::from_secs(1);
    cfg.max_generic_jobs = 100;
    let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
    let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
    let scanner = Scanner::new(db.clone(), http, browser, cfg);
    let mut tasks = Vec::new();
    for (key, url, company) in [
        (
            "fashionphile-test",
            "https://jobs.jobvite.com/fashionphilecareers/jobs",
            "FASHIONPHILE",
        ),
        (
            "internetbrands-test",
            "https://jobs.jobvite.com/internetbrands/jobs",
            "Internet Brands",
        ),
        (
            "laserfiche-test",
            "https://jobs.jobvite.com/laserfiche/jobs",
            "Laserfiche",
        ),
        ("funko-test", "https://jobs.jobvite.com/funko/jobs", "Funko"),
    ] {
        let tenant = db
            .upsert_tenant(&TenantDraft {
                ats: AtsKind::Generic,
                tenant_key: key.into(),
                careers_url: url.into(),
                company_name: Some(company.into()),
                company_domain: None,
                discovered_from: "live-jobvite-test".into(),
                fetch_mode: FetchMode::Http,
                metadata: Value::Null,
            })
            .unwrap();
        let scanner = scanner.clone();
        tasks.push(tokio::spawn(
            async move { scanner.scan_tenant(tenant).await },
        ));
    }
    let mut failures = 0;
    for t in tasks {
        let r = t.await.unwrap();
        eprintln!(
            "{}: {} jobs, {} changed, {:?}; {:?}",
            r.tenant_key, r.jobs_seen, r.jobs_changed, r.transport, r.error
        );
        if r.error.is_some() || r.jobs_seen == 0 {
            failures += 1;
        }
    }
    assert_eq!(failures, 0, "live BambooHR scan failed");
}
