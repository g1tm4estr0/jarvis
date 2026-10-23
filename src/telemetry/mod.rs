// src/telemetry/mod.rs
pub mod metrics;
pub mod trace;

use std::fs;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;
use crate::config::TelemetryConfig;
use crate::error::AppError;

pub struct TelemetryGuard {
    pub _file_guard: Option<WorkerGuard>,
}

pub fn init_telemetry(cfg: &TelemetryConfig) -> Result<TelemetryGuard, AppError> {
    fs::create_dir_all(&cfg.log_dir)?;

    let file_appender = tracing_appender::rolling::daily(&cfg.log_dir, "jarvis.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(cfg.log_level.as_str()));

    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(true)
        .with_ansi(true);

    let file_layer = tracing_subscriber::fmt::layer()
        .json()
        .with_writer(non_blocking)
        .with_target(true);

    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    Ok(TelemetryGuard {
        _file_guard: Some(guard),
    })
}