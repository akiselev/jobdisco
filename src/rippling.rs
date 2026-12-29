//! Read public server-rendered boards only. Never persist the page's application state.
use crate::{
    extract::{strip_html, url_id},
    model::JobDraft,
};
use anyhow::{ensure, Context, Result};
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeSet;

fn props(html: &str) -> Result<Value> {
    let doc = Html::parse_document(html);
    let node = doc
        .select(&Selector::parse("script#__NEXT_DATA__").unwrap())
        .next()
        .context("missing Rippling page data")?;
    let mut v: Value = serde_json::from_str(&node.inner_html())?;
    Ok(v.pointer_mut("/props/pageProps")
        .context("missing page properties")?
        .take())
}

pub fn links(url: &str, html: &str, limit: usize) -> Result<Vec<String>> {
    let page = props(html)?;
    let slug = page
        .pointer("/apiData/jobBoard/slug")
        .and_then(Value::as_str)
        .context("missing board slug")?;
    ensure!(
        url.trim_end_matches('/') == format!("https://ats.rippling.com/{slug}/jobs"),
        "unexpected board URL"
    );
    let queries = page
        .pointer("/dehydratedState/queries")
        .and_then(Value::as_array)
        .context("missing queries")?;
    let data = queries
        .iter()
        .find(|q| {
            q.pointer("/queryKey/2") == Some(&Value::from("job-posts"))
                && q.pointer("/queryKey/1").and_then(Value::as_str) == Some(slug)
        })
        .and_then(|q| q.pointer("/state/data"))
        .context("missing public jobs")?;
    let rows = data["items"].as_array().context("missing items")?;
    ensure!(
        !rows.is_empty()
            && rows.len() <= limit
            && data["totalItems"] == rows.len()
            && data["page"] == 0
            && data["totalPages"] == 1,
        "incomplete or oversized Rippling board"
    );
    let mut links = BTreeSet::new();
    for row in rows {
        let id = row["id"].as_str().context("missing posting id")?;
        let target = format!("{}/{id}", url.trim_end_matches('/'));
        ensure!(
            id.len() == 36
                && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                && row["url"] == target
                && links.insert(target),
            "invalid or duplicate posting"
        );
    }
    Ok(links.into_iter().collect())
}

pub fn detail(url: &str, html: &str) -> Result<JobDraft> {
    let page = props(html)?;
    let j = page
        .pointer("/apiData/jobPost")
        .context("missing posting")?;
    ensure!(
        j["url"] == url && j["unlistedFromSearch"] == false,
        "unlisted or mismatched posting"
    );
    let field = |k: &str| {
        j[k].as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    let role = j
        .pointer("/description/role")
        .and_then(Value::as_str)
        .context("missing role")?;
    let description = strip_html(&role.replace("</li>", "</li> • ").replace("</p>", "</p> • "));
    ensure!(
        description.split_whitespace().count() >= 20,
        "incomplete role"
    );
    let location = j["workLocations"].as_array().map(|v| {
        v.iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" / ")
    });
    Ok(JobDraft {
        external_id: url_id(url),
        canonical_url: url.into(),
        apply_url: url.into(),
        company: field("companyName").context("missing company")?,
        title: field("name").context("missing title")?,
        description,
        remote: location
            .as_ref()
            .map(|x| x.to_lowercase().contains("remote")),
        location,
        department: None,
        employment_type: field("employmentType"),
        published_at: field("createdOn"),
        compensation: None,
        raw: serde_json::json!({"extractor":"rippling_public_html"}),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_complete_public_board() {
        let url = "https://ats.rippling.com/example/jobs";
        let id = "01234567-0123-0123-0123-012345678901";
        let html = |n| {
            format!(
                "<script id=\"__NEXT_DATA__\">{}</script>",
                serde_json::json!({"props":{"pageProps":{"apiData":{"jobBoard":{"slug":"example"}},"dehydratedState":{"queries":[{"queryKey":["board","example","job-posts"],"state":{"data":{"page":0,"totalPages":1,"totalItems":n,"items":[{"id":id,"url":format!("{url}/{id}")}]}}}]}}}})
            )
        };
        assert_eq!(links(url, &html(1), 3).unwrap().len(), 1);
        assert!(links(url, &html(2), 3).is_err());
        assert!(links(url, &html(1), 0).is_err());
        assert!(detail(url, &html(1)).is_err());
    }
}
