// src/wiki/mod.rs
pub mod markdown_export;
pub mod models;
pub mod pipeline;
pub mod privacy;
pub mod provenance;
pub mod repository;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::core::entity_lock::EntityLockManager;
use crate::error::StorageError;
use crate::storage::db::StorageDb;

pub use crate::skills::types::VerificationState;
pub use models::*;

/// Конфигурация подсистемы Wiki (часть 2A: каноническое хранилище, экспорт, приватность).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WikiConfig {
    /// Каталог редактируемой Markdown-проекции (по умолчанию `data/wiki`).
    pub wiki_dir: PathBuf,
    /// Текущая версия схемы frontmatter для экспорта Markdown.
    pub frontmatter_schema_version: u32,
    /// Максимальное число попыток атомарной замены файла (при блокировке Obsidian/антивирусом).
    pub atomic_replace_max_retries: u32,
    /// Начальная задержка повтора при замене файла (мс).
    pub atomic_replace_initial_backoff_ms: u64,
    /// Максимальный размер одного импортируемого/сохраняемого источника в байтах.
    pub max_source_bytes: usize,
    /// Срок хранения удалённых данных до полного вытеснения из локальных резервных копий (дней).
    pub backup_retention_days: u32,
}

impl Default for WikiConfig {
    fn default() -> Self {
        Self {
            wiki_dir: PathBuf::from("data/wiki"),
            frontmatter_schema_version: 1,
            atomic_replace_max_retries: 5,
            atomic_replace_initial_backoff_ms: 25,
            max_source_bytes: 2 * 1024 * 1024, // 2 MiB
            backup_retention_days: 14,
        }
    }
}

/// Основной сервис детерминированной компиляции, хранения и экспорта Wiki (Этап 2A).
#[derive(Clone)]
pub struct WikiEngine {
    storage: StorageDb,
    entity_locks: EntityLockManager,
    config: Arc<WikiConfig>,
}

impl WikiEngine {
    pub fn new(storage: StorageDb, entity_locks: EntityLockManager, config: WikiConfig) -> Self {
        Self {
            storage,
            entity_locks,
            config: Arc::new(config),
        }
    }

    pub fn config(&self) -> &WikiConfig {
        &self.config
    }

    pub fn wiki_dir(&self) -> &Path {
        &self.config.wiki_dir
    }

    pub fn storage(&self) -> &StorageDb {
        &self.storage
    }

    pub fn entity_locks(&self) -> &EntityLockManager {
        &self.entity_locks
    }

    /// Выполняет детерминированный конвейер (стадии 1–3, 8–9) с поддержкой возобновления по чекпоинту.
    pub async fn run_deterministic_ingest(
        &self,
        input: DeterministicIngestInput,
        cancel_token: CancellationToken,
    ) -> Result<PipelineOutcome, StorageError> {
        pipeline::run_deterministic_pipeline(self, input, cancel_token).await
    }

    /// Обрабатывает готовые записи экспорта Markdown из `outbox` (топик `wiki.markdown_export`).
    pub async fn flush_pending_markdown_exports(
        &self,
        limit: usize,
        cancel_token: CancellationToken,
    ) -> Result<usize, StorageError> {
        pipeline::flush_markdown_outbox(self, limit, cancel_token).await
    }
}