use crate::{
    ats::{detect_tenant, list_vendor_jobs}, browser::BrowserPool, common_crawl,
    config::RuntimeConfig, db::Db, extract::{extract_detail_job, extract_page}, http::{FetchOptions, HttpFetcher, validate_public_url},
    model::{AtsKind, FetchMode, JobDraft, PageFetch, ScanResult, ScanSummary, Tenant, TenantDraft},
};
use anyhow::{bail, Context, Result};
use dashmap::DashMap;
use futures::{stream, StreamExt};
use std::{collections::{HashSet, VecDeque}, sync::Arc};
use tokio::sync::{Mutex, Semaphore};
use url::Url;

#[derive(Clone)]
pub struct Scanner {
    pub db: Db,
    pub http: HttpFetcher,
    pub browser: BrowserPool,
    pub cfg: RuntimeConfig,
    // Shared by manual RPC scans and the background scheduler.
    inflight: Arc<DashMap<String, Arc<Mutex<()>>>>,
}

impl Scanner {
    pub fn new(db: Db, http: HttpFetcher, browser: BrowserPool, cfg: RuntimeConfig) -> Self { Self { db, http, browser, cfg, inflight: Arc::new(DashMap::new()) } }

    pub async fn scan_tenant(&self, tenant: Tenant) -> ScanResult {
        // Prevent overlapping snapshots of the same tenant (manual vs scheduled).
        let lock = self.inflight.entry(tenant.id.clone()).or_insert_with(|| Arc::new(Mutex::new(()))).clone();
        let Ok(_guard) = lock.try_lock() else {
            return ScanResult { tenant_id:tenant.id,ats:tenant.ats,tenant_key:tenant.tenant_key,jobs_seen:0,jobs_changed:0,newly_discovered_tenants:0,transport:"busy".into(),error:Some("tenant scan already in progress".into()) };
        };
        match self.scan_tenant_inner(&tenant).await {
            Ok((jobs, discovered, transport)) => {
                let inferred_name = jobs.iter().map(|j| j.company.trim()).find(|name| !name.is_empty() && *name != tenant.tenant_key.as_str()).map(ToOwned::to_owned);
                let _ = self.db.enrich_tenant(&tenant.id, inferred_name.as_deref(), None);
                match self.db.replace_tenant_jobs(&tenant, &jobs).and_then(|changed| {
                    self.db.mark_scan_success(&tenant.id, jobs.len(), self.cfg.scan_interval)?;
                    Ok(changed)
                }) {
                    Ok(changed) => ScanResult { tenant_id:tenant.id,ats:tenant.ats,tenant_key:tenant.tenant_key,jobs_seen:jobs.len(),jobs_changed:changed,newly_discovered_tenants:discovered,transport,error:None },
                    Err(e) => ScanResult { tenant_id:tenant.id,ats:tenant.ats,tenant_key:tenant.tenant_key,jobs_seen:0,jobs_changed:0,newly_discovered_tenants:0,transport:"db".into(),error:Some(e.to_string()) },
                }
            }
            Err(error) => {
                let diagnostic = format!("{error:#}");
                let _ = self.db.mark_scan_failure(&tenant.id, &diagnostic);
                ScanResult { tenant_id:tenant.id,ats:tenant.ats,tenant_key:tenant.tenant_key,jobs_seen:0,jobs_changed:0,newly_discovered_tenants:0,transport:"error".into(),error:Some(diagnostic) }
            }
        }
    }

    async fn scan_tenant_inner(&self, tenant: &Tenant) -> Result<(Vec<JobDraft>,usize,String)> {
        if let Some(jobs) = crate::dayforce_details::scan_known_detail(&tenant.careers_url,&self.http).await? {
            return Ok((jobs,0,"public-detail".into()));
        }
        if crate::dayforce_details::is_surface(&tenant.careers_url) {
            bail!("Dayforce listing search denied; only independently discovered public posting details are supported");
        }
        if let Some(key) = crate::paycom::paycom_board_key(&tenant.careers_url) {
            bail!("Paycom board {key}: public listing endpoint excluded by robots; manual prospect verification only");
        }
        if crate::paycom::is_paycom_surface(&tenant.careers_url) {
            bail!("Paycom listing/detail is not an authoritative active snapshot; manual prospect verification only");
        }
        if let Some(jobs) = list_vendor_jobs(tenant, &self.http).await? {
            return Ok((jobs,0,"vendor-api".into()));
        }
        if let Some(jobs) = crate::public_boards::scan(
            tenant, &self.http, self.cfg.max_generic_jobs, self.cfg.max_generic_pages
        ).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        if let Some(jobs) = crate::board_recipes::scan(tenant,&self.http,self.cfg.max_generic_jobs).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        if let Some(jobs) = crate::neogov::scan(tenant,&self.http,self.cfg.max_generic_jobs,self.cfg.max_generic_pages).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        if let Some(jobs) = crate::jobaps::scan(tenant,&self.http,self.cfg.max_generic_jobs).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        if let Some(jobs) = crate::talentbrew::scan(tenant,&self.http,self.cfg.max_generic_jobs,self.cfg.max_generic_pages).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        if let Some(jobs) = crate::pageup::scan(tenant,&self.http,self.cfg.max_generic_jobs,self.cfg.max_generic_pages).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        if let Some(jobs) = crate::platform_boards::scan(tenant,&self.http,self.cfg.max_generic_jobs).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        if let Some(jobs) = crate::edjoin::scan(tenant,&self.http,self.cfg.max_generic_jobs,self.cfg.max_generic_pages).await? {
            return Ok((jobs,0,"public-html".into()));
        }
        use crate::local_boards;
        let source = tenant.careers_url.trim_end_matches('/');
        if matches!(source, local_boards::ARROW | local_boards::LUX) {
            let board=self.http_page(&tenant.careers_url).await?;
            let mut jobs=Vec::new();
            for url in local_boards::links(source,&board.html,self.cfg.max_generic_jobs)? {
                let page=self.http_page(&url).await?;
                jobs.push(local_boards::detail(source,&url,&page.html)?);
            }
            return Ok((jobs,0,"http".into()));
        }
        if tenant.careers_url.starts_with("https://ats.rippling.com/") {
            let board = self.http_page(&tenant.careers_url).await?;
            let links = crate::rippling::links(&tenant.careers_url, &board.html, self.cfg.max_generic_jobs.min(20))?;
            let mut jobs = Vec::new();
            for link in links {
                let page = self.http_page(&link).await?;
                jobs.push(crate::rippling::detail(&link, &page.html)?);
            }
            return Ok((jobs, 0, "http".into()));
        }
        self.generic_jobs(tenant).await
    }

    pub async fn scan_due(&self, limit: usize) -> Result<ScanSummary> {
        let tenants = self.db.due_tenants(limit.max(1))?;
        self.scan_many(tenants).await
    }

    pub async fn scan_ids(&self, ids: &[String]) -> Result<ScanSummary> {
        let mut tenants=Vec::new();
        for id in ids { if let Some(t)=self.db.get_tenant(id)? { tenants.push(t); } }
        self.scan_many(tenants).await
    }

    async fn scan_many(&self, tenants: Vec<Tenant>) -> Result<ScanSummary> {
        let sem=Arc::new(Semaphore::new(self.cfg.global_concurrency.min(32).max(1)));
        let results=stream::iter(tenants.into_iter().map(|tenant|{
            let scanner=self.clone(); let sem=sem.clone(); async move { let _permit=sem.acquire_owned().await.expect("semaphore"); scanner.scan_tenant(tenant).await }
        })).buffer_unordered(self.cfg.global_concurrency.min(32).max(1)).collect::<Vec<_>>().await;
        let mut summary=ScanSummary::default(); summary.attempted=results.len();
        for r in results { if r.error.is_some(){summary.failed+=1}else{summary.succeeded+=1}; summary.jobs_seen+=r.jobs_seen; summary.jobs_changed+=r.jobs_changed; summary.tenants_discovered+=r.newly_discovered_tenants; summary.results.push(r); }
        Ok(summary)
    }

    pub async fn discover_url(&self, url: &str, source: &str, register_generic: bool) -> Result<Vec<Tenant>> {
        if self.cfg.public_only { validate_public_url(&Url::parse(url)?)?; }
        let mut tenants=Vec::new(); let mut keys=HashSet::new();
        if let Some(draft)=detect_tenant(url,source.to_string()) { let t=self.db.upsert_tenant(&draft)?; keys.insert(format!("{}:{}",t.ats,t.tenant_key)); tenants.push(t); }
        let page=self.fetch_page(url,FetchMode::Auto,false).await?;
        let extraction=extract_page(&page.final_url,&page.html);
        let source_host=Url::parse(&page.final_url).ok().and_then(|u|u.host_str().map(|h|h.to_ascii_lowercase()));
        for candidate in extraction.candidate_links {
            if let Some(mut draft)=detect_tenant(&candidate,source.to_string()) {
                if let (Some(source_host),Ok(candidate_url))=(source_host.as_ref(),Url::parse(&candidate)) {
                    if candidate_url.host_str().is_some_and(|h|!h.eq_ignore_ascii_case(source_host)) { draft.company_domain=Some(source_host.clone()); }
                }
                let t=self.db.upsert_tenant(&draft)?; let key=format!("{}:{}",t.ats,t.tenant_key); if keys.insert(key){tenants.push(t);}
            }
        }
        if tenants.is_empty() && register_generic {
            let parsed=Url::parse(url)?; let host=parsed.host_str().context("URL has no host")?.to_ascii_lowercase();
            let draft=TenantDraft{ats:AtsKind::Generic,tenant_key:host.clone(),careers_url:url.to_string(),company_domain:Some(host),company_name:None,discovered_from:source.into(),fetch_mode:FetchMode::Auto,metadata:serde_json::json!({})};
            tenants.push(self.db.upsert_tenant(&draft)?);
        }
        Ok(tenants)
    }

    pub async fn fetch_page(&self, url:&str, mode:FetchMode, expand:bool)->Result<PageFetch>{
        if self.cfg.public_only && matches!(mode, FetchMode::Browser|FetchMode::Session) {
            bail!("browser/session rendering disabled in public-only crawler");
        }
        match mode {
            FetchMode::Http=>self.http_page(url).await,
            FetchMode::Browser=>self.browser_page(url,false,expand).await,
            FetchMode::Session=>self.browser_page(url,true,expand).await,
            FetchMode::Auto=>{
                let page=self.http_page(url).await?; let extraction=extract_page(&page.final_url,&page.html);
                if extraction.needs_browser && self.cfg.public_only { bail!("JavaScript rendering required; public-only crawler permits HTTP only"); }
                if extraction.needs_browser { self.browser_page(url,false,expand).await.with_context(||format!("{url} needs a browser-rendered page; run `jobdisco browser setup` or set tenant mode=session")) } else { Ok(page) }
            }
        }
    }

    async fn http_page(&self,url:&str)->Result<PageFetch>{
        let r=self.http.get_text(url,FetchOptions::html()).await?;
        Ok(PageFetch{requested_url:url.into(),final_url:r.final_url,status:Some(r.status),title:None,html:r.body,transport:"http".into()})
    }

    async fn browser_page(&self,url:&str,session:bool,expand:bool)->Result<PageFetch>{
        let _lease=self.http.acquire_browser(url,true).await?;
        let page=self.browser.fetch(url,session,expand).await?;
        self.http.record_browser_result(&page.final_url,page.status,&page.html)?;
        Ok(page)
    }

    async fn generic_jobs(&self, tenant:&Tenant)->Result<(Vec<JobDraft>,usize,String)>{
        let mut queue=VecDeque::from([tenant.careers_url.clone()]); let mut seen_pages=HashSet::new(); let mut job_links=HashSet::new(); let mut jobs=Vec::new(); let mut discovered=HashSet::new(); let mut transport="http".to_string();
        while let Some(url)=queue.pop_front(){
            if seen_pages.contains(&url) { continue; }
            if seen_pages.len() >= self.cfg.max_generic_pages {
                bail!("generic listing crawl incomplete: page limit reached before pagination finished");
            }
            seen_pages.insert(url.clone());
            let page=self.fetch_page(&url,tenant.fetch_mode,true).await?; transport=page.transport.clone();
            if !page.status.is_some_and(|status| (200..300).contains(&status)) {
                bail!("generic listing returned no successful response: {}", page.final_url);
            }
            let extraction=extract_page(&page.final_url,&page.html);
            for mut job in extraction.jobs { normalize_generic_job(&mut job,tenant); jobs.push(job); }
            let jazz=Url::parse(&tenant.careers_url)?.host_str().is_some_and(|h|h.ends_with(".applytojob.com"));
            let links=if jazz {
                extraction.candidate_links.iter().filter(|url| Url::parse(url).is_ok_and(|u| {
                    let parts=u.path().trim_matches('/').split('/').collect::<Vec<_>>();
                    parts.len()==3 && parts[0]=="apply" && !parts[1].is_empty() && !parts[2].is_empty()
                })).cloned().collect()
            } else { extraction.job_links };
            for link in links {
                // External ATS links are registered as separate tenants below.
                // Do not follow arbitrary off-origin links in a generic crawl.
                if !same_host(&tenant.careers_url, &link) { continue; }
                if !job_links.contains(&link) && job_links.len() >= self.cfg.max_generic_jobs {
                    bail!("generic listing crawl incomplete: job limit reached");
                }
                job_links.insert(link);
            }
            for next in extraction.next_links { if same_host(&tenant.careers_url,&next) && !seen_pages.contains(&next){queue.push_back(next);} }
            // Guarded boards must not silently enroll unrelated tenants from navigation.
            if self.cfg.public_only { continue; }
            for candidate in extraction.candidate_links {
                if let Some(draft)=detect_tenant(&candidate,format!("page:{}",tenant.id)) { let key=format!("{}:{}",draft.ats,draft.tenant_key); if key!=format!("{}:{}",tenant.ats,tenant.tenant_key) && discovered.insert(key){let _=self.db.upsert_tenant(&draft)?;} }
            }
        }
        let existing=jobs.iter().map(|j|j.canonical_url.clone()).collect::<HashSet<_>>();
        let details=job_links.into_iter().filter(|u|!existing.contains(u)).take(self.cfg.max_generic_jobs).collect::<Vec<_>>();
        let scanner=self.clone(); let mode=tenant.fetch_mode; let tenant_owned=tenant.clone();
        let mut fetched=stream::iter(details.into_iter().map(move |url|{let scanner=scanner.clone();let tenant=tenant_owned.clone();async move{
            let page=scanner.fetch_page(&url,mode,false).await?;
            if !page.status.is_some_and(|status| (200..300).contains(&status)) {
                bail!("generic detail returned no successful response: {}", page.final_url);
            }
            let extraction=extract_page(&page.final_url,&page.html);
            if extraction.explicitly_closed { return Ok::<Vec<JobDraft>,anyhow::Error>(Vec::new()); }
            let mut out=extraction.jobs;
            if out.is_empty() && Url::parse(&url)?.host_str().is_some_and(|h|h.ends_with(".applytojob.com")) {
                out.push(crate::local_boards::jazz_detail(&url,&page.html)?);
            }
            if out.is_empty() && !scanner.cfg.public_only { if let Some(job)=extract_detail_job(&page.final_url,&page.html) { out.push(job); } }
            if out.is_empty() { bail!("generic detail did not yield a job: {}", page.final_url); }
            for j in &mut out{normalize_generic_job(j,&tenant);} Ok::<_,anyhow::Error>(out)
        }})).buffer_unordered(self.cfg.per_host_concurrency.max(1));
        let mut detail_failures=0usize; let mut detail_attempts=0usize;
        while let Some(result)=fetched.next().await{detail_attempts+=1;match result{Ok(mut found)=>jobs.append(&mut found),Err(_)=>detail_failures+=1}}
        if self.cfg.public_only && jobs.iter().any(|j| j.title.trim().is_empty()
            || j.description.split_whitespace().count()<20
            || !Url::parse(&j.canonical_url).is_ok_and(|u| validate_public_url(&u).is_ok())
            || !Url::parse(&j.apply_url).is_ok_and(|u| validate_public_url(&u).is_ok())) {
            bail!("incomplete public JobPosting data; previous snapshot retained");
        }
        dedup_generic(&mut jobs);
        ensure_generic_snapshot(detail_attempts, detail_failures, jobs.len(), self.cfg.max_generic_jobs)?;
        Ok((jobs,discovered.len(),transport))
    }

    pub async fn common_crawl(&self, selector:&str, limit_per_family:usize, bulk:bool, only:&[String])->Result<common_crawl::CommonCrawlReport>{
        if self.cfg.public_only { bail!("Common Crawl bulk discovery disabled in public-only crawler; import reviewed ATS URLs instead"); }
        common_crawl::scan(&self.db,selector,limit_per_family,bulk,&self.cfg.user_agent,only).await
    }
}

fn normalize_generic_job(job:&mut JobDraft,tenant:&Tenant){if job.company.trim().is_empty(){job.company=tenant.company_name.clone().unwrap_or_else(||tenant.tenant_key.clone())} if job.apply_url.trim().is_empty(){job.apply_url=job.canonical_url.clone()}}
fn dedup_generic(jobs:&mut Vec<JobDraft>){let mut seen=HashSet::new();jobs.retain(|j|!j.title.trim().is_empty()&&seen.insert((j.external_id.clone(),j.canonical_url.clone())))}
fn same_host(a:&str,b:&str)->bool{match(Url::parse(a),Url::parse(b)){(Ok(a),Ok(b))=>a.host_str()==b.host_str(),_=>false}}

// Generic extraction is heuristic: a zero result is not evidence of no vacancies.
fn ensure_generic_snapshot(attempts: usize, failures: usize, jobs: usize, max_jobs: usize) -> Result<()> {
    if failures > 0 {
        bail!("generic detail crawl incomplete: {failures}/{attempts} detail pages failed");
    }
    if jobs == 0 {
        bail!("generic crawl found no verifiable postings; cannot establish an authoritative empty board");
    }
    if jobs > max_jobs {
        bail!("generic listing crawl incomplete: job limit exceeded");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ensure_generic_snapshot;

    #[test]
    fn incomplete_generic_cannot_deactivate_previous_jobs() {
        assert!(ensure_generic_snapshot(1, 1, 0, 10).is_err());
        assert!(ensure_generic_snapshot(2, 1, 1, 10).is_err());
        assert!(ensure_generic_snapshot(0, 0, 0, 10).is_err());
        assert!(ensure_generic_snapshot(3, 0, 11, 10).is_err());
        assert!(ensure_generic_snapshot(3, 0, 3, 10).is_ok());
    }
}
