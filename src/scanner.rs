use crate::{
    ats::{detect_tenant, list_vendor_jobs}, browser::BrowserPool, common_crawl,
    config::RuntimeConfig, db::Db, extract::{extract_detail_job, extract_page}, http::{FetchOptions, HttpFetcher},
    model::{AtsKind, FetchMode, JobDraft, PageFetch, ScanResult, ScanSummary, Tenant, TenantDraft},
};
use anyhow::{bail, Context, Result};
use futures::{stream, StreamExt};
use std::{collections::{HashSet, VecDeque}, sync::Arc};
use tokio::sync::Semaphore;
use url::Url;

#[derive(Clone)]
pub struct Scanner {
    pub db: Db,
    pub http: HttpFetcher,
    pub browser: BrowserPool,
    pub cfg: RuntimeConfig,
}

impl Scanner {
    pub fn new(db: Db, http: HttpFetcher, browser: BrowserPool, cfg: RuntimeConfig) -> Self { Self { db, http, browser, cfg } }

    pub async fn scan_tenant(&self, tenant: Tenant) -> ScanResult {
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
                let _ = self.db.mark_scan_failure(&tenant.id, &error.to_string());
                ScanResult { tenant_id:tenant.id,ats:tenant.ats,tenant_key:tenant.tenant_key,jobs_seen:0,jobs_changed:0,newly_discovered_tenants:0,transport:"error".into(),error:Some(error.to_string()) }
            }
        }
    }

    async fn scan_tenant_inner(&self, tenant: &Tenant) -> Result<(Vec<JobDraft>,usize,String)> {
        if let Some(jobs) = list_vendor_jobs(tenant, &self.http).await? {
            return Ok((jobs,0,"vendor-api".into()));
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
        match mode {
            FetchMode::Http=>self.http_page(url).await,
            FetchMode::Browser=>self.browser_page(url,false,expand).await,
            FetchMode::Session=>self.browser_page(url,true,expand).await,
            FetchMode::Auto=>{
                let page=self.http_page(url).await?; let extraction=extract_page(&page.final_url,&page.html);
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
        self.http.record_browser_result(&page.final_url,page.status)?;
        Ok(page)
    }

    async fn generic_jobs(&self, tenant:&Tenant)->Result<(Vec<JobDraft>,usize,String)>{
        let mut queue=VecDeque::from([tenant.careers_url.clone()]); let mut seen_pages=HashSet::new(); let mut job_links=HashSet::new(); let mut jobs=Vec::new(); let mut discovered=HashSet::new(); let mut transport="http".to_string();
        while let Some(url)=queue.pop_front(){
            if seen_pages.len()>=self.cfg.max_generic_pages || !seen_pages.insert(url.clone()){continue}
            let page=self.fetch_page(&url,tenant.fetch_mode,true).await?; transport=page.transport.clone();
            let extraction=extract_page(&page.final_url,&page.html);
            for mut job in extraction.jobs { normalize_generic_job(&mut job,tenant); jobs.push(job); }
            for link in extraction.job_links { if job_links.len()<self.cfg.max_generic_jobs {job_links.insert(link);} }
            for next in extraction.next_links { if same_host(&tenant.careers_url,&next) && !seen_pages.contains(&next){queue.push_back(next);} }
            for candidate in extraction.candidate_links {
                if let Some(draft)=detect_tenant(&candidate,format!("page:{}",tenant.id)) { let key=format!("{}:{}",draft.ats,draft.tenant_key); if key!=format!("{}:{}",tenant.ats,tenant.tenant_key) && discovered.insert(key){let _=self.db.upsert_tenant(&draft)?;} }
            }
        }
        let existing=jobs.iter().map(|j|j.canonical_url.clone()).collect::<HashSet<_>>();
        let details=job_links.into_iter().filter(|u|!existing.contains(u)).take(self.cfg.max_generic_jobs).collect::<Vec<_>>();
        let scanner=self.clone(); let mode=tenant.fetch_mode; let tenant_owned=tenant.clone();
        let mut fetched=stream::iter(details.into_iter().map(move |url|{let scanner=scanner.clone();let tenant=tenant_owned.clone();async move{
            let page=scanner.fetch_page(&url,mode,false).await?; let extraction=extract_page(&page.final_url,&page.html); let mut out=extraction.jobs;
            if out.is_empty() { if let Some(job)=extract_detail_job(&page.final_url,&page.html) { out.push(job); } }
            for j in &mut out{normalize_generic_job(j,&tenant);} Ok::<_,anyhow::Error>(out)
        }})).buffer_unordered(self.cfg.per_host_concurrency.max(1));
        let mut detail_failures=0usize; let mut detail_attempts=0usize;
        while let Some(result)=fetched.next().await{detail_attempts+=1;match result{Ok(mut found)=>jobs.append(&mut found),Err(_)=>detail_failures+=1}}
        if detail_attempts>=5 && detail_failures*3>detail_attempts { bail!("generic detail crawl incomplete: {detail_failures}/{detail_attempts} detail pages failed"); }
        dedup_generic(&mut jobs);
        Ok((jobs,discovered.len(),transport))
    }

    pub async fn common_crawl(&self, selector:&str, limit_per_family:usize, bulk:bool, only:&[String])->Result<common_crawl::CommonCrawlReport>{
        common_crawl::scan(&self.db,selector,limit_per_family,bulk,&self.cfg.user_agent,only).await
    }
}

fn normalize_generic_job(job:&mut JobDraft,tenant:&Tenant){if job.company.trim().is_empty(){job.company=tenant.company_name.clone().unwrap_or_else(||tenant.tenant_key.clone())} if job.apply_url.trim().is_empty(){job.apply_url=job.canonical_url.clone()}}
fn dedup_generic(jobs:&mut Vec<JobDraft>){let mut seen=HashSet::new();jobs.retain(|j|!j.title.trim().is_empty()&&seen.insert((j.external_id.clone(),j.canonical_url.clone())))}
fn same_host(a:&str,b:&str)->bool{match(Url::parse(a),Url::parse(b)){(Ok(a),Ok(b))=>a.host_str()==b.host_str(),_=>false}}
