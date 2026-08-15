use anyhow::Result;
use clap::Parser;

#[tokio::main]
async fn main() -> Result<()> {
    // Streams like `job export` piped into `head`/`jq` must terminate
    // silently on EPIPE (standard Unix CLI behavior) instead of panicking
    // in println!/writeln!. Reset SIGPIPE to its default disposition.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "jobdisco=info,warn".into()))
        .with_target(false)
        .init();
    if jobdisco::daemon::maybe_run_bootstrap().await? { return Ok(()); }
    jobdisco::cli::run(jobdisco::cli::Cli::parse()).await
}
