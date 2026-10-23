// src/error.rs
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML in '{path}': {source}")]
    Parse {
        path: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid configuration parameter '{field}': {reason}")]
    Validation { field: &'static str, reason: String },
    #[error("contradictory configuration: {0}")]
    Contradiction(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum LlmError {
    #[error("transport error: {0}")]
    Transport(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("timeout exceeded ({phase}): {elapsed_ms} ms")]
    Timeout { phase: String, elapsed_ms: u64 },
    #[error("operation cancelled")]
    Cancelled,
    #[error("backend unavailable: {0}")]
    BackendUnavailable(String),
    #[error("context overflow: requested={requested_tokens:?}, limit={limit_tokens:?} ({details})")]
    ContextOverflow {
        requested_tokens: Option<u32>,
        limit_tokens: Option<u32>,
        details: String,
    },
    #[error("unsupported backend capability: {0}")]
    UnsupportedCapability(String),
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}