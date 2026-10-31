// src/error.rs
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::telegram::TelegramError;
use crate::jobs::types::JobError;
use crate::voice::VoiceError;
use crate::web::types::WebError;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum CoreError {
    #[error("queue overloaded for priority class '{priority}' (capacity {capacity})")]
    QueueOverloaded { priority: String, capacity: usize },
    #[error("invalid request state transition: {from} -> {to}")]
    InvalidStateTransition { from: String, to: String },
    #[error("request cancelled")]
    Cancelled,
    #[error("request expired (deadline exceeded)")]
    Expired,
    #[error("cpu pool error: {0}")]
    CpuPool(String),
    #[error("resource admission rejected: {0}")]
    ResourceRejected(String),
    #[error("background task exceeded max restarts ({max_restarts}) without progress")]
    MaxRestartsExceeded { max_restarts: u32 },
    #[error("approvals subsystem unavailable until stage 5B")]
    ApprovalsUnavailable,
    #[error("llm error: {0}")]
    Llm(#[from] LlmError),
    #[error("storage error: {0}")]
    Storage(String),
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("core error: {0}")]
    Core(#[from] CoreError),
    #[error("writer queue overloaded (capacity {capacity})")]
    WriterOverloaded { capacity: usize },
    #[error("writer thread closed")]
    WriterClosed,
    #[error("migration {version} checksum mismatch: expected {expected}, found {actual}")]
    MigrationChecksumMismatch {
        version: u32,
        expected: String,
        actual: String,
    },
    #[error("required sqlite compile option missing: {0}")]
    MissingCompileOption(String),
    #[error("entity not found: {entity} ({id})")]
    NotFound { entity: &'static str, id: String },
    #[error("conflict or invariant violation: {0}")]
    Conflict(String),
}

impl From<StorageError> for CoreError {
    fn from(err: StorageError) -> Self {
        CoreError::Storage(err.to_string())
    }
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Web(#[from] WebError),
    #[error(transparent)]
    Job(#[from] JobError),
    #[error(transparent)]
    Telegram(#[from] TelegramError),
    #[error(transparent)]
    Voice(#[from] VoiceError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}