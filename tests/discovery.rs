use jobdisco::{ats::detect_tenant, extract::{extract_detail_job, extract_page}, model::AtsKind};

#[test]
fn detects_supported_tenants() {
    let cases = [
        ("https://boards.greenhouse.io/acme/jobs/123", AtsKind::Greenhouse, "acme"),
        ("https://jobs.lever.co/acme/abcd", AtsKind::Lever, "acme"),
        ("https://jobs.ashbyhq.com/acme/abcd", AtsKind::Ashby, "acme"),
        ("https://acme.recruitee.com/o/dev", AtsKind::Recruitee, "acme"),
        ("https://acme.jobs.personio.de/job/42", AtsKind::Personio, "acme"),
        ("https://apply.workable.com/acme/j/ABC", AtsKind::Workable, "acme"),
        ("https://careers.smartrecruiters.com/Acme", AtsKind::Smartrecruiters, "Acme"),
        ("https://ghr.wd1.myworkdayjobs.com/Lateral-US", AtsKind::Workday, "ghr.wd1.myworkdayjobs.com/Lateral-US"),
    ];
    for (url, kind, key) in cases {
        let found = detect_tenant(url, "test").unwrap();
        assert_eq!(found.ats, kind);
        assert_eq!(found.tenant_key, key);
    }
    // Workday site path must be preserved in the careers URL (bare host 406s).
    let wd = detect_tenant("https://ghr.wd1.myworkdayjobs.com/en-US/Lateral-US/job/x", "test").unwrap();
    assert_eq!(wd.careers_url, "https://ghr.wd1.myworkdayjobs.com/Lateral-US");
    // Junk/asset segments are never tenants.
    assert!(detect_tenant("https://jobs.lever.co/robots.txt", "test").is_none());
    assert!(detect_tenant("https://jobs.lever.co/logo.png", "test").is_none());
    assert!(detect_tenant("https://boards.greenhouse.io/favicon.ico", "test").is_none());
}

#[test]
fn extracts_jobposting_jsonld_and_links() {
    let html = r#"
      <html><body>
      <script type="application/ld+json">{
        "@context":"https://schema.org","@type":"JobPosting","title":"Senior Rust Engineer",
        "description":"<p>Build things</p>","datePosted":"2026-08-01",
        "hiringOrganization":{"name":"Acme"},"jobLocationType":"TELECOMMUTE",
        "url":"https://example.com/jobs/rust"
      }</script>
      <a href="/jobs/other">Other engineer</a>
      <a rel="next" href="/careers?page=2">Next</a>
      </body></html>
    "#;
    let result = extract_page("https://example.com/careers", html);
    assert_eq!(result.jobs.len(), 1);
    assert_eq!(result.jobs[0].title, "Senior Rust Engineer");
    assert_eq!(result.jobs[0].remote, Some(true));
    assert_eq!(result.job_links, vec!["https://example.com/jobs/other"]);
    assert_eq!(result.next_links, vec!["https://example.com/careers?page=2"]);
}


#[test]
fn extracts_detail_page_without_jsonld() {
    let html = r#"
      <html><head>
        <meta property="og:site_name" content="Acme">
        <link rel="canonical" href="/jobs/rust">
      </head><body><main>
        <h1>Senior Rust Engineer</h1>
        <div class="job-location">Remote — US</div>
        <p>We are hiring a senior engineer to build reliable distributed systems in Rust.</p>
        <p>You will own architecture, implementation, testing, operations, mentoring, and production reliability across the platform.</p>
        <p>The role works closely with product and infrastructure teams and requires strong systems programming experience.</p>
      </main></body></html>
    "#;
    let job = extract_detail_job("https://example.com/jobs/rust?ref=careers", html).unwrap();
    assert_eq!(job.title, "Senior Rust Engineer");
    assert_eq!(job.company, "Acme");
    assert_eq!(job.location.as_deref(), Some("Remote — US"));
    assert_eq!(job.remote, Some(true));
    assert_eq!(job.canonical_url, "https://example.com/jobs/rust");
}

#[test]
fn decodes_double_escaped_entities_in_detail_fallback() {
    // Workday renders og:title with &amp;amp; (double-encoded): scraper decodes
    // one level, leaving a literal `&amp;` that must be decoded again.
    let html = r#"
      <html><head>
        <meta property="og:site_name" content="Bank of America">
        <meta property="og:title" content="Credit Underwriter - Global Wealth &amp;amp; Investment Management">
        <link rel="canonical" href="/jobs/x">
      </head><body><main>
        <h1>Credit Underwriter - Global Wealth &amp;amp; Investment Management</h1>
        <div class="job-location">New York, NY &amp;amp; NJ</div>
        <p>We are hiring an underwriter to work across our lending portfolio in a fast paced environment.</p>
        <p>You will own the pipeline, collaborate with relationship managers, and drive decisions for clients.</p>
        <p>The role requires attention to detail and experience with commercial lending products.</p>
      </main></body></html>
    "#;
    let job = extract_detail_job("https://example.com/jobs/x", html).unwrap();
    assert_eq!(job.title, "Credit Underwriter - Global Wealth & Investment Management");
    assert_eq!(job.location.as_deref(), Some("New York, NY & NJ"));
}
