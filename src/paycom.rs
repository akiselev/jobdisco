//! Paycom individual posting evidence only. The vendor's robots.txt does not
//! allow its frontend posting-list endpoint. A known public detail can embed
//! JSON-LD, but a 200 response and JobPosting metadata don't prove applications
//! are currently accepted. Do not use these records for active snapshots.
use chrono::{DateTime, NaiveDate, Utc};
use scraper::{Html, Selector};
use serde_json::Value;
use url::Url;

// One strict parser shared by board recognition and evidence extraction.
fn route_parts(url: &Url) -> Option<(&str, Option<&str>)> {
    if crate::http::validate_public_url(url).is_err()
        || !matches!(
            url.host_str(),
            Some("www.paycomonline.net" | "paycomonline.net")
        )
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let parts = url.path().split('/').collect::<Vec<_>>();
    let key_ok = |key: &str| key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit());
    match parts.as_slice() {
        ["", "v4", "ats", "web.php", "portal", key, "career-page"] if key_ok(key) => {
            Some((key, None))
        }
        ["", "v4", "ats", "web.php", "portal", key, "jobs", id]
            if key_ok(key) && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some((key, Some(id)))
        }
        _ => None,
    }
}

fn detail_parts(url: &Url) -> Option<(&str, &str)> {
    let (key, id) = route_parts(url)?;
    Some((key, id?))
}

/// Recognize only the public career-page route, not applications or legacy
/// session URLs. Return the canonical per-employer identity for diagnostics.
pub(crate) fn paycom_board_key(page_url: &str) -> Option<String> {
    let url = Url::parse(page_url).ok()?;
    let (key, id) = route_parts(&url)?;
    id.is_none().then(|| key.to_ascii_uppercase())
}

// Recognize the public ATS host even for tracked/legacy URLs, so a
// query string cannot accidentally restore generic active-job extraction.
pub(crate) fn is_paycom_surface(page_url: &str) -> bool {
    Url::parse(page_url).is_ok_and(|u| {
        matches!(
            u.host_str(),
            Some("www.paycomonline.net" | "paycomonline.net")
        )
    })
}
pub(crate) fn is_paycom_detail(page_url: &str) -> bool {
    Url::parse(page_url)
        .ok()
        .is_some_and(|u| detail_parts(&u).is_some())
}

#[derive(Debug, Clone)]
pub(crate) struct PaycomDetailEvidence {
    // Only the public JSON-LD on the page, never shell JWTs or applicant data.
    #[cfg(test)]
    pub metadata: Value,
    // A past validThrough is an explicit expiry signal. Missing/future/invalid
    // dates do not establish active status.
    pub explicitly_expired: bool,
}

fn expired(value: &Value, now: DateTime<Utc>) -> bool {
    let Some(date) = value.get("validThrough").and_then(Value::as_str) else {
        return false;
    };
    if let Ok(end) = DateTime::parse_from_rfc3339(date) {
        return end.with_timezone(&Utc) < now;
    }
    // Date only has no timezone/expiration hour. Require it to be safely in
    // the past even under a local timezone and an end-of-day interpretation.
    if let Ok(end) = NaiveDate::parse_from_str(date, "%Y-%m-%d") {
        return (now.date_naive() - end).num_days() >= 2;
    }
    false
}

/// Parse identity-matched public evidence; never produce confirmed-open
/// status from this function. None means missing/ambiguous/mismatched evidence,
/// not closed. The observed Paycom template has no visible postingStatus or
/// apply control until JavaScript loads an API requiring bearer auth.
pub(crate) fn inspect_paycom_detail(
    page_url: &str,
    document: &Html,
    now: DateTime<Utc>,
) -> Option<PaycomDetailEvidence> {
    let url = Url::parse(page_url).ok()?;
    let (key, id) = detail_parts(&url)?;
    let sel = Selector::parse("script[type='application/ld+json']#google-job-json-ld")
        .expect("static selector");
    let mut nodes = document.select(&sel);
    let raw = nodes.next()?.text().collect::<String>();
    if nodes.next().is_some() {
        return None;
    }
    let value = serde_json::from_str::<Value>(&raw).ok()?;
    if value.get("@type").and_then(Value::as_str) != Some("JobPosting") {
        return None;
    }
    let candidate = Url::parse(value.get("url")?.as_str()?).ok()?;
    let (candidate_key, candidate_id) = detail_parts(&candidate)?;
    if candidate.origin() != url.origin()
        || !candidate_key.eq_ignore_ascii_case(key)
        || candidate_id != id
    {
        return None;
    }
    let populated = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    if !populated(value.get("identifier"))
        || !populated(value.get("title"))
        || !populated(value.get("description"))
        || !populated(value.get("hiringOrganization").and_then(|v| v.get("name")))
    {
        return None;
    }
    let explicitly_expired = expired(&value, now);
    Some(PaycomDetailEvidence {
        #[cfg(test)]
        metadata: value,
        explicitly_expired,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const URL: &str = "https://www.paycomonline.net/v4/ats/web.php/portal/82686518153C86C72E6A4B4ECE2A11CF/jobs/561707";
    fn fixture(valid_through: Option<&str>, url: &str) -> Html {
        // Schema mirrors the observed Gill detail, with invented job content.
        let mut job = serde_json::json!({
            "@context":"https://schema.org/", "@type":"JobPosting",
            "title":"Example job", "identifier":"J0T533561707", "url":url,
            "description":"A sample posting, not a currently active vacancy.",
            "hiringOrganization":{"@type":"Organization","name":"Example"},
            "datePosted":"2026-07-30"
        });
        if let Some(end) = valid_through {
            job["validThrough"] = Value::String(end.to_string());
        }
        Html::parse_document(&format!(
            "<html><head><script type='application/ld+json' id='google-job-json-ld'>{job}</script></head><body><noscript>You need to enable JavaScript to run this app.</noscript></body></html>"
        ))
    }
    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-29T03:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }
    #[test]
    fn observed_detail_shape_is_unverified_not_expired() {
        let evidence = inspect_paycom_detail(URL, &fixture(None, URL), now()).unwrap();
        assert_eq!(evidence.metadata["identifier"], "J0T533561707");
        assert!(!evidence.explicitly_expired);
        for date in ["2027-01-01", "2026-12-28", "not-a-date"] {
            assert!(
                !inspect_paycom_detail(URL, &fixture(Some(date), URL), now())
                    .unwrap()
                    .explicitly_expired
            );
        }
    }
    #[test]
    fn explicit_past_metadata_expiry_is_not_active() {
        for date in ["2026-12-27", "2026-12-29T02:00:00Z"] {
            assert!(
                inspect_paycom_detail(URL, &fixture(Some(date), URL), now())
                    .unwrap()
                    .explicitly_expired
            );
        }
    }
    #[test]
    fn rejects_cross_tenant_and_unrecognized_paths() {
        assert!(is_paycom_detail(URL));
        assert_eq!(
            paycom_board_key(&URL.replace("jobs/561707", "career-page")).as_deref(),
            Some("82686518153C86C72E6A4B4ECE2A11CF")
        );
        let wrong = URL.replace("561707", "561708");
        assert!(inspect_paycom_detail(URL, &fixture(None, &wrong), now()).is_none());
        assert!(!is_paycom_detail(
            &URL.replace("jobs/561707", "career-page")
        ));
        assert!(!is_paycom_detail(&URL.replace(
            "www.paycomonline.net",
            "www.paycomonline.net.example.com"
        )));
        assert!(!is_paycom_detail(&format!("{URL}?session=secret")));
    }
}

#[cfg(test)]
#[test]
fn paycom_never_yields_active_generic_job() {
    let url="https://www.paycomonline.net/v4/ats/web.php/portal/82686518153C86C72E6A4B4ECE2A11CF/jobs/561707";
    let html = format!(
        r#"<script id="google-job-json-ld" type="application/ld+json">{{"@type":"JobPosting","url":"{url}","identifier":"J0T533561707","title":"Engineer","description":"{}","hiringOrganization":{{"name":"Example"}}}}</script>"#,
        "words ".repeat(40)
    );
    for u in [url.to_owned(), format!("{url}?source=public")] {
        assert!(crate::extract::extract_page(&u, &html).jobs.is_empty());
        assert!(crate::extract::extract_detail_job(&u, &html).is_none());
    }
}
