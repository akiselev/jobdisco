use crate::{browser::BrowserPool, config::{AppPaths,RuntimeConfig}, db::Db, http::HttpFetcher, rpc::{dispatch,read_frame,write_frame,RpcRequest,RpcResponse}, scanner::Scanner};
use anyhow::Result;
use daemonkit::{Bootstrap, Compatibility, Daemon, DaemonSpec, InstanceStatus, RepairOutcome, Spawn, StopOutcome};
use futures::Stream;
use std::{future::poll_fn, io};

const APP_ID:&str="com.akiselev.jobdisco.scanner";

fn daemon_handle()->Result<Daemon<daemonkit::Embedded>>{
    let app_id = if RuntimeConfig::load().public_only { "com.akiselev.jobdisco.public-scanner" } else { APP_ID };
    Ok(Daemon::embedded(DaemonSpec::new(app_id)?.compatibility(Compatibility::current_binary()),Spawn::current_exe()?)?)
}

pub async fn maybe_run_bootstrap()->Result<bool>{
    let Some(bootstrap)=Bootstrap::detect()? else{return Ok(false)};
    let paths=AppPaths::discover()?; let cfg=RuntimeConfig::load();
    let db=Db::open(&paths.db_path)?; let http=HttpFetcher::new(db.clone(),cfg.clone())?; let browser=BrowserPool::new(paths,db.clone(),cfg.browser_workers)?;
    let scanner=Scanner::new(db,http,browser,cfg.clone());
    bootstrap.run_embedded_fn(move |_context,mut incoming,mut shutdown|{
        let scanner=scanner.clone(); async move{
            let background=scanner.clone();
            let scheduler=cfg.scheduler_enabled.then(|| tokio::spawn(async move{
                let mut tick=tokio::time::interval(cfg.scheduler_tick); tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop{tick.tick().await; if let Err(error)=background.scan_due(cfg.global_concurrency).await{tracing::warn!(%error,"background scan failed");}}
            }));
            loop{
                tokio::select!{
                    item=poll_fn(|cx|Pin::new(&mut incoming).poll_next(cx))=>{
                        let Some(item)=item else{break};
                        match item{
                            Ok(mut stream)=>{let worker=scanner.clone();tokio::spawn(async move{
                                let response=match read_frame::<_,RpcRequest>(&mut stream).await{
                                    Ok(req)=>match dispatch(&worker,req).await{Ok(v)=>v,Err(e)=>RpcResponse::failure(e.to_string())},
                                    Err(e)=>RpcResponse::failure(format!("invalid request: {e}")),
                                };
                                let _=write_frame(&mut stream,&response).await;
                            });}
                            Err(error)=>tracing::warn!(%error,"daemon incoming connection failed"),
                        }
                    }
                    _=shutdown.requested()=>break,
                }
            }
            if let Some(scheduler)=scheduler { scheduler.abort(); }
            Ok::<_,io::Error>(())
        }
    }).await?;
    Ok(true)
}

pub async fn call(request:RpcRequest)->Result<RpcResponse>{
    let daemon=daemon_handle()?; let instance=daemon.ensure().await?; let mut stream=instance.connect().await?;
    write_frame(&mut stream,&request).await?; read_frame(&mut stream).await
}

pub async fn start()->Result<serde_json::Value>{
    let daemon=daemon_handle()?; let instance=daemon.ensure().await?;
    Ok(serde_json::json!({"status":"ready","generation":format!("{:?}",instance.generation()),"process_id":instance.summary().process_id}))
}
pub async fn stop()->Result<serde_json::Value>{
    let outcome=daemon_handle()?.stop().await?;
    Ok(match outcome{StopOutcome::AlreadyAbsent=>serde_json::json!({"status":"absent"}),StopOutcome::Stopped{generation,forced}=>serde_json::json!({"status":"stopped","generation":format!("{generation:?}"),"forced":forced})})
}
pub async fn restart()->Result<serde_json::Value>{
    let instance=daemon_handle()?.restart().await?; Ok(serde_json::json!({"status":"ready","generation":format!("{:?}",instance.generation()),"process_id":instance.summary().process_id}))
}
pub async fn status()->Result<serde_json::Value>{
    let status=daemon_handle()?.status().await?;
    Ok(match status{
        InstanceStatus::Absent=>serde_json::json!({"status":"absent"}),
        InstanceStatus::Starting(s)=>summary("starting",s), InstanceStatus::Ready(s)=>summary("ready",s),
        InstanceStatus::Quiescing(s)=>summary("quiescing",s), InstanceStatus::Stopping(s)=>summary("stopping",s),
        InstanceStatus::Unhealthy{record}=>serde_json::json!({"status":"unhealthy","record":record.map(|s|serde_json::json!({"generation":format!("{:?}",s.generation),"process_id":s.process_id}))}),
        _=>serde_json::json!({"status":"unknown"}),
    })
}
pub async fn repair()->Result<serde_json::Value>{
    let value=daemon_handle()?.repair().await?;
    Ok(match value{RepairOutcome::Clean=>serde_json::json!({"status":"clean"}),RepairOutcome::Busy=>serde_json::json!({"status":"busy"}),RepairOutcome::Repaired{actions}=>serde_json::json!({"status":"repaired","actions":actions.into_iter().map(|a|format!("{a:?}")).collect::<Vec<_>>()})})
}
fn summary(status:&str,s:daemonkit::InstanceSummary)->serde_json::Value{serde_json::json!({"status":status,"generation":format!("{:?}",s.generation),"process_id":s.process_id})}

pub fn unwrap_response(response:RpcResponse)->Result<serde_json::Value>{
    if response.ok{Ok(response.data.unwrap_or(serde_json::Value::Null))}else{Err(anyhow::anyhow!(response.error.unwrap_or_else(||"daemon request failed".into())))}
}
