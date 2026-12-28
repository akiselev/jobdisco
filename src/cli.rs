use crate::{browser::BrowserPool, config::{AppPaths,RuntimeConfig}, daemon, db::Db, model::{AtsKind,FetchMode,Job,JobQuery,JobStatus,Tenant}, rpc::RpcRequest};
use anyhow::{Context, Result};
use clap::{Args,Parser,Subcommand};
use std::{io::Read,path::PathBuf};

#[derive(Parser,Debug)]
#[command(name="jobdisco",version,about="Local-first job tenant discovery and scraping corpus")]
pub struct Cli {
    #[arg(long,global=true,help="Emit machine-readable JSON for command results")]
    pub json: bool,
    #[command(subcommand)] pub command: Command,
}

#[derive(Subcommand,Debug)]
pub enum Command {
    Daemon { #[command(subcommand)] command: DaemonCommand },
    Tenant { #[command(subcommand)] command: TenantCommand },
    Job { #[command(subcommand)] command: JobCommand },
    Scan { #[command(subcommand)] command: ScanCommand },
    Browser { #[command(subcommand)] command: BrowserCommand },
    Discover(DiscoverArgs),
    Fetch(FetchArgs),
    Stats,
    Events { #[arg(long,default_value_t=100)] limit:usize },
    Paths,
}

#[derive(Subcommand,Debug)]
pub enum DaemonCommand { Start, Stop, Restart, Status, Repair, Ping }

#[derive(Subcommand,Debug)]
pub enum TenantCommand {
    List { #[arg(long)] all:bool, #[arg(long,default_value_t=5000)] limit:usize },
    AddUrl { url:String, #[arg(long,default_value="manual")] source:String },
    Put { #[arg(long)] ats:AtsKind, #[arg(long)] key:String, #[arg(long)] url:String, #[arg(long)] company:Option<String>, #[arg(long)] domain:Option<String>, #[arg(long,default_value="manual")] source:String, #[arg(long,value_enum,default_value_t=FetchMode::Auto)] mode:FetchMode },
    Import { file:String, #[arg(long,default_value="import")] source:String },
    Mode { tenant:String, #[arg(value_enum)] mode:FetchMode },
    Scan { tenants:Vec<String> },
    Rm { #[arg(required=true)] tenants:Vec<String> },
}

#[derive(Subcommand,Debug)]
pub enum JobCommand {
    List(JobListArgs),
    Get { id:String },
    Status { #[arg(value_enum)] status:JobStatus, #[arg(required=true)] ids:Vec<String> },
    Tag { #[arg(required=true)] ids:Vec<String>, #[arg(long)] add:Vec<String>, #[arg(long)] remove:Vec<String> },
    Note { id:String, #[arg(long,conflicts_with="clear")] text:Option<String>, #[arg(long)] clear:bool },
    Export(JobListArgs),
}

#[derive(Args,Debug,Clone)]
pub struct JobListArgs {
    #[arg(long)] pub tenant:Option<String>,
    #[arg(long,value_enum)] pub status:Option<JobStatus>,
    #[arg(long,help="Include inactive/removed postings")] pub all:bool,
    #[arg(long)] pub query:Option<String>,
    #[arg(long,help="Match a canonical or apply URL exactly")] pub url:Option<String>,
    #[arg(long,default_value_t=500)] pub limit:usize,
    #[arg(long,default_value_t=0)] pub offset:usize,
    #[arg(long, help="Page size used internally when paginating large lists/exports", default_value_t=1000)] pub page_size:usize,
}

#[derive(Subcommand,Debug)]
pub enum ScanCommand {
    Due { #[arg(long,default_value_t=32)] limit:usize },
    Tenant { #[arg(required=true)] tenants:Vec<String> },
    CommonCrawl {
        #[arg(long,default_value="latest")] crawl:String,
        #[arg(long,default_value_t=200_000)] limit_per_family:usize,
        #[arg(long,help="Use CDX instead of ccdl's columnar Parquet backend")] cdx:bool,
        #[arg(long,value_delimiter=',')] only:Vec<String>,
    },
}

#[derive(Subcommand,Debug)]
pub enum BrowserCommand {
    Setup,
    Launch { #[arg(long,default_value_t=9222)] port:u16, #[arg(long)] executable:Option<PathBuf> },
    Use { endpoint:String },
    Status,
}

#[derive(Args,Debug)]
pub struct DiscoverArgs { pub url:String, #[arg(long,default_value="web")] pub source:String, #[arg(long)] pub register_generic:bool }
#[derive(Args,Debug)]
pub struct FetchArgs { pub url:String, #[arg(long,value_enum,default_value_t=FetchMode::Auto)] pub mode:FetchMode, #[arg(long)] pub expand:bool, #[arg(long)] pub body:bool }

pub async fn run(cli:Cli)->Result<()> {
    match cli.command {
        Command::Daemon{command}=>{
            let value=match command{DaemonCommand::Start=>daemon::start().await?,DaemonCommand::Stop=>daemon::stop().await?,DaemonCommand::Restart=>daemon::restart().await?,DaemonCommand::Status=>daemon::status().await?,DaemonCommand::Repair=>daemon::repair().await?,DaemonCommand::Ping=>daemon::unwrap_response(daemon::call(RpcRequest::Ping).await?)?};
            print_value(&value,cli.json); Ok(())
        }
        Command::Browser{command}=>run_browser(command,cli.json).await,
        Command::Paths=>{
            let p=AppPaths::discover()?; let value=serde_json::json!({"data_dir":p.data_dir,"cache_dir":p.cache_dir,"config_dir":p.config_dir,"db":p.db_path,"browser_runtime":p.browser_runtime_dir,"chrome_profile":p.chrome_profile_dir}); print_value(&value,cli.json);Ok(())
        }
        Command::Tenant{command}=>run_tenant(command,cli.json).await,
        Command::Job{command}=>run_job(command,cli.json).await,
        Command::Scan{command}=>run_scan(command,cli.json).await,
        Command::Discover(args)=>rpc_print(RpcRequest::Discover{url:args.url,source:args.source,register_generic:args.register_generic},cli.json).await,
        Command::Fetch(args)=>{
            let value=daemon::unwrap_response(daemon::call(RpcRequest::Fetch{url:args.url,mode:args.mode,expand:args.expand}).await?)?;
            if args.body { let html=value.get("html").and_then(|v|v.as_str()).unwrap_or(""); print!("{html}"); }
            else if cli.json { print_value(&value,true); }
            else { println!("{} {} {} bytes via {}",value.get("status").and_then(|v|v.as_u64()).map(|v|v.to_string()).unwrap_or_else(||"-".into()),value.get("final_url").and_then(|v|v.as_str()).unwrap_or(""),value.get("html").and_then(|v|v.as_str()).map(str::len).unwrap_or(0),value.get("transport").and_then(|v|v.as_str()).unwrap_or("?")); }
            Ok(())
        }
        Command::Stats=>rpc_print(RpcRequest::Stats,cli.json).await,
        Command::Events{limit}=>rpc_print(RpcRequest::Events{limit},cli.json).await,
    }
}

async fn run_tenant(command:TenantCommand,json:bool)->Result<()> {
    match command {
        TenantCommand::List{all,limit}=>{
            let value=rpc(RpcRequest::TenantList{active_only:!all,limit}).await?;
            if json{print_value(&value,true)}else{print_tenants(&value)?} Ok(())
        }
        TenantCommand::AddUrl{url,source}=>rpc_print(RpcRequest::TenantAddUrl{url,source},json).await,
        TenantCommand::Put{ats,key,url,company,domain,source,mode}=>rpc_print(RpcRequest::TenantPut{ats,tenant_key:key,careers_url:url,company_name:company,company_domain:domain,source,fetch_mode:mode},json).await,
        TenantCommand::Import{file,source}=>{
            let text=read_input(&file)?; let urls=text.lines().map(str::trim).filter(|l|l.starts_with("http://")||l.starts_with("https://")).map(ToOwned::to_owned).collect();
            rpc_print(RpcRequest::TenantImport{urls,source},json).await
        }
        TenantCommand::Mode{tenant,mode}=>rpc_print(RpcRequest::TenantMode{tenant,mode},json).await,
        TenantCommand::Scan{tenants}=>rpc_print(RpcRequest::TenantScan{tenants},json).await,
        TenantCommand::Rm{tenants}=>rpc_print(RpcRequest::TenantRemove{tenants},json).await
    }
}

async fn run_job(command:JobCommand,json:bool)->Result<()> {
    match command {
        // List and Export stream page-by-page so memory stays bounded to one RPC page
        // regardless of corpus size (no full-corpus Vec is ever materialized).
        JobCommand::List(args)=>{
            let mut all=Vec::new();
            stream_job_pages(&args, |page| {
                let arr=page.as_array().context("job list is not an array")?;
                all.extend(arr.iter().cloned());
                Ok(())
            }).await?;
            let value=serde_json::Value::Array(all);
            if json{print_value(&value,true)}else{print_jobs(&value)?} Ok(())
        }
        JobCommand::Export(args)=>{
            let mut out=std::io::BufWriter::new(std::io::stdout());
            use std::io::Write;
            stream_job_pages(&args, |page| {
                let arr=page.as_array().context("job list is not an array")?;
                for item in arr {
                    if let Err(e)=writeln!(out,"{}",serde_json::to_string(item)?){ if e.kind()==std::io::ErrorKind::BrokenPipe{return Ok(());} return Err(e.into()); }
                }
                out.flush()?;
                Ok(())
            }).await?;
            Ok(())
        }
        JobCommand::Get{id}=>rpc_print(RpcRequest::JobGet{id},json).await,
        JobCommand::Status{status,ids}=>rpc_print(RpcRequest::JobStatus{ids,status},json).await,
        JobCommand::Tag{ids,add,remove}=>rpc_print(RpcRequest::JobTag{ids,add,remove},json).await,
        JobCommand::Note{id,text,clear}=>rpc_print(RpcRequest::JobNote{id,note:if clear{None}else{text}},json).await,
    }
}

async fn run_scan(command:ScanCommand,json:bool)->Result<()> {
    match command {
        ScanCommand::Due{limit}=>rpc_print(RpcRequest::ScanDue{limit},json).await,
        ScanCommand::Tenant{tenants}=>rpc_print(RpcRequest::TenantScan{tenants},json).await,
        ScanCommand::CommonCrawl{crawl,limit_per_family,cdx,only}=>rpc_print(RpcRequest::CommonCrawl{selector:crawl,limit_per_family,bulk:!cdx,only},json).await,
    }
}

async fn run_browser(command:BrowserCommand,json:bool)->Result<()> {
    let cfg=RuntimeConfig::load();
    if cfg.public_only { anyhow::bail!("browser/session commands disabled in public-only crawler"); }
    let paths=AppPaths::discover()?;let db=Db::open(&paths.db_path)?;let pool=BrowserPool::new(paths,db,cfg.browser_workers)?;
    let value=match command{
        BrowserCommand::Setup=>{pool.setup().await?;serde_json::json!({"ready":true})},
        BrowserCommand::Launch{port,executable}=>pool.launch_chrome(port,executable.as_deref()).await?,
        BrowserCommand::Use{endpoint}=>{pool.set_cdp_url(&endpoint)?;serde_json::json!({"endpoint":endpoint})},
        BrowserCommand::Status=>{let mut v=pool.cdp_status().await?;if let Some(o)=v.as_object_mut(){o.insert("endpoint".into(),pool.cdp_url()?.into());o.insert("playwright_runtime_ready".into(),pool.runtime_ready().into());}v},
    };print_value(&value,json);Ok(())
}

/// Fetch a job listing in bounded RPC pages (avoids the daemon's per-frame size cap).
/// Advances page-to-page with a keyset cursor on `(last_seen_at DESC, id DESC)` so each
/// page is an index seek rather than a full re-sort. `offset` is honored only as an
/// initial skip on the first page. Stops after `limit` rows or a short page.
/// Stream a job listing in bounded RPC pages, invoking `f` with each page as it arrives.
/// One page is held in memory at a time; the page is dropped before the next fetch, so a
/// full-corpus export/list never materializes the whole dataset at once.
///
/// Keyset cursor pagination on `(last_seen_at DESC, id DESC)` keeps each page an index
/// seek rather than a full re-sort. `offset` is honored only as the initial skip on the
/// first page. Stops after `limit` rows or a short page.
async fn stream_job_pages<F>(args:&JobListArgs, mut f:F)->Result<()>
where F: FnMut(&serde_json::Value)->Result<()>{
    let mut fetched=0usize; let page_size=args.page_size.max(1).min(100_000);
    let mut cursor_last_seen:Option<String>=None; let mut cursor_id:Option<String>=None;
    loop {
        let remaining=args.limit.saturating_sub(fetched);
        if remaining==0{break;}
        let this_page=remaining.min(page_size);
        // First page starts at `offset`; afterwards we seek by keyset cursor.
        let use_cursor=cursor_id.is_some();
        let q=JobQuery{
            tenant:args.tenant.clone(),status:args.status,active:if args.all{None}else{Some(true)},
            text:args.query.clone(),url:args.url.clone(),
            limit:this_page,offset:if use_cursor{0}else{args.offset+fetched},
            before_last_seen_at:cursor_last_seen.clone(),before_id:cursor_id.clone(),
        };
        let page=rpc(RpcRequest::JobList{query:q}).await?;
        let arr=page.as_array().context("job list is not an array")?;
        let n=arr.len();
        // Capture the next cursor from the last row before dropping this page.
        let last_cursor=arr.last().and_then(|v|v.as_object()).and_then(|last|{
            last.get("id").and_then(|v|v.as_str()).map(str::to_string)
                .zip(last.get("last_seen_at").and_then(|v|v.as_str()).map(str::to_string))
        });
        f(&page)?;
        fetched+=n;
        // A short page means we've hit the end of the matching rows.
        if n<this_page{break;}
        if let Some((id,ls))=last_cursor { cursor_id=Some(id); cursor_last_seen=Some(ls); }
        // If rows lack the cursor columns, rewind to pure-OFFSET progression to avoid an infinite loop.
        if use_cursor && cursor_id.is_none(){
            cursor_last_seen=None; cursor_id=None; fetched=0;
        }
    }
    Ok(())
}
async fn rpc(request:RpcRequest)->Result<serde_json::Value>{daemon::unwrap_response(daemon::call(request).await?)}
async fn rpc_print(request:RpcRequest,json:bool)->Result<()>{let value=rpc(request).await?;print_value(&value,json);Ok(())}
fn print_value(value:&serde_json::Value,_json:bool){println!("{}",serde_json::to_string_pretty(value).unwrap_or_else(|_|value.to_string()));}
fn read_input(file:&str)->Result<String>{if file=="-"{let mut s=String::new();std::io::stdin().read_to_string(&mut s)?;Ok(s)}else{Ok(std::fs::read_to_string(file).with_context(||format!("read {file}"))?)}}
fn print_tenants(value:&serde_json::Value)->Result<()> {let rows:Vec<Tenant>=serde_json::from_value(value.clone())?;println!("{:<18} {:<16} {:<32} {:>6} {:<8} {}","ATS","TENANT","ID","JOBS","MODE","CAREERS URL");for t in rows{println!("{:<18} {:<16} {:<32} {:>6} {:<8} {}",t.ats.to_string(),truncate(&t.tenant_key,16),truncate(&t.id,32),t.active_job_count,t.fetch_mode.to_string(),t.careers_url);}Ok(())}
fn print_jobs(value:&serde_json::Value)->Result<()> {let rows:Vec<Job>=serde_json::from_value(value.clone())?;println!("{:<13} {:<24} {:<44} {:<15} {}","STATUS","COMPANY","TITLE","ID","URL");for j in rows{println!("{:<13} {:<24} {:<44} {:<15} {}",j.status.to_string(),truncate(&j.company,24),truncate(&j.title,44),truncate(&j.id,15),j.canonical_url);}Ok(())}
fn truncate(s:&str,n:usize)->String{let mut out=s.chars().take(n).collect::<String>();if s.chars().count()>n&&n>1{out.pop();out.push('…');}out}
