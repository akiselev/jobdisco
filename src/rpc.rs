use crate::{ats::detect_tenant, model::{AtsKind, FetchMode, JobQuery, JobStatus, TenantDraft}, scanner::Scanner, http::validate_public_url};
use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag="type", rename_all="snake_case")]
pub enum RpcRequest {
    Ping,
    Stats,
    TenantList { active_only: bool, limit: usize },
    TenantPut { ats: AtsKind, tenant_key: String, careers_url: String, company_name: Option<String>, company_domain: Option<String>, source: String, fetch_mode: FetchMode },
    TenantAddUrl { url: String, source: String },
    TenantImport { urls: Vec<String>, source: String },
    TenantMode { tenant: String, mode: FetchMode },
    TenantRemove { tenants: Vec<String> },
    TenantScan { tenants: Vec<String> },
    ScanDue { limit: usize },
    CommonCrawl { selector: String, limit_per_family: usize, bulk: bool, only: Vec<String> },
    JobList { query: JobQuery },
    JobGet { id: String },
    JobStatus { ids: Vec<String>, status: JobStatus },
    JobTag { ids: Vec<String>, add: Vec<String>, remove: Vec<String> },
    JobNote { id: String, note: Option<String> },
    Discover { url: String, source: String, register_generic: bool },
    Fetch { url: String, mode: FetchMode, expand: bool },
    Events { limit: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse { pub ok: bool, pub data: Option<Value>, pub error: Option<String> }
impl RpcResponse {
    pub fn success<T: Serialize>(value:T)->Result<Self>{Ok(Self{ok:true,data:Some(serde_json::to_value(value)?),error:None})}
    pub fn failure(error:impl Into<String>)->Self{Self{ok:false,data:None,error:Some(error.into())}}
}

pub async fn dispatch(scanner:&Scanner,req:RpcRequest)->Result<RpcResponse>{
    match req {
        RpcRequest::Ping=>RpcResponse::success(serde_json::json!({"pong":true,"public_only":scanner.cfg.public_only,"scheduler_enabled":scanner.cfg.scheduler_enabled,"db":scanner.db.path()})),
        RpcRequest::Stats=>RpcResponse::success(scanner.db.stats()?),
        RpcRequest::TenantList{active_only,limit}=>RpcResponse::success(scanner.db.list_tenants(active_only,limit)?),
        RpcRequest::TenantPut{ats,tenant_key,careers_url,company_name,company_domain,source,fetch_mode}=>{
            if scanner.cfg.public_only {
                validate_public_url(&url::Url::parse(&careers_url)?)?;
                check_public_mode(fetch_mode)?;
            }
            let draft=TenantDraft{ats,tenant_key,careers_url,company_name,company_domain,discovered_from:source,fetch_mode,metadata:Value::Null};
            RpcResponse::success(scanner.db.upsert_tenant(&draft)?)
        }
        RpcRequest::TenantAddUrl{url,source}=>{
            if scanner.cfg.public_only { validate_public_url(&url::Url::parse(&url)?)?; }
            let draft=detect_tenant(&url,source).context("URL does not identify a supported ATS tenant; use `discover --register-generic` for a generic careers site")?;
            RpcResponse::success(scanner.db.upsert_tenant(&draft)?)
        }
        RpcRequest::TenantImport{urls,source}=>{
            if scanner.cfg.public_only {
                for url in &urls { validate_public_url(&url::Url::parse(url)?)?; }
            }
            let drafts: Vec<TenantDraft> = urls.iter().filter_map(|url| detect_tenant(url, source.clone())).collect();
            RpcResponse::success(scanner.db.upsert_tenants(&drafts)?)
        }
        RpcRequest::TenantMode{tenant,mode}=>{
            if scanner.cfg.public_only { check_public_mode(mode)?; }
            RpcResponse::success(scanner.db.set_tenant_fetch_mode(&tenant,mode)?)
        },
        RpcRequest::TenantRemove{tenants}=>{
            let mut deleted=0usize; let mut missing=Vec::new();
            for tenant in tenants {
                match scanner.db.delete_tenant(&tenant) {
                    Ok(0)=>missing.push(tenant),
                    Ok(n)=>deleted+=n,
                    Err(e)=>missing.push(format!("{tenant}: {e}")),
                }
            }
            RpcResponse::success(serde_json::json!({"deleted":deleted,"missing":missing}))
        }
        RpcRequest::TenantScan{tenants}=>RpcResponse::success(scanner.scan_ids(&tenants).await?),
        RpcRequest::ScanDue{limit}=>RpcResponse::success(scanner.scan_due(limit).await?),
        RpcRequest::CommonCrawl{selector,limit_per_family,bulk,only}=>RpcResponse::success(scanner.common_crawl(&selector,limit_per_family,bulk,&only).await?),
        RpcRequest::JobList{query}=>RpcResponse::success(scanner.db.list_jobs(&query)?),
        RpcRequest::JobGet{id}=>RpcResponse::success(scanner.db.get_job(&id)?),
        RpcRequest::JobStatus{ids,status}=>{
            let (changed,missing)=scanner.db.set_job_status(&ids,status)?;
            RpcResponse::success(serde_json::json!({"changed":changed,"missing":missing}))
        }
        RpcRequest::JobTag{ids,add,remove}=>RpcResponse::success(serde_json::json!({"changed":scanner.db.tag_jobs(&ids,&add,&remove)?})),
        RpcRequest::JobNote{id,note}=>RpcResponse::success(serde_json::json!({"changed":scanner.db.set_job_note(&id,note.as_deref())?})),
        RpcRequest::Discover{url,source,register_generic}=>RpcResponse::success(scanner.discover_url(&url,&source,register_generic).await?),
        RpcRequest::Fetch{url,mode,expand}=>RpcResponse::success(scanner.fetch_page(&url,mode,expand).await?),
        RpcRequest::Events{limit}=>RpcResponse::success(scanner.db.events(limit)?),
    }
}

fn check_public_mode(mode: FetchMode) -> Result<()> {
    if matches!(mode, FetchMode::Browser | FetchMode::Session) {
        bail!("browser/session rendering disabled in public-only crawler");
    }
    Ok(())
}

pub async fn write_frame<W:AsyncWrite+Unpin,T:Serialize>(writer:&mut W,value:&T)->Result<()> {
    let bytes=serde_json::to_vec(value)?; if bytes.len()>MAX_FRAME{bail!("RPC frame too large: {}",bytes.len())}
    writer.write_u32(bytes.len() as u32).await?; writer.write_all(&bytes).await?; writer.flush().await?; Ok(())
}
pub async fn read_frame<R:AsyncRead+Unpin,T:DeserializeOwned>(reader:&mut R)->Result<T>{
    let len=reader.read_u32().await? as usize; if len>MAX_FRAME{bail!("RPC frame too large: {len}")}
    let mut bytes=vec![0;len]; reader.read_exact(&mut bytes).await?; Ok(serde_json::from_slice(&bytes)?)
}
