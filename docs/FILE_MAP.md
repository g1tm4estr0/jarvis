<!-- В шапке docs/FILE_MAP.md обновить строку: -->
# FILE_MAP (обновлено: этап 2A / done-2a)

<!-- После описания migrations/0001_initial.sql добавить: -->
## migrations/0002_wiki_core.sql — каноническая схема Wiki в SQLite (13 сущностей: `wiki_sources`, `wiki_source_snapshots`, `wiki_source_fragments`, `wiki_pages`, `wiki_page_aliases`, `wiki_page_revisions`, `wiki_claims`, `wiki_claim_evidence`, `wiki_relations`, `wiki_compilation_jobs`, `wiki_compilation_checkpoints`, `wiki_summary_dependencies`, `wiki_markdown_imports`, `wiki_sync_conflicts`). Статус: done

<!-- В секции src/lib.rs добавить: -->
- `pub mod wiki;`

<!-- В секции src/config.rs в структуру AppConfig добавить поле: -->
- `pub wiki: WikiConfig` (`#[serde(default)]`)

<!-- Добавить секции модулей Wiki перед разделом "Планируемые файлы": -->
## src/wiki/mod.rs — фасад подсистемы Wiki, `WikiConfig` и `WikiEngine`. Статус: done
- `pub mod markdown_export; pub mod models; pub mod pipeline; pub mod privacy; pub mod provenance; pub mod repository;`
- `pub use crate::skills::types::VerificationState; pub use models::*;`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WikiConfig { pub wiki_dir: PathBuf, pub frontmatter_schema_version: u32, pub atomic_replace_max_retries: u32, pub atomic_replace_initial_backoff_ms: u64, pub max_source_bytes: usize, pub backup_retention_days: u32 }`
- `#[derive(Clone)] pub struct WikiEngine`
- `impl WikiEngine { pub fn new(storage: StorageDb, entity_locks: EntityLockManager, config: WikiConfig) -> Self; pub fn config(&self) -> &WikiConfig; pub fn wiki_dir(&self) -> &Path; pub fn storage(&self) -> &StorageDb; pub fn entity_locks(&self) -> &EntityLockManager; pub async fn run_deterministic_ingest(&self, input: DeterministicIngestInput, cancel_token: CancellationToken) -> Result<PipelineOutcome, StorageError>; pub async fn flush_pending_markdown_exports(&self, limit: usize, cancel_token: CancellationToken) -> Result<usize, StorageError>; }`

## src/wiki/models.rs — канонические модели 13 сущностей Wiki, оси верификации/актуальности, закрытый `RelationType` и стадии конвейера. Статус: done
- Newtype IDs над `Uuid` (v7): `SourceId`, `SnapshotId`, `FragmentId`, `PageId`, `RevisionId`, `ClaimId`, `EvidenceId`, `RelationId`, `CompilationJobId`, `CheckpointId`, `SummaryDependencyId`, `MarkdownImportId`, `SyncConflictId`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SourceKind { User, LocalDocument, Web, MarkdownImport }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum PrivacyClassification { Standard, PersonalExplicitConsent, RestrictedLocalOnly }`
- `pub struct Source`, `pub struct SourceSnapshot`, `pub struct FragmentLocator`, `pub struct SourceFragment`, `pub struct Page`, `pub struct PageRevision`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum FreshnessStatus { Current, Stale, Superseded, Unknown }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum VerificationBasis { None, OwnerPreferenceOrDecision { rationale: String }, VerifiedFragment { fragment_id: FragmentId, rationale: String }, DisputedEvidence { summary: String } }`
- `pub struct Claim`, `pub enum EvidenceRole { Supports, Contradicts, Mentions }`, `pub enum EvidenceLinkMethod { DeterministicInput, ExactQuoteMatch, ManualCurated }`, `pub struct ClaimEvidence`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub enum RelationType { RelatedTo, DependsOn, SupportedBy, Contradicts, Supersedes, DecidedInProject, DescribesProcedure }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub enum RelationEndpointKind { Page, Claim }`
- `pub struct Relation`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)] pub enum PipelineStage { Stage1ReceiveSource = 1, Stage2SnapshotHashDedup = 2, Stage3FindAffectedPages = 3, Stage4ExtractCandidateClaims = 4, Stage5AnalyzeContradictionsAndFreshness = 5, Stage6PrepareStagedPatch = 6, Stage7VerifyLinksProvenanceSchema = 7, Stage8CommitAcceptedRevision = 8, Stage9IndexesAndOutboxPublish = 9 }`
- `pub enum CompilationJobStatus { Running, Completed, Failed, Cancelled, ConflictBlocked }`
- `pub struct CompilationJob`, `pub struct CompilationCheckpoint`, `pub struct SummaryDependency`, `pub struct MarkdownImport`, `pub struct SyncConflict`
- `pub struct DeterministicClaimSpec`, `pub struct DeterministicIngestInput`, `pub struct PipelineOutcome`

## src/wiki/provenance.rs — хеширование SHA-256, поиск точных фрагментов, проверка оснований `VerificationState::Supported` (N12) и нормализация связей. Статус: done
- `pub fn normalize_line_endings(input: &str) -> String`
- `pub fn compute_content_sha256(text: &str) -> String`
- `pub fn validate_origin_uri(kind: SourceKind, origin_uri: &str) -> Result<String, StorageError>`
- `pub fn locate_exact_fragment(snapshot_id: SnapshotId, snapshot_normalized_text: &str, quote: &str, section_anchor: Option<String>) -> Result<SourceFragment, StorageError>`
- `pub fn resolve_claim_verification(source_kind: SourceKind, spec: &DeterministicClaimSpec, verified_fragment_id: FragmentId) -> Result<(VerificationState, VerificationBasis), StorageError>`
- `pub fn validate_and_normalize_relation(relation_type: RelationType, source_kind: RelationEndpointKind, source_id: Uuid, target_kind: RelationEndpointKind, target_id: Uuid) -> Result<(RelationType, RelationEndpointKind, Uuid, RelationEndpointKind, Uuid), StorageError>`

## src/wiki/privacy.rs — фильтрация секретов/токенов, обнаружение prompt injection в источниках (N2), контроль согласия и каскадное удаление приватных данных. Статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct PrivacyPurgeReport { pub purged_source_id: Option<SourceId>, pub purged_page_id: Option<PageId>, pub redacted_snapshots: usize, pub deleted_fragments: usize, pub deleted_claims: usize, pub invalidated_summaries: Vec<PageId>, pub removed_markdown_files: Vec<String>, pub backup_retention_until_rfc3339: String }`
- `pub fn detect_secret_or_credential(text: &str) -> Option<&'static str>`
- `pub fn detect_prompt_injection_signals(text: &str) -> bool`
- `pub fn validate_ingest_privacy(source_kind: SourceKind, origin_uri: &str, raw_content: &str, markdown_body: &str, privacy: PrivacyClassification, explicit_user_consent: bool, max_source_bytes: usize) -> Result<(), StorageError>`
- `pub fn can_include_in_external_search_query(privacy: PrivacyClassification) -> bool`
- `pub fn purge_page_and_propagate_tx(tx: &mut Transaction<'_>, page_id: PageId, wiki_dir: &Path, backup_retention_days: u32) -> Result<PrivacyPurgeReport, StorageError>`
- `pub fn redact_source_snapshots_tx(tx: &mut Transaction<'_>, source_id: SourceId, backup_retention_days: u32) -> Result<PrivacyPurgeReport, StorageError>`

## src/wiki/repository.rs — SQLite-запросы для снимков, фрагментов, страниц, ревизий, утверждений, связей, чекпоинтов, зависимостей сводок и конфликтов. Статус: done
- `pub fn upsert_source_tx(...) -> Result<SourceId, StorageError>`
- `pub fn insert_or_get_snapshot_tx(...) -> Result<(SourceSnapshot, bool), StorageError>`
- `pub fn insert_or_get_fragment_tx(...) -> Result<SourceFragment, StorageError>`
- `pub fn find_affected_pages_simplified(...) -> Result<Vec<PageId>, StorageError>`
- `pub fn get_page(conn: &Connection, page_id: PageId) -> Result<Option<Page>, StorageError>`
- `pub fn get_page_revision(conn: &Connection, revision_id: RevisionId) -> Result<Option<PageRevision>, StorageError>`
- `pub fn get_or_create_compilation_job_tx(...) -> Result<CompilationJob, StorageError>`
- `pub fn get_checkpoint(...) -> Result<Option<CompilationCheckpoint>, StorageError>`
- `pub fn save_checkpoint_tx(...) -> Result<CompilationCheckpoint, StorageError>`
- `pub fn update_job_status_tx(...) -> Result<(), StorageError>`
- `pub fn insert_claim_and_evidence_tx(...) -> Result<(), StorageError>`
- `pub fn list_claims_for_page(conn: &Connection, page_id: PageId) -> Result<Vec<Claim>, StorageError>`
- `pub fn insert_relation_tx(...) -> Result<Relation, StorageError>`
- `pub fn list_all_relations(conn: &Connection) -> Result<Vec<Relation>, StorageError>`
- `pub fn register_summary_dependency_tx(...) -> Result<SummaryDependency, StorageError>`
- `pub fn invalidate_dependent_summaries_tx(tx: &mut Transaction<'_>, source_page_id: PageId, new_source_revision_number: u64) -> Result<Vec<PageId>, StorageError>`
- `pub fn insert_sync_conflict_tx(...) -> Result<SyncConflict, StorageError>`
- `pub fn list_unresolved_conflicts(conn: &Connection, page_id: PageId) -> Result<Vec<SyncConflict>, StorageError>`
- `pub fn get_fragment(conn: &Connection, fragment_id: FragmentId) -> Result<Option<SourceFragment>, StorageError>`

## src/wiki/markdown_export.rs — YAML-frontmatter (ADR-0002), санитизация имён Windows и атомарный экспорт в `data/wiki/` с защитой ручных правок. Статус: done
- `pub const OUTBOX_TOPIC_MARKDOWN_EXPORT: &str`
- `pub struct MarkdownFrontmatter`, `pub struct MarkdownOutboxPayload`, `pub enum MarkdownExportResult`
- `pub fn render_markdown_with_frontmatter(fm: &MarkdownFrontmatter, markdown_body: &str) -> String`
- `pub fn parse_markdown_frontmatter(raw_file_content: &str) -> Result<(MarkdownFrontmatter, String), StorageError>`
- `pub fn sanitize_windows_markdown_filename(slug_or_title: &str) -> Result<String, StorageError>`
- `pub fn ntfs_paths_equal(a: &str, b: &str) -> bool`
- `pub fn export_markdown_file_atomic(wiki_dir: &Path, payload: &MarkdownOutboxPayload, max_retries: u32, initial_backoff_ms: u64) -> Result<MarkdownExportResult, StorageError>`

## src/wiki/pipeline.rs — детерминированный возобновляемый конвейер компиляции Wiki (стадии 1–3, 7–9) и публикация из `outbox`. Статус: done
- `pub async fn run_deterministic_pipeline(engine: &WikiEngine, input: DeterministicIngestInput, cancel_token: CancellationToken) -> Result<PipelineOutcome, StorageError>`
- `pub async fn flush_markdown_outbox(engine: &WikiEngine, limit: usize, cancel_token: CancellationToken) -> Result<usize, StorageError>`

## tests/stage2a_wiki_core_tests.rs — интеграционные тесты части 2A. Статус: done

---

## Планируемые файлы следующих частей (`planned`)
- Этапа 3: `src/wiki/stemmer.rs`, `src/wiki/retriever.rs`, `src/llm/token_budget.rs`, `src/llm/prompt_builder.rs`, миграция FTS5 `migrations/0003_wiki_fts5.sql`.
- Следующих этапов: `src/storage/backup.rs`, `src/wiki/*` (2B: стадии 4–7 с LLM, импорт Markdown, пересборка сводок), `src/web/*`, `src/skills/*` (5A/5B), `src/jobs/*`, `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `src/voice/*`.
- `planned (вне v1, кода нет)`: почта, соцсети, другие мессенджеры.