use crate::{extract::strip_html, http::{FetchOptions, HttpFetcher}, model::{AtsKind, FetchMode, JobDraft, Tenant, TenantDraft}};
use anyhow::{bail, Context, Result};
use roxmltree::Document;
use serde_json::Value;
use std::collections::HashSet;
use url::Url;

pub fn detect_tenant(value: &str, source: impl Into<String>) -> Option<TenantDraft> {
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() { return None; }
    let host = url.host_str()?.to_ascii_lowercase();
    let mut parts = url.path_segments()?.filter(|p| !p.is_empty()).collect::<Vec<_>>();
    // Common Crawl and page scans surface asset/crawler URLs (robots.txt,
    // favicon.ico, sitemaps, images). Those path segments are never tenant
    // keys, so drop file-like segments before detection.
    let is_asset = |p: &str| {
        let l = p.to_ascii_lowercase();
        ["robots.txt", "favicon.ico", "sitemap.xml", ".well-known"].contains(&l.as_str()) ||
        [".ico", ".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".css", ".js", ".txt", ".xml", ".json", ".html", ".pdf", ".woff", ".woff2", ".ttf", ".mp4", ".zip"].iter().any(|e| l.ends_with(e))
    };
    parts.retain(|p| !is_asset(p));
    let source = source.into();
    let make = |ats, key: String, careers_url: String, metadata: Value| TenantDraft {
        ats, tenant_key: key, careers_url, company_domain: None, company_name: None,
        discovered_from: source.clone(), fetch_mode: FetchMode::Auto, metadata,
    };

    if matches!(host.as_str(), "boards.greenhouse.io" | "job-boards.greenhouse.io") && !parts.is_empty() {
        let key = parts[0].to_string(); return Some(make(AtsKind::Greenhouse, key.clone(), format!("https://boards.greenhouse.io/{key}"), Value::Null));
    }
    if matches!(host.as_str(), "jobs.lever.co" | "jobs.eu.lever.co") && !parts.is_empty() {
        let key = parts[0].to_string(); return Some(make(AtsKind::Lever, key.clone(), format!("{}://{host}/{key}", url.scheme()), serde_json::json!({"region": if host.starts_with("jobs.eu") {"eu"} else {"us"}})));
    }
    if host == "jobs.ashbyhq.com" && !parts.is_empty() {
        let key = parts[0].to_string(); return Some(make(AtsKind::Ashby, key.clone(), format!("https://jobs.ashbyhq.com/{key}"), Value::Null));
    }
    if host.ends_with(".recruitee.com") {
        let key = host.trim_end_matches(".recruitee.com").to_string(); if !key.is_empty() { return Some(make(AtsKind::Recruitee, key.clone(), format!("https://{key}.recruitee.com"), Value::Null)); }
    }
    if host.ends_with(".jobs.personio.de") {
        let key = host.trim_end_matches(".jobs.personio.de").to_string(); if !key.is_empty() { return Some(make(AtsKind::Personio, key.clone(), format!("https://{key}.jobs.personio.de"), Value::Null)); }
    }
    if host.ends_with(".teamtailor.com") {
        return Some(make(AtsKind::Teamtailor, host.clone(), format!("{}://{host}", url.scheme()), Value::Null));
    }
    if host == "apply.workable.com" && !parts.is_empty() {
        let key = parts[0].to_string(); return Some(make(AtsKind::Workable, key.clone(), format!("https://apply.workable.com/{key}"), Value::Null));
    }
    if matches!(host.as_str(), "careers.smartrecruiters.com" | "jobs.smartrecruiters.com") && !parts.is_empty() {
        let key = parts[0].to_string(); return Some(make(AtsKind::Smartrecruiters, key.clone(), format!("https://careers.smartrecruiters.com/{key}"), Value::Null));
    }
    if let Some((surface, board)) = crate::board_recipes::hosted_board(&url) {
        return Some(make(AtsKind::Generic, host.clone(), board, serde_json::json!({"surface":surface})));
    }
    if let Some((key, board)) = crate::neogov::detect(&url) {
        return Some(make(AtsKind::Generic, key, board, serde_json::json!({"surface":"neogov"})));
    }
    if let Some((key, board)) = crate::jobaps::detect(&url) {
        return Some(make(AtsKind::Generic, key, board, serde_json::json!({"surface":"jobaps"})));
    }
    if let Some((key, board)) = crate::talentbrew::detect(&url) {
        return Some(make(AtsKind::Generic, key, board, serde_json::json!({"surface":"talentbrew"})));
    }
    if let Some((key, board)) = crate::pageup::detect(&url) {
        return Some(make(AtsKind::Generic, key, board, serde_json::json!({"surface":"pageup"})));
    }
    if let Some((surface, key, board)) = crate::platform_boards::detect(&url) {
        return Some(make(AtsKind::Generic, key, board, serde_json::json!({"surface":surface})));
    }
    if let Some((key, board)) = crate::edjoin::detect(&url) {
        return Some(make(AtsKind::Generic, key, board, serde_json::json!({"surface":"edjoin"})));
    }
    if host.ends_with(".myworkdayjobs.com") {
        // Workday boards live under a site path (e.g. /Lateral-US); the bare
        // host returns 406. URLs are <host>/<site> or <host>/<locale>/<site>,
        // so skip a leading locale segment (en-US, de, zh_CN, ...) and take
        // the site as part of the tenant key so multiple boards on one host
        // do not collide.
        let locale = |p: &str| {
            let b = p.as_bytes();
            b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1].is_ascii_alphabetic() &&
            (b.len() == 2 || (b.len() == 5 && matches!(b[2], b'-' | b'_') && b[3].is_ascii_alphabetic() && b[4].is_ascii_alphabetic()))
        };
        let site = parts.iter().find(|p| !locale(p)).map(|p| format!("/{p}"))?;
        let key = format!("{host}{site}");
        return Some(make(AtsKind::Workday, key, format!("{}://{host}{site}", url.scheme()), Value::Null));
    }
    None
}

pub async fn list_vendor_jobs(tenant: &Tenant, http: &HttpFetcher) -> Result<Option<Vec<JobDraft>>> {
    let jobs = match tenant.ats {
        AtsKind::Greenhouse => greenhouse(tenant, http).await?,
        AtsKind::Lever => lever(tenant, http).await?,
        AtsKind::Ashby => ashby(tenant, http).await?,
        AtsKind::Recruitee => recruitee(tenant, http).await?,
        AtsKind::Teamtailor => {
            let jobs = teamtailor(tenant, http).await?;
            if jobs.len() >= 500 { return Ok(None); }
            jobs
        }
        AtsKind::Personio => personio(tenant, http).await?,
        AtsKind::Workable => workable(tenant, http).await?,
        AtsKind::Smartrecruiters => {
            if std::env::var("JOBDISCO_SMARTRECRUITERS_TOKEN").is_err() { return Ok(None); }
            smartrecruiters(tenant, http).await?
        }
        AtsKind::Workday | AtsKind::Generic => return Ok(None),
    };
    let mut ids = HashSet::new();
    for job in &jobs {
        if job.external_id.trim().is_empty() || job.title.trim().is_empty()
            || !Url::parse(&job.canonical_url).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
            || !ids.insert(job.external_id.as_str())
        {
            bail!("incomplete or ambiguous job record returned by {}", tenant.ats);
        }
    }
    Ok(Some(jobs))
}

fn required_array<'a>(value: &'a Value, field: &str) -> Result<&'a Vec<Value>> {
    value.get(field).and_then(Value::as_array)
        .with_context(|| format!("missing or malformed vendor response array: {field}"))
}

fn complete_rows(expected: usize, jobs: Vec<JobDraft>) -> Result<Vec<JobDraft>> {
    if jobs.len() != expected {
        bail!("vendor response incomplete: decoded {}/{} records", jobs.len(), expected);
    }
    Ok(jobs)
}

async fn greenhouse(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let url = format!("https://boards-api.greenhouse.io/v1/boards/{}/jobs?content=true", enc(&tenant.tenant_key));
    let body = http.get_json(&url).await?;
    let company = body.get("name").and_then(|v| strv(Some(v))).or_else(|| tenant.company_name.clone()).unwrap_or_else(|| tenant.tenant_key.clone());
    let jobs = required_array(&body, "jobs")?.clone();
    let expected = jobs.len();
    complete_rows(expected, jobs.into_iter().filter_map(|job| {
        let id = idv(job.get("id"))?; let canonical = strv(job.get("absolute_url"))?; let title = strv(job.get("title"))?;
        Some(JobDraft {
            external_id: id, canonical_url: canonical.clone(), apply_url: canonical, company: company.clone(), title,
            description: strip_html(&strv(job.get("content")).unwrap_or_default()),
            location: job.get("location").and_then(|v| v.get("name")).and_then(|v| strv(Some(v))), remote: infer_remote(job.get("location").and_then(|v| v.get("name")).and_then(|v| strv(Some(v))).as_deref()),
            department: job.get("departments").and_then(Value::as_array).map(|d| d.iter().filter_map(|x| x.get("name").and_then(|v| strv(Some(v)))).collect::<Vec<_>>().join(" / ")).filter(|s| !s.is_empty()),
            employment_type: None, compensation: None, published_at: strv(job.get("first_published")), raw: job,
        })
    }).collect())
}

async fn lever(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let eu = tenant.careers_url.contains("jobs.eu.lever.co") || tenant.metadata.get("region").and_then(Value::as_str) == Some("eu");
    let api = if eu { "https://api.eu.lever.co" } else { "https://api.lever.co" };
    let mut out = Vec::new(); let mut seen = HashSet::new();
    for skip in (0..10_000).step_by(100) {
        let url = format!("{api}/v0/postings/{}?mode=json&limit=100&skip={skip}", enc(&tenant.tenant_key));
        let body = http.get_json(&url).await?;
        let Some(batch) = body.as_array() else { bail!("Lever response is not an array"); };
        for job in batch {
            let id = idv(job.get("id")).context("Lever posting is missing its stable id")?;
            if !seen.insert(id.clone()) { bail!("Lever listing repeated a posting during pagination"); }
            let hosted = strv(job.get("hostedUrl")).unwrap_or_else(|| format!("{}/{}", tenant.careers_url.trim_end_matches('/'), id));
            let location = job.get("categories").and_then(|v| v.get("location")).and_then(|v| strv(Some(v)));
            out.push(JobDraft {
                external_id: id, canonical_url: hosted.clone(), apply_url: strv(job.get("applyUrl")).unwrap_or(hosted),
                company: tenant.company_name.clone().unwrap_or_else(|| tenant.tenant_key.clone()), title: strv(job.get("text")).unwrap_or_default(),
                description: strip_html(&[strv(job.get("descriptionPlain")), strv(job.get("description")), strv(job.get("additionalPlain")), strv(job.get("additional"))].into_iter().flatten().collect::<Vec<_>>().join("\n")),
                location: location.clone(), remote: job.get("workplaceType").and_then(|v| strv(Some(v))).map(|v| v.eq_ignore_ascii_case("remote")).or_else(|| infer_remote(location.as_deref())),
                department: job.get("categories").and_then(|v| v.get("department").or_else(|| v.get("team"))).and_then(|v| strv(Some(v))),
                employment_type: job.get("categories").and_then(|v| v.get("commitment")).and_then(|v| strv(Some(v))),
                compensation: job.get("salaryRange").filter(|v| !v.is_null()).map(compact), published_at: epoch_ms(job.get("createdAt")), raw: job.clone(),
            });
        }
        if batch.len() < 100 { return Ok(out); }
    }
    bail!("Lever listing exceeded the pagination cap without an end marker")
}

async fn ashby(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let url = format!("https://api.ashbyhq.com/posting-api/job-board/{}?includeCompensation=true", enc(&tenant.tenant_key));
    let body = http.get_json(&url).await?;
    let jobs = required_array(&body, "jobs")?.clone();
    let expected = jobs.iter().filter(|job| job.get("isListed").and_then(Value::as_bool) != Some(false)).count();
    complete_rows(expected, jobs.into_iter().filter_map(|job| {
        if job.get("isListed").and_then(Value::as_bool) == Some(false) { return None; }
        let canonical = strv(job.get("jobUrl")).or_else(|| strv(job.get("applyUrl")))?;
        let location = strv(job.get("location"));
        Some(JobDraft {
            external_id: idv(job.get("id")).unwrap_or_else(|| canonical.rsplit('/').find(|x| !x.is_empty()).map(ToOwned::to_owned).unwrap_or_else(|| crate::extract::url_id(&canonical))),
            canonical_url: canonical.clone(), apply_url: strv(job.get("applyUrl")).unwrap_or(canonical), company: tenant.company_name.clone().unwrap_or_else(|| tenant.tenant_key.clone()),
            title: strv(job.get("title")).unwrap_or_default(), description: strv(job.get("descriptionPlain")).unwrap_or_else(|| strip_html(&strv(job.get("descriptionHtml")).unwrap_or_default())),
            location: location.clone(), remote: job.get("isRemote").and_then(Value::as_bool).or_else(|| infer_remote(location.as_deref())),
            department: job.get("department").or_else(|| job.get("team")).and_then(|v| strv(Some(v))), employment_type: strv(job.get("employmentType")),
            compensation: job.get("compensation").and_then(|c| c.get("compensationTierSummary").or_else(|| c.get("scrapeableCompensationSalarySummary"))).and_then(|v| strv(Some(v))),
            published_at: strv(job.get("publishedAt")), raw: job,
        })
    }).collect())
}

async fn recruitee(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let url = format!("https://{}.recruitee.com/api/offers/", tenant.tenant_key);
    let body = http.get_json(&url).await?;
    let offers = body.as_array().or_else(|| body.get("offers").and_then(Value::as_array)).context("missing or malformed Recruitee offers array")?.clone();
    let expected = offers.len();
    complete_rows(expected, offers.into_iter().filter_map(|job| {
        let slug = strv(job.get("slug")); let id = idv(job.get("id")).or_else(|| slug.clone())?;
        let canonical = strv(job.get("careers_url")).or_else(|| strv(job.get("url"))).unwrap_or_else(|| format!("https://{}.recruitee.com/o/{}", tenant.tenant_key, slug.clone().unwrap_or_else(|| id.clone())));
        let location = location_value(job.get("location"));
        Some(JobDraft {
            external_id: id, canonical_url: canonical.clone(), apply_url: strv(job.get("careers_apply_url")).unwrap_or(canonical),
            company: strv(job.get("company_name")).or_else(|| tenant.company_name.clone()).unwrap_or_else(|| tenant.tenant_key.clone()),
            title: strv(job.get("title")).unwrap_or_default(), description: strip_html(&strv(job.get("description").or_else(|| job.get("description_html"))).unwrap_or_default()),
            location: location.clone(), remote: job.get("remote").and_then(Value::as_bool).or_else(|| infer_remote(location.as_deref())), department: strv(job.get("department")),
            employment_type: strv(job.get("employment_type")), compensation: job.get("salary").filter(|v| !v.is_null()).map(compact),
            published_at: strv(job.get("published_at").or_else(|| job.get("created_at"))), raw: job,
        })
    }).collect())
}

async fn teamtailor(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let base = Url::parse(&tenant.careers_url)?;
    let feed = format!("{}://{}/jobs.rss?per_page=500", base.scheme(), base.host_str().context("Teamtailor host")?);
    let response = http.get_text(&feed, FetchOptions::xml()).await?;
    let doc = Document::parse(&response.body)?;
    if !matches!(doc.root_element().tag_name().name(), "rss" | "feed" | "RDF") {
        bail!("unexpected Teamtailor response root");
    }
    let mut out = Vec::new();
    for item in doc.descendants().filter(|n| n.has_tag_name("item") || n.has_tag_name("entry")) {
        let title = child_text(item, "title").unwrap_or_default();
        let link = item.children().find(|n| n.has_tag_name("link")).and_then(|n| n.attribute("href").map(ToOwned::to_owned).or_else(|| n.text().map(ToOwned::to_owned))).unwrap_or_default();
        if title.is_empty() || link.is_empty() { bail!("incomplete Teamtailor item"); }
        let id = child_text(item, "guid").or_else(|| child_text(item, "id")).unwrap_or_else(|| crate::extract::url_id(&link));
        let description = child_text(item, "description").or_else(|| child_text(item, "summary")).or_else(|| child_text(item, "content")).unwrap_or_default();
        let location = child_text(item, "location");
        out.push(JobDraft { external_id: id, canonical_url: link.clone(), apply_url: link, company: tenant.company_name.clone().unwrap_or_else(|| tenant.tenant_key.clone()), title,
            description: strip_html(&description), location: location.clone(), remote: infer_remote(location.as_deref()), department: child_text(item,"department"), employment_type: None,
            compensation: None, published_at: child_text(item,"pubDate").or_else(|| child_text(item,"published")).or_else(|| child_text(item,"updated")), raw: Value::Null });
    }
    Ok(out)
}

async fn personio(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let url = format!("https://{}.jobs.personio.de/xml?language=en", tenant.tenant_key);
    let response = http.get_text(&url, FetchOptions::xml()).await?;
    let doc = Document::parse(&response.body)?;
    if doc.root_element().tag_name().name() != "workzag-jobs" {
        bail!("unexpected Personio response root");
    }
    let mut out = Vec::new();
    for p in doc.descendants().filter(|n| n.has_tag_name("position")) {
        let id = child_text(p,"id").unwrap_or_else(|| crate::extract::url_id(&format!("{}:{:?}", tenant.tenant_key, p.range())));
        let canonical = child_text(p,"url").or_else(|| child_text(p,"link")).unwrap_or_else(|| format!("https://{}.jobs.personio.de/job/{}", tenant.tenant_key, id));
        let description = p.descendants().filter(|n| n.has_tag_name("jobDescription")).map(|d| {
            [child_text(d,"name"), child_text(d,"value")].into_iter().flatten().collect::<Vec<_>>().join("\n")
        }).collect::<Vec<_>>().join("\n\n");
        let location = child_text(p,"office").or_else(|| child_text(p,"location"));
        out.push(JobDraft { external_id:id, canonical_url:canonical.clone(), apply_url:canonical, company:tenant.company_name.clone().unwrap_or_else(||tenant.tenant_key.clone()),
            title: child_text(p,"name").or_else(|| child_text(p,"title")).unwrap_or_default(), description:strip_html(&description), location:location.clone(), remote:infer_remote(location.as_deref()),
            department:child_text(p,"department"), employment_type:child_text(p,"employmentType").or_else(||child_text(p,"schedule")), compensation:None,
            published_at:child_text(p,"createdAt").or_else(||child_text(p,"created_at")), raw:Value::Null });
    }
    Ok(out)
}

async fn workable(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let url = format!("https://www.workable.com/api/accounts/{}?details=true", enc(&tenant.tenant_key));
    let body = http.get_json(&url).await?;
    let company = strv(body.get("name")).or_else(|| tenant.company_name.clone()).unwrap_or_else(|| tenant.tenant_key.clone());
    let jobs = required_array(&body, "jobs")?.clone();
    let expected = jobs.len();
    complete_rows(expected, jobs.into_iter().filter_map(|job| {
        let id = strv(job.get("shortcode")).or_else(|| strv(job.get("code"))).or_else(|| idv(job.get("id")))?;
        let canonical = strv(job.get("shortlink")).or_else(|| strv(job.get("application_url"))).or_else(|| strv(job.get("url")))?;
        let location = [strv(job.get("city")),strv(job.get("state")),strv(job.get("country"))].into_iter().flatten().filter(|s|!s.is_empty()).collect::<Vec<_>>().join(", ");
        let location = (!location.is_empty()).then_some(location);
        Some(JobDraft { external_id:id, canonical_url:canonical.clone(), apply_url:strv(job.get("url")).or_else(||strv(job.get("application_url"))).unwrap_or(canonical), company:company.clone(),
            title:strv(job.get("title")).unwrap_or_default(), description:strip_html(&strv(job.get("description")).unwrap_or_default()), location:location.clone(),
            remote:job.get("telecommuting").and_then(Value::as_bool).or_else(||strv(job.get("workplace_type")).map(|s|s=="remote")).or_else(||infer_remote(location.as_deref())),
            department:strv(job.get("department")), employment_type:strv(job.get("employment_type")), compensation:None,
            published_at:strv(job.get("published_on").or_else(||job.get("created_at"))), raw:job })
    }).collect())
}

async fn smartrecruiters(tenant: &Tenant, http: &HttpFetcher) -> Result<Vec<JobDraft>> {
    let token = std::env::var("JOBDISCO_SMARTRECRUITERS_TOKEN").ok();
    let mut opts = FetchOptions::api();
    if let Some(token) = &token { opts.extra_headers.push(("X-SmartToken".into(), token.clone())); }
    let mut summaries = Vec::new();
    let mut complete = false;
    for offset in (0..10_000).step_by(100) {
        let url = format!("https://api.smartrecruiters.com/v1/companies/{}/postings?limit=100&offset={offset}&destination=PUBLIC", enc(&tenant.tenant_key));
        let response = http.get_text(&url, opts.clone()).await?; let body:Value=serde_json::from_str(&response.body)?;
        let batch = required_array(&body, "content")?.clone();
        let total = body.get("totalFound").and_then(Value::as_u64).context("SmartRecruiters missing totalFound")? as usize;
        let n = batch.len();
        summaries.extend(batch);
        if summaries.len() == total { complete = true; break; }
        if summaries.len() > total || n < 100 { bail!("inconsistent SmartRecruiters pagination"); }
    }
    if !complete { bail!("SmartRecruiters listing exceeded the pagination cap"); }
    let mut out=Vec::new();
    for summary in summaries {
        let id=strv(summary.get("uuid")).or_else(||idv(summary.get("id"))).context("SmartRecruiters posting missing id")?;
        let url=format!("https://api.smartrecruiters.com/v1/companies/{}/postings/{}",enc(&tenant.tenant_key),enc(&id));
        let response=http.get_text(&url,opts.clone()).await?; let job:Value=serde_json::from_str(&response.body)?;
        let ad=job.get("jobAd").cloned().unwrap_or(Value::Null);
        let location=[job.pointer("/location/city").and_then(|v| strv(Some(v))),job.pointer("/location/region").and_then(|v| strv(Some(v))),job.pointer("/location/country").and_then(|v| strv(Some(v)))].into_iter().flatten().collect::<Vec<_>>().join(", ");
        let location=(!location.is_empty()).then_some(location);
        let canonical=strv(job.get("ref")).or_else(||strv(summary.get("ref"))).unwrap_or_else(||format!("https://jobs.smartrecruiters.com/{}/{}",tenant.tenant_key,id));
        let description=["companyDescription","jobDescription","qualifications","additionalInformation"].into_iter().filter_map(|k|ad.get(k).and_then(|v| strv(Some(v)))).collect::<Vec<_>>().join("\n");
        out.push(JobDraft{external_id:id,canonical_url:canonical.clone(),apply_url:strv(job.get("applyUrl")).unwrap_or(canonical),company:job.pointer("/company/name").and_then(|v| strv(Some(v))).or_else(||tenant.company_name.clone()).unwrap_or_else(||tenant.tenant_key.clone()),
            title:strv(job.get("name")).or_else(||strv(summary.get("name"))).or_else(||strv(summary.get("title"))).unwrap_or_default(),description:strip_html(&description),location:location.clone(),
            remote:{ let hint=format!("{} {}",location.clone().unwrap_or_default(),ad.get("additionalInformation").and_then(|v| strv(Some(v))).unwrap_or_default()); infer_remote(Some(&hint)) },
            department:job.pointer("/department/label").and_then(|v| strv(Some(v))).or_else(||summary.pointer("/department/label").and_then(|v| strv(Some(v)))),employment_type:job.pointer("/typeOfEmployment/label").and_then(|v| strv(Some(v))).or_else(||summary.pointer("/typeOfEmployment/label").and_then(|v| strv(Some(v)))),
            compensation:job.get("compensation").filter(|v|!v.is_null()).map(compact),published_at:strv(job.get("releasedDate")).or_else(||strv(summary.get("releasedDate"))),raw:job});
    }
    Ok(out)
}

fn child_text(node: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    node.children().find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case(name)).and_then(|n| n.text()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}
fn strv(v: Option<&Value>) -> Option<String> { match v? { Value::String(s)=>Some(s.clone()),Value::Number(n)=>Some(n.to_string()),Value::Bool(b)=>Some(b.to_string()),_=>None } }
fn idv(v: Option<&Value>) -> Option<String> { strv(v) }
fn compact(v:&Value)->String{serde_json::to_string(v).unwrap_or_default()}
fn enc(s:&str)->String{url::form_urlencoded::byte_serialize(s.as_bytes()).collect()}
fn infer_remote(value: Option<&str>)->Option<bool>{let s=value?.to_ascii_lowercase(); if s.contains("remote")||s.contains("anywhere")||s.contains("distributed"){Some(true)}else if s.contains("on-site")||s.contains("onsite")||s.contains("in office"){Some(false)}else{None}}
fn epoch_ms(v:Option<&Value>)->Option<String>{let n=v.and_then(|x|x.as_i64().or_else(||strv(Some(x)).and_then(|s|s.parse().ok())))?; chrono::DateTime::<chrono::Utc>::from_timestamp_millis(n).map(|d|d.to_rfc3339())}
fn location_value(v:Option<&Value>)->Option<String>{match v?{Value::String(s)=>Some(s.clone()),Value::Object(m)=>{let p=["name","city","state","country"].into_iter().filter_map(|k|m.get(k).and_then(|v|strv(Some(v)))).collect::<Vec<_>>();(!p.is_empty()).then(||p.join(", "))},_=>None}}

#[cfg(test)]
mod tests {
    use super::{complete_rows, required_array};
    use serde_json::json;

    #[test]
    fn malformed_vendor_snapshot_is_not_an_empty_board() {
        assert!(required_array(&json!({"error": "temporary failure"}), "jobs").is_err());
        assert!(required_array(&json!({"jobs": null}), "jobs").is_err());
        assert!(required_array(&json!({"jobs": []}), "jobs").unwrap().is_empty());
        assert!(complete_rows(1, vec![]).is_err());
        assert!(complete_rows(0, vec![]).is_ok());
    }
}
