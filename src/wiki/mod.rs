// src/wiki/mod.rs
pub mod llm_extract;
pub mod markdown_export;
pub mod markdown_import;
pub mod models;
pub mod pipeline;
pub mod privacy;
pub mod provenance;
pub mod repository;
pub mod retriever;
pub mod semantic;
pub mod stemmer;
pub mod summaries;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::core::entity_lock::EntityLockManager;
use crate::error::StorageError;
use crate::llm::scheduler::LlmScheduler;
use crate::storage::db::StorageDb;

pub use crate::skills::types::VerificationState;
pub use models::*;
pub use retriever::{
    ContextCandidates, ContextItem, ContextProvenance, FtsColumnWeights, IndexLagStatus,
    RetrievalConfig, SelectionReason, WikiRetriever,
};
pub use semantic::{
    QueryEmbeddingCache, QueryEmbeddingCacheKey, SemanticDocumentInput, SemanticHit, SemanticIndex,
    SemanticIndexVersion,
};
pub use stemmer::{
    NormalizedTextOutput, NormalizedToken, ProtectedSegmentKind, RussianNormalizer,
    NORMALIZER_VERSION,
};

/// Конфигурация подсистемы Wiki (части 2A, 2B и 3).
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
    /// Максимальный размер одного фрагмента для LLM-извлечения в символах (~1500 токенов).
    #[serde(default = "default_max_fragment_chars")]
    pub max_fragment_chars: usize,
    /// Лимит выходных токенов для одного фонового LLM-шага Wiki (п. 8).
    #[serde(default = "default_bg_llm_output_budget_tokens")]
    pub bg_llm_output_budget_tokens: u32,
    /// Фиксированный seed для воспроизводимости фоновых LLM-шагов Wiki.
    #[serde(default = "default_bg_llm_seed")]
    pub bg_llm_seed: u64,
    /// Окно дебаунса для сигналов file watcher при импорте Markdown (мс).
    #[serde(default = "default_watcher_debounce_ms")]
    pub watcher_debounce_ms: u64,
}

fn default_max_fragment_chars() -> usize {
    4500
}

fn default_bg_llm_output_budget_tokens() -> u32 {
    768
}

fn default_bg_llm_seed() -> u64 {
    42
}

fn default_watcher_debounce_ms() -> u64 {
    150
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
            max_fragment_chars: default_max_fragment_chars(),
            bg_llm_output_budget_tokens: default_bg_llm_output_budget_tokens(),
            bg_llm_seed: default_bg_llm_seed(),
            watcher_debounce_ms: default_watcher_debounce_ms(),
        }
    }
}

/// Основной сервис компиляции, хранения, синхронизации Markdown, сводок и поиска Wiki (Этапы 2A + 2B + 3).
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

    /// Создаёт экземпляр `WikiRetriever` поверх хранилища этого движка Wiki.
    pub fn retriever(
        &self,
        retrieval_config: RetrievalConfig,
        semantic: Option<Arc<dyn SemanticIndex>>,
    ) -> WikiRetriever {
        WikiRetriever::new(self.storage.clone(), retrieval_config, semantic)
    }

    /// Выполняет детерминированный конвейер (стадии 1–3, 7–9) с поддержкой возобновления по чекпоинту.
    pub async fn run_deterministic_ingest(
        &self,
        input: DeterministicIngestInput,
        cancel_token: CancellationToken,
    ) -> Result<PipelineOutcome, StorageError> {
        pipeline::run_deterministic_pipeline(self, input, cancel_token).await
    }

    /// Выполняет полный 9-стадийный возобновляемый конвейер с фоновым LLM-извлечением через `LlmScheduler` (часть 2B).
    pub async fn run_llm_ingest(
        &self,
        scheduler: &LlmScheduler,
        input: LlmIngestInput,
        cancel_token: CancellationToken,
    ) -> Result<(PipelineOutcome, LlmStepMetrics), StorageError> {
        pipeline::run_llm_ingest_pipeline(self, scheduler, input, cancel_token).await
    }

    /// Обрабатывает готовые записи экспорта Markdown из `outbox` (топик `wiki.markdown_export`).
    pub async fn flush_pending_markdown_exports(
        &self,
        limit: usize,
        cancel_token: CancellationToken,
    ) -> Result<usize, StorageError> {
        pipeline::flush_markdown_outbox(self, limit, cancel_token).await
    }

    /// Выполняет периодическое сканирование и импорт ручных правок Markdown из `data/wiki/`.
    pub async fn scan_and_import_markdown_dir(
        &self,
        cancel_token: CancellationToken,
    ) -> Result<MarkdownScanReport, StorageError> {
        markdown_import::scan_and_import_wiki_dir(self, cancel_token).await
    }

    /// Читает материализованную сводку с явной проверкой и маркировкой `stale` (п. 7).
    pub async fn read_summary_page(
        &self,
        summary_page_id: PageId,
    ) -> Result<SummaryReadView, StorageError> {
        summaries::read_summary_page(self, summary_page_id).await
    }

    /// Пересобирает устаревшие сводки в фоне через `LlmScheduler` или детерминированный синтез (п. 7 и 8).
    pub async fn rebuild_stale_summaries(
        &self,
        scheduler: Option<&LlmScheduler>,
        cancel_token: CancellationToken,
    ) -> Result<SummaryRebuildReport, StorageError> {
        summaries::rebuild_stale_summaries(self, scheduler, cancel_token).await
    }
}