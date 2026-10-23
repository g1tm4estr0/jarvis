// src/main.rs
use anyhow::Result;
use clap::Parser;
use jarvis::adapters::cli::{run_cli, CliArgs};

fn main() -> Result<()> {
    let args = CliArgs::parse();

    let worker_threads = jarvis::config::AppConfig::load(
        args.config.as_deref(),
        args.secrets.as_deref(),
    )
    .map(|loaded| loaded.app.limits.tokio_worker_threads)
    .unwrap_or(4);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()?;

    runtime.block_on(run_cli(args))?;
    Ok(())
}