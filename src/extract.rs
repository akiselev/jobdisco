use crate::model::JobDraft;
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use url::Url;

#[derive(Debug, Clone, Default)]
pub struct PageExtraction {
    pub jobs: Vec<JobDraft>,
    pub job_links: Vec<String>,
    pub next_links: Vec<String>,
    pub candidate_links: Vec<String>,
    pub needs_browser: bool,
    pub explicitly_closed: bool,
}

pub fn extract_page(base_url: &str, html: &str) -> PageExtraction {
    let document = Html::parse_document(html);
    let mut out = PageExtraction::default();
    let base = Url::parse(base_url).ok();
    if crate::paycom::is_paycom_surface(base_url) {
        if crate::paycom::is_paycom_detail(base_url) {
            out.explicitly_closed = crate::paycom::inspect_paycom_detail(base_url,&document,chrono::Utc::now()).is_some_and(|e|e.explicitly_expired);
        }
        // Public JSON-LD does not establish that the posting accepts applications.
        return out;
    }
    if let Some(detail) = crate::dayforce_details::detail(base_url, &document) {
        match detail {
            crate::dayforce_details::Detail::Open(job) => out.jobs.push(job),
            crate::dayforce_details::Detail::Closed => out.explicitly_closed = true,
            crate::dayforce_details::Detail::Unverified => out.needs_browser = true,
        }
        return out;
    }
    if crate::dayforce_details::is_surface(base_url) { return out; }
    if trinet_explicitly_closed(base_url, &document) {
        out.explicitly_closed = true;
        return out;
    }


    if let Ok(selector) = Selector::parse("script[type='application/ld+json']") {
        for node in document.select(&selector) {
            let text = node.text().collect::<String>();
            if let Ok(value) = serde_json::from_str::<Value>(&text) { collect_job_jsonld(&value, base_url, &mut out.jobs); }
        }
    }

    if out.jobs.is_empty() {
        out.jobs = microdata_jobs(&document, base_url);
    }

    let mut job_links = BTreeSet::new();
    let mut next_links = BTreeSet::new();
    let mut candidate_links = BTreeSet::new();
    if let Ok(a) = Selector::parse("a[href]") {
        for node in document.select(&a) {
            let href = node.value().attr("href").unwrap_or("").trim();
            let Some(url) = absolute(base.as_ref(), href) else { continue; };
            let text = node.text().collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
            candidate_links.insert(url.clone());
            if is_job_link(&url, &text) { job_links.insert(url.clone()); }
            let rel_next = node.value().attr("rel").is_some_and(|v| v.split_whitespace().any(|x| x.eq_ignore_ascii_case("next")));
            if rel_next || text.trim().eq_ignore_ascii_case("next") || text.trim() == ">" || text.to_ascii_lowercase().contains("next page") { next_links.insert(url); }
        }
    }

    // Embedded public boards are discovery candidates, not crawl targets.
    if let Ok(frames) = Selector::parse("iframe[src]") {
        for frame in document.select(&frames) {
            if let Some(url) = frame.value().attr("src").and_then(|src| absolute(base.as_ref(), src)) {
                if crate::ats::detect_tenant(&url, "embedded").is_some() { candidate_links.insert(url); }
            }
        }
    }
    // ATS links can also live in script/config blobs rather than anchors.
    let ats_url = Regex::new(r#"https?://[^\s\"'<>\\]+(?:greenhouse\.io|lever\.co|ashbyhq\.com|recruitee\.com|personio\.de|teamtailor\.com|workable\.com|smartrecruiters\.com|myworkdayjobs\.com|breezy\.hr|applytojob\.com|pinpointhq\.com|paylocity\.com|applicantpro\.com|jobvite\.com|pageuppeople\.com|bamboohr\.com)[^\s\"'<>\\]*"#).unwrap();
    for m in ats_url.find_iter(html) { candidate_links.insert(html_unescape_url(m.as_str())); }

    out.job_links = job_links.into_iter().collect();
    out.next_links = next_links.into_iter().collect();
    out.candidate_links = candidate_links.into_iter().collect();

    let body_text = if let Ok(body) = Selector::parse("body") {
        document.select(&body).next().map(|n| n.text().collect::<Vec<_>>().join(" ")).unwrap_or_default()
    } else { String::new() };
    let script_count = Selector::parse("script").ok().map(|s| document.select(&s).count()).unwrap_or(0);
    let lower = html.to_ascii_lowercase();
    out.needs_browser = out.jobs.is_empty() && out.job_links.is_empty() && (
        body_text.split_whitespace().count() < 80 && script_count >= 4 ||
        lower.contains("enable javascript") || lower.contains("javascript is required") ||
        lower.contains("id=\"__next\"") || lower.contains("id=\"root\"") || lower.contains("data-reactroot")
    );
    dedup_jobs(&mut out.jobs);
    // Associate a CTA only with a single specific posting. A careers board may
    // list many jobs and a global "Apply" link; never assign it to every job.
    if out.jobs.len() == 1 && Url::parse(&out.jobs[0].canonical_url).ok().zip(base.clone())
        .is_some_and(|(a,b)|a.origin()==b.origin() && a.path()==b.path()) {
        if let Some(dest) = advertised_application(base_url, &document) {
            out.jobs[0].apply_url = dest;
        }
    }
    out
}

// A TriNet Hire detail may retain a full description long after the
// application closes. Match only the exact observed status rows on the
// vendor's actual numeric posting path; do not infer closure from an
// inaccessible page, absent apply link, or arbitrary description text.
fn trinet_explicitly_closed(page_url: &str, document: &Html) -> bool {
    let Ok(u)=Url::parse(page_url) else { return false };
    if u.scheme()!="https" || u.host_str()!=Some("app.trinethire.com") { return false }
    let parts=u.path().trim_matches('/').split('/').collect::<Vec<_>>();
    if parts.len()!=4 || parts[0]!="companies" || parts[2]!="jobs" ||
        !parts[3].split('-').next().is_some_and(|x|!x.is_empty()&&x.bytes().all(|b|b.is_ascii_digit())) { return false }
    let selector=Selector::parse("div.row").expect("static selector");
    document.select(&selector).any(|e|{
        let status=e.text().collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
        matches!(status.as_str(),"This job is currently not open for applications."|"This position has been filled.")
    })
}

/// Schema.org microdata is common in employer-authored pages that have
/// neither an ATS API nor JSON-LD. Only actual JobPosting scopes qualify.
fn microdata_jobs(doc: &Html, page: &str) -> Vec<JobDraft> {
    let Ok(scope) = Selector::parse("[itemscope][itemtype='https://schema.org/JobPosting'],[itemscope][itemtype='http://schema.org/JobPosting']") else { return Vec::new() };
    let entries = doc.select(&scope).collect::<Vec<_>>();
    let field = |node: scraper::ElementRef<'_>, prop: &str| -> Option<String> {
        let sel = Selector::parse(&format!("[itemprop='{prop}']")).ok()?;
        let el = node.select(&sel).next()?;
        el.value().attr("content").or_else(|| el.value().attr("datetime"))
            .or_else(|| el.value().attr("href")).map(str::to_owned)
            .or_else(|| Some(el.text().collect::<Vec<_>>().join(" ")))
            .map(|s|s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s|!s.is_empty())
    };
    let base = Url::parse(page).ok();
    entries.iter().map(|&node| {
        let canonical_url = field(node,"url").and_then(|v|absolute(base.as_ref(),&v))
            .unwrap_or_else(|| if entries.len()==1 { page.to_owned() } else { String::new() });
        let title = field(node,"title").unwrap_or_default();
        let description = field(node,"description").unwrap_or_default();
        let company = field(node,"hiringOrganization").unwrap_or_default();
        let location = ["addressLocality","addressRegion","addressCountry"].iter().filter_map(|prop|field(node,prop)).collect::<Vec<_>>().join(", ");
        let location = if location.is_empty(){field(node,"jobLocation")}else{Some(location)};
        let external_id = field(node,"identifier").unwrap_or_else(||url_id(&canonical_url));
        JobDraft{external_id,canonical_url:canonical_url.clone(),apply_url:canonical_url,company,title,description,
            location,remote:field(node,"jobLocationType").map(|x|x.eq_ignore_ascii_case("TELECOMMUTE")),
            department:None,employment_type:field(node,"employmentType"),compensation:None,published_at:field(node,"datePosted"),
            raw:serde_json::json!({"extractor":"schemaorg_microdata"})}
    }).collect()
}

/// A job detail can point to an external ATS or custom HTTPS application page.
/// Record only a unique visible, explicitly labelled link. Never request the
/// destination or interpret a form action as a navigation link.
fn advertised_application(page: &str, doc: &Html) -> Option<String> {
    let base = Url::parse(page).ok()?;
    let selector = Selector::parse("a[href]").ok()?;
    let mut links = BTreeSet::new();
    for a in doc.select(&selector) {
        let label = a.text().collect::<Vec<_>>().join(" ")
            .split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
        let label = label.trim_end_matches(['!', '.', '→', '›']).trim();
        if !matches!(label, "apply" | "apply now" | "apply here" | "apply for this job" |
            "apply for this position" | "apply to position" | "apply online") { continue; }
        let href = a.value().attr("href")?;
        if href.starts_with('#') || href.starts_with("?") { continue; }
        let Ok(mut url) = base.join(href) else { continue; };
        if crate::http::validate_public_url(&url).is_err() { continue; }
        if url.query_pairs().any(|(k,_)| {
            let k=k.to_ascii_lowercase();
            ["token","password","secret","credential","session","auth","api_key"].iter().any(|s|k.contains(s))
        }) { continue; }
        url.set_fragment(None);
        if url != base { links.insert(url.to_string()); }
    }
    if links.len() == 1 { links.pop_first() } else { None }
}

fn collect_job_jsonld(value: &Value, page_url: &str, jobs: &mut Vec<JobDraft>) {
    match value {
        Value::Array(items) => for item in items { collect_job_jsonld(item, page_url, jobs); },
        Value::Object(map) => {
            if map.get("@type").is_some_and(is_jobposting_type) {
                jobs.push(job_from_jsonld(value, page_url));
            }
            if let Some(graph) = map.get("@graph") { collect_job_jsonld(graph, page_url, jobs); }
        }
        _ => {}
    }
}

fn is_jobposting_type(v: &Value) -> bool {
    match v { Value::String(s) => s.eq_ignore_ascii_case("JobPosting"), Value::Array(a) => a.iter().any(is_jobposting_type), _ => false }
}

fn job_from_jsonld(v: &Value, page_url: &str) -> JobDraft {
    let title = decode_entities(&stringish(v.get("title")).unwrap_or_default());
    let description = decode_entities(&strip_html(&stringish(v.get("description")).unwrap_or_default()));
    let company = decode_entities(&v.get("hiringOrganization").and_then(|o| o.get("name")).and_then(|v| stringish(Some(v))).unwrap_or_default());
    let location = jsonld_location(v.get("jobLocation").or_else(|| v.get("applicantLocationRequirements"))).map(|s| decode_entities(&s));
    let employment_type = stringish(v.get("employmentType"));
    let compensation = v.get("baseSalary").map(|x| compact_json(x));
    let published_at = stringish(v.get("datePosted"));
    let canonical_url = stringish(v.get("url")).and_then(|u| absolute(Url::parse(page_url).ok().as_ref(), &u)).unwrap_or_else(|| page_url.to_string());
    let external_id = v.get("identifier").and_then(|id| id.get("value").or(Some(id))).and_then(|v| stringish(Some(v))).unwrap_or_else(|| url_id(&canonical_url));
    let remote = stringish(v.get("jobLocationType")).map(|s| s.to_ascii_uppercase().contains("TELECOMMUTE"))
        .or_else(|| location.as_deref().map(|s| s.to_ascii_lowercase().contains("remote")));
    JobDraft { external_id, canonical_url: canonical_url.clone(), apply_url: canonical_url, company, title, description, location, remote, department: None, employment_type, compensation, published_at, raw: v.clone() }
}

fn jsonld_location(v: Option<&Value>) -> Option<String> {
    let v = v?;
    match v {
        Value::Array(a) => {
            let parts = a.iter().filter_map(|x| jsonld_location(Some(x))).collect::<Vec<_>>();
            (!parts.is_empty()).then(|| parts.join(" / "))
        }
        Value::Object(m) => {
            if let Some(address) = m.get("address") { return jsonld_location(Some(address)); }
            let parts = ["streetAddress","addressLocality","addressRegion","postalCode","addressCountry"].iter()
                .filter_map(|k| m.get(*k).and_then(|v| stringish(Some(v)))).filter(|s| !s.is_empty()).collect::<Vec<_>>();
            if parts.is_empty() { stringish(Some(v)) } else { Some(parts.join(", ")) }
        }
        _ => stringish(Some(v)),
    }
}


/// Conservative fallback for a page already reached through a job-like detail link.
/// Unlike [`extract_page`], this never decides that a page is a job on its own;
/// the caller supplies that context from listing-page link discovery.
pub fn extract_detail_job(page_url: &str, html: &str) -> Option<JobDraft> {
    let document = Html::parse_document(html);
    if crate::paycom::is_paycom_surface(page_url) { return None; }
    if let Some(detail) = crate::dayforce_details::detail(page_url,&document) {
        return match detail {
            crate::dayforce_details::Detail::Open(job) => Some(job),
            _ => None,
        };
    }
    if crate::dayforce_details::is_surface(page_url) { return None; }
    if trinet_explicitly_closed(page_url,&document) { return None; }
    let title = first_text(&document, &["h1", "main h2", "article h1"])
        .or_else(|| meta_content(&document, "meta[property='og:title']"))?
        .trim()
        .to_string();
    if title.len() < 2 { return None; }

    let canonical_url = selector_attr(&document, "link[rel='canonical']", "href")
        .and_then(|href| absolute(Url::parse(page_url).ok().as_ref(), &href))
        .unwrap_or_else(|| page_url.to_string());
    let company = meta_content(&document, "meta[property='og:site_name']").unwrap_or_default();
    let location = first_text(&document, &[
        "[itemprop='jobLocation']", "[itemprop='address']", "[class*='location']", "[data-testid*='location']"
    ]).filter(|s| s.len() <= 240);
    let description = first_text(&document, &["main", "article", "[role='main']"])
        .or_else(|| first_text(&document, &["body"]))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    if description.split_whitespace().count() < 20 { return None; }
    let remote = location.as_deref().map(|s| s.to_ascii_lowercase().contains("remote"));
    Some(JobDraft {
        external_id: url_id(&canonical_url),
        canonical_url: canonical_url.clone(),
        apply_url: advertised_application(page_url, &document).unwrap_or(canonical_url),
        company: decode_entities(&company),
        title: decode_entities(&title),
        description: decode_entities(&description),
        location: location.map(|s| decode_entities(&s)),
        remote,
        department: None,
        employment_type: None,
        compensation: None,
        published_at: None,
        raw: serde_json::json!({"extractor":"html_detail_fallback"}),
    })
}

fn first_text(document: &Html, selectors: &[&str]) -> Option<String> {
    for selector in selectors {
        let Ok(selector) = Selector::parse(selector) else { continue; };
        if let Some(node) = document.select(&selector).next() {
            let text = node.text().collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() { return Some(text); }
        }
    }
    None
}

fn meta_content(document: &Html, selector: &str) -> Option<String> {
    selector_attr(document, selector, "content")
}

fn selector_attr(document: &Html, selector: &str, attr: &str) -> Option<String> {
    let selector = Selector::parse(selector).ok()?;
    document.select(&selector).next()?.value().attr(attr).map(str::trim).filter(|s| !s.is_empty()).map(ToOwned::to_owned)
}

pub fn strip_html(input: &str) -> String {
    let fragment = Html::parse_fragment(input);
    fragment.root_element().text().collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn url_id(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("url_{}", &hex[..24])
}

fn stringish(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Object(m) => m.get("name").and_then(|v| stringish(Some(v))).or_else(|| m.get("value").and_then(|v| stringish(Some(v)))),
        _ => None,
    }
}
fn compact_json(v: &Value) -> String { serde_json::to_string(v).unwrap_or_default() }
fn absolute(base: Option<&Url>, href: &str) -> Option<String> {
    if href.is_empty() || href.starts_with("javascript:") || href.starts_with("mailto:") { return None; }
    if let Ok(u) = Url::parse(href) { return matches!(u.scheme(), "http"|"https").then(|| u.to_string()); }
    base.and_then(|b| b.join(href).ok()).map(|u| u.to_string())
}
fn is_job_link(url: &str, text: &str) -> bool {
    let u = url.to_ascii_lowercase(); let t = text.to_ascii_lowercase();
    let positive = ["/jobs/", "/job/", "/positions/", "/position/", "/openings/", "/vacancies/", "gh_jid=", "jobid=", "job_id="];
    positive.iter().any(|p| u.contains(p)) || ((u.contains("career") || u.contains("job")) && ["engineer","developer","manager","designer","scientist","analyst","apply"].iter().any(|p| t.contains(p)))
}
fn dedup_jobs(jobs: &mut Vec<JobDraft>) {
    let mut seen = HashSet::new();
    jobs.retain(|j| seen.insert((j.external_id.clone(), j.canonical_url.clone())));
}
fn html_unescape_url(s: &str) -> String { s.replace("&amp;", "&").replace("\\u002F", "/").replace("\\/", "/") }

// Some boards (Workday) double-encode entities: the raw page carries
// `&amp;amp;`, which scraper decodes once, leaving a literal `&amp;` in the
// extracted text. Decode the common named entities a second time.
fn decode_entities(s: &str) -> String {
    const NAMES: &[(&str, &str)] = &[
        ("&nbsp;", " "), ("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""),
        ("&apos;", "'"), ("&#39;", "'"), ("&rsquo;", "\u{2019}"), ("&lsquo;", "\u{2018}"),
        ("&rdquo;", "\u{201D}"), ("&ldquo;", "\u{201C}"), ("&mdash;", "\u{2014}"),
        ("&ndash;", "\u{2013}"), ("&hellip;", "\u{2026}"), ("&copy;", "\u{A9}"),
        ("&reg;", "\u{AE}"), ("&trade;", "\u{2122}"), ("&eacute;", "\u{E9}"),
        ("&egrave;", "\u{E8}"), ("&aacute;", "\u{E1}"), ("&iacute;", "\u{ED}"),
        ("&oacute;", "\u{F3}"), ("&uacute;", "\u{FA}"), ("&ntilde;", "\u{F1}"),
        ("&middot;", "\u{B7}"), ("&bull;", "\u{2022}"), ("&deg;", "\u{B0}"),
    ];
    let mut out = s.to_string();
    for (from, to) in NAMES { if out.contains(from) { out = out.replace(from, to); } }
    out
}
