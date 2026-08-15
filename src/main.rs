use anyhow::Result;
use clap::Parser;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "jobdisco=info,warn".into()))
        .with_target(false)
        .init();
    if jobdisco::daemon::maybe_run_bootstrap().await? { return Ok(()); }
    jobdisco::cli::run(jobdisco::cli::Cli::parse()).await
}
