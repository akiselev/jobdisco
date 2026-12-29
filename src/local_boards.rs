//! Only public links in employer-rendered listings. Arrowhead is scoped to its Pasadena office.
use crate::{extract::url_id, model::JobDraft};
use anyhow::{ensure, Context, Result};
use scraper::{ElementRef, Html, Selector};
use std::collections::BTreeSet;

pub const ARROW: &str = "https://arrowheadpharma.com/en-us/careers/job-openings";
pub const LUX: &str = "https://luxima.com/careers";
fn select(css: &str) -> Selector {
    Selector::parse(css).unwrap()
}
fn text(node: ElementRef<'_>) -> String {
    node.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
pub fn links(board: &str, body: &str, limit: usize) -> Result<BTreeSet<String>> {
    let doc = Html::parse_document(body);
    ensure!(
        doc.select(&select("a[rel=next],.next.page-numbers"))
            .next()
            .is_none(),
        "pagination unsupported"
    );
    let mut links = BTreeSet::new();
    let arrow = board == ARROW;
    let cards = select(if arrow {
        ".results .job"
    } else {
        ".job-listing-card"
    });
    for card in doc.select(&cards) {
        if arrow
            && !card
                .value()
                .attr("data-filter")
                .context("missing office")?
                .contains("[offices:Pasadena, CA]")
        {
            continue;
        }
        let href = card
            .select(&select("a[href]"))
            .next()
            .and_then(|a| a.value().attr("href"))
            .context("missing posting URL")?;
        let url = if arrow {
            let (id, query) = href
                .strip_prefix("/en-us/careers/job-openings/")
                .and_then(|v| v.split_once("?gh_jid="))
                .context("unknown job URL")?;
            ensure!(
                id == query && !id.is_empty() && id.bytes().all(|x| x.is_ascii_digit()),
                "invalid posting ID"
            );
            format!("https://arrowheadpharma.com{href}")
        } else {
            let slug = href
                .strip_prefix("https://luxima.com/job-posting/")
                .context("unexpected job path")?
                .trim_end_matches('/');
            ensure!(
                !slug.is_empty() && slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "invalid slug"
            );
            href.to_owned()
        };
        links.insert(url);
    }
    ensure!(
        !links.is_empty() && links.len() <= limit.min(30),
        "no verified local links or job cap exceeded"
    );
    Ok(links)
}

pub fn detail(board: &str, url: &str, body: &str) -> Result<JobDraft> {
    let doc = Html::parse_document(body);
    let arrow = board == ARROW;
    let field = |css| {
        doc.select(&select(css))
            .next()
            .map(text)
            .filter(|s| !s.is_empty())
    };
    let title = field(if arrow {
        "main h1"
    } else {
        "main .jp-section h2"
    })
    .context("missing title")?;
    let location = if arrow {
        let loc = field("main p.loc").context("missing office")?;
        // The public Pasadena facet also lists remote roles. Preserve the detail
        // value verbatim so an unspecified remote region stays unconfirmed.
        ensure!(
            !loc.trim_start_matches("Office Location:").trim().is_empty(),
            "missing office"
        );
        Some(
            loc.trim_start_matches("Office Location:")
                .trim()
                .to_string(),
        )
    } else {
        None
    };
    let section = if arrow {
        "main section.body-copy"
    } else {
        "main .jp-section .brxe-text.list-default"
    };
    let node = doc
        .select(&select(section))
        .next()
        .context("missing job section")?;
    let description = node
        .select(&select("p, li, h2, h3, h4, .pay-range"))
        .map(text)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(
        description.split_whitespace().count() >= 40,
        "incomplete description"
    );
    Ok(JobDraft {
        external_id: url_id(url),
        canonical_url: url.into(),
        apply_url: url.into(),
        company: if arrow {
            "Arrowhead Pharmaceuticals"
        } else {
            "Luxima Technology"
        }
        .into(),
        title,
        description,
        location,
        remote: None,
        department: None,
        employment_type: None,
        published_at: None,
        compensation: None,
        raw: serde_json::json!({"extractor":"public_employer_html"}),
    })
}

#[test]
fn reject_navigation_and_unverified_links() {
    assert!(links(LUX, "<a href='/careers'>Jobs</a>", 3).is_err());
    assert!(links(ARROW,"<div class='results'><div class='job' data-filter='[offices:Pasadena, CA]'><a href='/en-us/careers/job-openings/42?gh_jid=42'>Role</a></div></div>",3).is_ok());
    assert!(detail(LUX, LUX, "<main><h2>Careers</h2></main>").is_err());
}

#[test]
fn posted_office_wins_over_board_facet() {
    let html = format!(
        r#"<main><h1>Engineer</h1><p class="loc">Office Location: Remote</p><section class="body-copy"><p>{}</p></section></main>"#,
        "word ".repeat(45)
    );
    assert_eq!(
        detail(ARROW, ARROW, &html).unwrap().location.as_deref(),
        Some("Remote")
    );
}

pub fn jazz_detail(url: &str, body: &str) -> Result<JobDraft> {
    let doc = Html::parse_document(body);
    let field = |css| {
        doc.select(&select(css))
            .next()
            .map(text)
            .filter(|s| !s.is_empty())
    };
    let title = field(".job-header h2").context("missing JazzHR title")?;
    let location = field(".job-header [title=Location]");
    let node = doc
        .select(&select(".job-details #job-description"))
        .next()
        .context("missing JazzHR description")?;
    let description = node
        .select(&select("p, li, h2, h3, h4"))
        .map(text)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(
        description.split_whitespace().count() >= 40,
        "incomplete JazzHR description"
    );
    Ok(JobDraft {
        external_id: url_id(url),
        canonical_url: url.into(),
        apply_url: url.into(),
        company: String::new(),
        title,
        description,
        location,
        remote: None,
        department: None,
        employment_type: field("#resumator-job-employment"),
        published_at: None,
        compensation: None,
        raw: serde_json::json!({"extractor":"public_jazzhr"}),
    })
}

#[test]
fn jazz_navigation_is_not_a_job() {
    assert!(jazz_detail(
        "https://example.applytojob.com/apply/",
        "<h1>Careers</h1><p>Apply</p>"
    )
    .is_err());
    let html=format!("<div class='job-header'><h2>Linux Engineer</h2><div title='Location'>Pasadena, CA</div></div><div class='job-details'><div id='job-description'><p>{}</p></div></div><form>private</form>", "word ".repeat(45));
    let j = jazz_detail("https://example.applytojob.com/apply/abc/Engineer", &html).unwrap();
    assert_eq!(j.location.as_deref(), Some("Pasadena, CA"));
    assert!(!j.description.contains("private"));
}
