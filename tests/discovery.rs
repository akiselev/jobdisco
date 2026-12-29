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
    // Direct subdomain ATS board roots need no path to identify the tenant.
    assert_eq!(detect_tenant("https://acme.recruitee.com", "test").unwrap().tenant_key, "acme");
    assert_eq!(detect_tenant("https://acme.jobs.personio.de/", "test").unwrap().tenant_key, "acme");
    assert_eq!(detect_tenant("https://acme.teamtailor.com", "test").unwrap().tenant_key, "acme.teamtailor.com");
    assert!(detect_tenant("https://otherteamtailor.example/", "test").is_none());
    assert!(detect_tenant("https://ghr.wd1.myworkdayjobs.com", "test").is_none());
    assert!(detect_tenant("https://user:pass@jobs.lever.co/acme", "test").is_none());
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

use jobdisco::{
    browser::BrowserPool,
    config::{AppPaths, RuntimeConfig},
    db::Db,
    http::HttpFetcher,
    model::{JobDraft, JobQuery, JobStatus, TenantDraft, FetchMode, ScanSummary, Tenant},
    rpc::{dispatch, RpcRequest},
    scanner::Scanner,
};
use std::{path::Path, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};

fn test_scanner(root: &Path) -> Scanner {
    test_scanner_mode(root, false)
}
fn test_scanner_mode(root: &Path, public_only: bool) -> Scanner {
    let paths = AppPaths {
        data_dir: root.to_path_buf(),
        cache_dir: root.join("cache"),
        config_dir: root.join("config"),
        db_path: root.join("jobdisco.sqlite"),
        browser_runtime_dir: root.join("browser-runtime"),
        chrome_profile_dir: root.join("chrome-profile"),
    };
    let db = Db::open(&paths.db_path).unwrap();
    let mut cfg = RuntimeConfig::load();
    cfg.public_only = public_only;
    cfg.global_concurrency = 3;
    cfg.per_host_concurrency = 1;
    cfg.min_host_delay = Duration::from_millis(100);
    let http = HttpFetcher::new(db.clone(), cfg.clone()).unwrap();
    let browser = BrowserPool::new(paths, db.clone(), 1).unwrap();
    Scanner::new(db, http, browser, cfg)
}

async fn mock_board(challenge: bool) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut req = Vec::new();
            let mut buf = [0; 1024];
            while !req.windows(4).any(|b| b == b"\r\n\r\n") {
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 { break; }
                req.extend_from_slice(&buf[..n]);
            }
            let req = String::from_utf8_lossy(&req);
            let path = req.split_whitespace().nth(1).unwrap_or("");
            let (status, headers, body) = if path == "/robots.txt" {
                ("200 OK", "Content-Type: text/plain\r\n", "User-agent: *\nAllow: /")
            } else if challenge {
                ("200 OK", "Content-Type: text/html\r\ncf-mitigated: challenge\r\n", "<html><title>Just a moment...</title></html>")
            } else if path == "/careers" {
                ("200 OK", "Content-Type: text/html\r\n", "<html><a href='/jobs/a'>Engineer A</a><a href='/jobs/b'>Engineer B</a></html>")
            } else if path == "/jobs/a" {
                ("200 OK", "Content-Type: text/html\r\n", r#"<html><script type="application/ld+json">{"@type":"JobPosting","title":"Engineer A","description":"Engineering role","identifier":{"value":"a"}}</script></html>"#)
            } else {
                ("404 Not Found", "Content-Type: text/plain\r\n", "no such job")
            };
            let response = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (base, task)
}

#[tokio::test]
async fn public_only_rpc_refuses_private_sources_and_rendering_before_network() {
    let root = tempfile::tempdir().unwrap();
    let scanner = test_scanner_mode(root.path(), true);
    let ping = dispatch(&scanner, RpcRequest::Ping).await.unwrap().data.unwrap();
    assert_eq!(ping["public_only"], true);
    assert_eq!(ping["db"], scanner.db.path().to_str().unwrap());
    let make_source = |url: &str, mode: FetchMode| RpcRequest::TenantPut {
        ats: AtsKind::Generic, tenant_key: "synthetic".into(),
        careers_url: url.into(), company_name: None, company_domain: None,
        source: "test".into(), fetch_mode: mode,
    };
    // These are synthetically denied before opening any network connection.
    assert!(dispatch(&scanner, make_source("https://169.254.169.254/", FetchMode::Http)).await.is_err());
    assert!(dispatch(&scanner, make_source("https://example.com/", FetchMode::Session)).await.is_err());
    assert!(dispatch(&scanner, RpcRequest::Fetch{url: "https://example.com/".into(), mode: FetchMode::Browser, expand:true}).await.is_err());
    assert!(dispatch(&scanner, RpcRequest::Fetch{url: "https://127.0.0.1/".into(), mode: FetchMode::Http, expand:false}).await.is_err());
    assert!(dispatch(&scanner, RpcRequest::Discover{url: "https://[::1]/".into(), source:"test".into(), register_generic:true}).await.is_err());
    assert!(dispatch(&scanner, RpcRequest::CommonCrawl{selector:"latest".into(),limit_per_family:1,bulk:true,only:vec![]}).await.is_err());
    assert!(dispatch(&scanner, make_source("https://example.com/jobs", FetchMode::Http)).await.unwrap().ok);
    assert!(dispatch(&scanner, RpcRequest::TenantMode{tenant:"generic:synthetic".into(),mode:FetchMode::Browser}).await.is_err());
    assert_eq!(scanner.db.list_tenants(false, 10).unwrap().len(), 1);
}

#[tokio::test]
async fn access_denial_or_partial_listing_preserves_prior_jobs() {
    for challenge in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let scanner = test_scanner(root.path());
        let (base, server) = mock_board(challenge).await;
        let tenant = scanner.db.upsert_tenant(&TenantDraft {
            ats: AtsKind::Generic, tenant_key: "test-board".into(), careers_url: format!("{base}/careers"),
            company_domain: None, company_name: Some("Example".into()), discovered_from: "mock".into(),
            fetch_mode: FetchMode::Http, metadata: serde_json::Value::Null,
        }).unwrap();
        let previous = JobDraft {
            external_id: "old".into(), canonical_url: format!("{base}/jobs/old"),
            apply_url: format!("{base}/jobs/old"), company: "Example".into(), title: "Prior job".into(),
            description: "Previously verified".into(), location: None, remote: None, department: None,
            employment_type: None, compensation: None, published_at: None, raw: serde_json::Value::Null,
        };
        scanner.db.replace_tenant_jobs(&tenant, &[previous]).unwrap();
        let existing = scanner.db.list_jobs(&JobQuery { active: Some(true), limit: 10, ..Default::default() }).unwrap();
        scanner.db.set_job_status(&[existing[0].id.clone()], JobStatus::Accepted).unwrap();
        let result = scanner.scan_tenant(tenant.clone()).await;
        let error = result.error.expect("scan must not accept interstitial/incomplete snapshot");
        assert!(error.contains(if challenge { "access interstitial" } else { "generic detail crawl incomplete" }), "{error}");
        let active = scanner.db.list_jobs(&JobQuery { active: Some(true), limit: 10, ..Default::default() }).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].external_id, "old");
        assert_eq!(active[0].status, JobStatus::Accepted);
        assert!(scanner.db.get_tenant(&tenant.id).unwrap().unwrap().last_error.is_some());
        if challenge { assert!(scanner.db.host_blocked_until("127.0.0.1").unwrap().is_some()); }
        server.abort();
    }
}

/// Explicit opt-in public feed smoke test: uses a NEW dedicated directory,
/// never the caller's normal database or browser profile.
#[tokio::test]
#[ignore = "requires public ATS network access and a fresh JOBDISCO_PILOT_DIR"]
async fn live_public_ats_pilot() {
    let root = std::path::PathBuf::from(std::env::var_os("JOBDISCO_PILOT_DIR").expect("set an explicit pilot output directory"));
    std::fs::create_dir_all(&root).unwrap();
    assert!(!root.join("jobdisco.sqlite").exists(), "refusing to touch an existing pilot database");
    let scanner = test_scanner(&root);
    let urls = [
        "https://jobs.ashbyhq.com/oratomic",
        "https://jobs.ashbyhq.com/revel",
        "https://apply.workable.com/molecular-instruments/",
    ].into_iter().map(ToOwned::to_owned).collect();
    let sources = dispatch(&scanner, RpcRequest::TenantImport { urls, source: "official-employer-boards".into() }).await.unwrap();
    let tenants: Vec<Tenant> = serde_json::from_value(sources.data.unwrap()).unwrap();
    assert_eq!(tenants.len(), 3);
    let ids = tenants.iter().map(|tenant| tenant.id.clone()).collect();
    let response = dispatch(&scanner, RpcRequest::TenantScan { tenants: ids }).await.unwrap();
    let summary: ScanSummary = serde_json::from_value(response.data.unwrap()).unwrap();
    std::fs::write(root.join("scan.json"), serde_json::to_vec_pretty(&summary).unwrap()).unwrap();
    let jobs = scanner.db.list_jobs(&JobQuery { active: Some(true), limit: 10_000, ..Default::default() }).unwrap();
    let mut output = String::new();
    for job in &jobs { output.push_str(&serde_json::to_string(job).unwrap()); output.push('\n'); }
    std::fs::write(root.join("jobs.ndjson"), output).unwrap();
    println!("pilot summary: {}", serde_json::to_string_pretty(&summary).unwrap());
    println!("active jobs: {}; tenants: {}", jobs.len(), tenants.len());
    assert!(summary.succeeded > 0 && !jobs.is_empty(), "no successful nonempty public feed in pilot");
}

#[test]
fn public_application_handoff_preserves_listing_identity() {
    let page="https://acme.com/careers/engineer";
    let structured=r#"<script type="application/ld+json">{"@type":"JobPosting","title":"Engineer","description":"A detailed job.","url":"/careers/engineer","identifier":{"value":"123"}}</script>"#;
    let html=format!("{structured}<a href='https://jobs.lever.co/acme/123/apply'>Apply now</a><form action='https://other.com/submit'></form>");
    let j=extract_page(page,&html).jobs.remove(0);
    assert_eq!(j.canonical_url,page);
    assert_eq!(j.external_id,"123");
    assert_eq!(j.apply_url,"https://jobs.lever.co/acme/123/apply");
    let html=format!("{structured}<a href='https://forms.acme.com/role/123'>Apply online</a>");
    assert_eq!(extract_page(page,&html).jobs[0].apply_url,"https://forms.acme.com/role/123");
    for cta in ["<a href='https://127.0.0.1/private'>Apply now</a>",
        "<a href='https://forms.acme.com/role?token=secret'>Apply now</a>",
        "<a href='https://forms.acme.com/one'>Apply</a><a href='https://forms.acme.com/two'>Apply Now</a>",
        "<form action='https://forms.acme.com/submit' method='post'><button>Apply</button></form>"] {
        assert_eq!(extract_page(page,&format!("{structured}{cta}")).jobs[0].apply_url,page);
    }
}

#[test]
fn hosted_html_board_detection_and_iframe_discovery() {
    for (input,board,surface) in [
        ("https://acme.breezy.hr/p/abcdef012345-engineer","https://acme.breezy.hr/","breezy"),
        ("https://acme.applytojob.com/apply/aBC1/Engineer","https://acme.applytojob.com/apply","jazzhr"),
    ] {
        let d=detect_tenant(input,"test").unwrap();
        assert_eq!(d.ats,AtsKind::Generic);
        assert_eq!(d.careers_url,board);
        assert_eq!(d.metadata["surface"],surface);
    }
    assert!(detect_tenant("https://acme.breezy.hr/logo.png","test").is_none());
    assert!(detect_tenant("https://acme.applytojob.com/robots.txt","test").is_none());
    let extracted=extract_page("https://acme.com/jobs", "<iframe src='https://acme.breezy.hr/'></iframe><iframe src='https://other.com/unknown'></iframe>");
    assert_eq!(extracted.candidate_links,vec!["https://acme.breezy.hr/"]);
}

#[test]
fn microdata_custom_board_with_external_application() {
    let page="https://acme.com/careers/engineer";
    let html=format!(r#"<div itemscope itemtype="https://schema.org/JobPosting"><h1 itemprop="title">Engineer</h1>
    <div itemprop="description"><p>{}</p></div><meta itemprop="addressLocality" content="Pasadena">
    <meta itemprop="addressRegion" content="CA"><meta itemprop="hiringOrganization" content="Acme">
    <a href="https://acme.applytojob.com/apply/xyz/Engineer">Apply</a></div>"#,"word ".repeat(45));
    let x=extract_page(page,&html);
    assert_eq!(x.jobs.len(),1);
    assert_eq!(x.jobs[0].apply_url,"https://acme.applytojob.com/apply/xyz/Engineer");
    assert_eq!(x.jobs[0].location.as_deref(),Some("Pasadena, CA"));
    assert_eq!(x.jobs[0].description.split_whitespace().count(),45);
    // No schema or explicit scoped description: do not turn navigation into an opening.
    assert!(extract_page(page,"<h1>Careers</h1><form><button>Apply</button></form>").jobs.is_empty());
}

#[test]
fn public_platform_tenant_discovery_uses_actual_board_identity() {
    let d=detect_tenant("https://astrolab.pinpointhq.com/en/postings/50b8f7d7-891b-42dd-82a3-8879328d46dc","test").unwrap();
    assert_eq!(d.careers_url,"https://astrolab.pinpointhq.com/");
    assert_eq!(d.metadata["surface"],"pinpoint");
    let d=detect_tenant("https://recruiting.paylocity.com/recruiting/jobs/All/97018aeb-2740-4480-b511-306af87c33c1/Votaw","test").unwrap();
    assert_eq!(d.tenant_key,"paylocity-97018aeb-2740-4480-b511-306af87c33c1");
    assert_eq!(d.careers_url,"https://recruiting.paylocity.com/Recruiting/Jobs/All/97018aeb-2740-4480-b511-306af87c33c1");
    assert!(detect_tenant("https://recruiting.paylocity.com/Recruiting/Jobs/Details/123","test").is_none());
    let d=detect_tenant("https://acme.applicantpro.com/iframe/123.html","test").unwrap();
    assert_eq!(d.careers_url,"https://acme.applicantpro.com/iframe/");
    assert!(detect_tenant("https://acme.applicantpro.com/admin/","test").is_none());
    // A job detail on a shared host cannot identify the employer from the
    // number alone; discovery uses its explicit board href.
    let ex=extract_page("https://recruiting.paylocity.com/Recruiting/Jobs/Details/123",
        r#"<a href="/Recruiting/Jobs/All/97018aeb-2740-4480-b511-306af87c33c1">All Jobs</a>"#);
    assert!(ex.candidate_links.iter().any(|u|detect_tenant(u,"test").is_some()));
}

#[test]
fn explicit_trinet_closure_overrides_retained_description() {
    let url="https://app.trinethire.com/companies/123-acme/jobs/456-engineer";
    let ordinary=format!(r#"<h1>Engineer</h1><main>{}</main><script type="application/ld+json">{{"@type":"JobPosting","title":"Engineer","description":"{}","url":"{}"}}</script>"#,"word ".repeat(50),"word ".repeat(50),url);
    for status in ["This job is currently not open for applications.","This position has been filled."]{
        let html=format!("{ordinary}<div class='row'>{status}</div>");
        let parsed=extract_page(url,&html);
        assert!(parsed.explicitly_closed);
        assert!(parsed.jobs.is_empty());
        assert!(extract_detail_job(url,&html).is_none());
        // Same phrase on another host is not authoritative closure evidence.
        assert!(!extract_page("https://acme.com/jobs/456",&html).explicitly_closed);
    }
    assert!(!extract_page(url,&ordinary).explicitly_closed);
    assert!(!extract_page(url,"<h1>Unavailable</h1>").explicitly_closed);
}

#[test]
fn keyset_cursor_matches_storage_timestamp_across_a_shared_scan_time() {
    use std::collections::HashSet;
    let root = tempfile::tempdir().unwrap();
    let db = Db::open(&root.path().join("jobdisco.sqlite")).unwrap();
    let tenant = db.upsert_tenant(&TenantDraft {
        ats: AtsKind::Generic, tenant_key: "boundary".into(),
        careers_url: "https://example.org/careers".into(),
        company_domain: None, company_name: Some("Fixture".into()),
        discovered_from: "test".into(), fetch_mode: FetchMode::Http,
        metadata: serde_json::Value::Null,
    }).unwrap();
    let jobs = (0..1232).map(|i| JobDraft {
        external_id: i.to_string(),
        canonical_url: format!("https://example.org/jobs/{i}"),
        apply_url: format!("https://example.org/jobs/{i}"),
        company: "Fixture".into(), title: "Engineer".into(),
        description: "Test posting".into(), location: None, remote: None,
        department: None, employment_type: None, compensation: None,
        published_at: None, raw: serde_json::Value::Null,
    }).collect::<Vec<_>>();
    db.replace_tenant_jobs(&tenant, &jobs).unwrap();
    let first = db.list_jobs(&JobQuery { limit: 1000, ..Default::default() }).unwrap();
    assert_eq!(first.len(), 1000);
    // The CLI uses these exact fields returned by JSON RPC to construct its cursor.
    let cursor = serde_json::to_value(first.last().unwrap()).unwrap();
    let stamp = cursor["last_seen_at"].as_str().unwrap();
    assert!(stamp.ends_with('Z'));
    let next = db.list_jobs(&JobQuery {
        limit: 1000,
        before_last_seen_at: Some(stamp.into()),
        before_id: Some(cursor["id"].as_str().unwrap().into()),
        ..Default::default()
    }).unwrap();
    assert_eq!(next.len(), 232);
    let unique = first.iter().chain(&next).map(|job| &job.id).collect::<HashSet<_>>();
    assert_eq!(unique.len(), 1232);
}
