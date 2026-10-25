# FILE_MAP (обновлено: этап 3 / done-3)

## Корень
- `Cargo.toml` — workspace, пакет `jarvis`; features: `telegram`, `web-ui`, `voice`, `oww`, `semantic`, `tts-sidecar`; exclude: `tools/dep_probe`, `overlay/src-tauri`; bench: `wiki_retrieval_bench`. Статус: done.
- `rust-toolchain.toml` — `stable`, `x86_64-pc-windows-msvc`. Статус: done.
- `.gitignore`, `README.md`, `config/default.toml` — done.
- `migrations/0001_initial.sql` — начальная схема SQLite (`schema_metadata`, `sessions`, `requests`, `operations`, `operation_events`, `approvals`, `durable_jobs`, `outbox`). Статус: done.
- `migrations/0002_wiki_core.sql` — каноническая схема Wiki (`wiki_sources`, `wiki_source_snapshots`, `wiki_source_fragments`, `wiki_pages`, `wiki_page_aliases`, `wiki_page_revisions`, `wiki_claims`, `wiki_claim_evidence`, `wiki_relations`, `wiki_compilation_jobs`, `wiki_compilation_checkpoints`, `wiki_summary_dependencies`, `wiki_markdown_imports`, `wiki_sync_conflicts`). Статус: done.
- `migrations/0003_wiki_fts5.sql` — схема поиска FTS5 по разделам и метаданных векторов (`wiki_fts_index_state`, `wiki_indexed_sections`, `wiki_sections_fts`, `wiki_semantic_index_meta`, `wiki_semantic_vectors`). Статус: done.

## src
- `src/lib.rs` — модули `adapters`, `config`, `core`, `error`, `llm`, `security`, `skills`, `storage`, `telemetry`, `wiki`. Статус: done.
- `src/main.rs` — точка входа бинарника и Tokio runtime. Статус: done.
- `src/error.rs` — `ConfigError`, `LlmError`, `CoreError`, `StorageError`, `AppError`. Статус: done.
- `src/config.rs` — `AppConfig { llm, limits, cpu_pool, storage, telemetry, paths, wiki: WikiConfig (#[serde(default)]) }`, `SecretsConfig`, `LoadedConfig`; `load`, `validate`, `to_effective_non_secret_toml`; `SecretsConfig::validate`. Статус: done.

## Core / Security / Skills / Storage / Telemetry / Adapters
- `src/core/*` — `CoreHandle`, `RequestContext`, `UiEvent`, `PrioritySchedulerQueue`, `CpuPool`, `ResourceGovernor`, `EntityLockManager`, `Orchestrator`, `ShutdownReport`. Статус: done.
- `src/security/*` — `TrustSource`, `IdentityContext`, `ApprovalVote`, `ApprovalDecision`, `Capability`, `ApprovalRequired`, `Denied`, `PolicyDecision`, `PolicyError`, `SecurityPolicy`. Статус: done.
- `src/skills/*` — `VerificationState`, `SpeechPolicy`, `ResponseSegment`, `SkillRiskClass`, `SkillDescriptor`, `SkillContext`, `SkillExecutionOutput`, trait `Skill`, `EchoReadOnlyTestSkill`, `GateMode`, `PassThroughGate`. Статус: partial (5A/5B).
- `src/storage/*` — `StorageDb` (`open`, `config`, `migration_report`, `execute_write`, `execute_read`, `wal_checkpoint`, `shutdown`), `migrations` (`MIGRATIONS` v1..v3, `check_fts5_enabled`, `apply_migrations`), `repositories`, `outbox`. Статус: done.
- `src/telemetry/*`, `src/adapters/*` — done.

## LLM (Этапы 0, 1A, 3)
- `src/llm/mod.rs` — модули `capabilities`, `client`, `output_parser`, `prompt_builder`, `protocol`, `scheduler`, `token_budget`; `LlmEventStream`, `pub trait LlmBackend`. Статус: done.
- `src/llm/client.rs` — `LlamaHttpClient`, `SseByteStreamDecoder`. Статус: done.
- `src/llm/protocol.rs` — `MessageRole`, `LlmMessage`, `GenerationOptions`, `LlmRequest`, `TokenUsage`, `FinishReason`, `AssembledToolCall`, `LlmEvent`, `ToolCallAccumulator`. Статус: done.
- `src/llm/output_parser.rs`, `src/llm/capabilities.rs`, `src/llm/scheduler.rs` — done.

## src/llm/token_budget.rs — подсчёт токенов через `/tokenize` с кэшем SHA-256 и расчёт бюджетов операции, статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum TokenEstimateSource { ExactBackendTokenize, CachedBackendTokenize, HeuristicWithSafetyMargin }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct TokenCountResult { pub tokens: u32, pub source: TokenEstimateSource }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OperationBudgetConfig { pub total_pool_tokens: u32, pub external_client_penalty_tokens: u32, pub default_text_output_reserve: u32, pub voice_short_output_reserve: u32, pub default_reasoning_reserve: u32, pub chat_template_overhead_tokens: u32, pub heuristic_safety_margin_pct: u32, pub cache_max_entries: usize, pub tokenize_timeout_ms: u64 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ResolvedOperationBudget { pub effective_total_limit: u32, pub reserved_output_tokens: u32, pub reserved_reasoning_tokens: u32, pub chat_template_overhead_tokens: u32, pub tool_schemas_tokens: u32, pub enable_thinking: bool, pub available_input_tokens: u32 }`
- `#[derive(Clone)] pub struct TokenBudgetManager`
  - `pub fn new(config: OperationBudgetConfig, client: Option<LlamaHttpClient>) -> Self`
  - `pub fn config(&self) -> &OperationBudgetConfig`
  - `pub fn resolve_budget(&self, channel: Channel, external_client_active: bool, tool_schemas_tokens: u32, override_enable_thinking: Option<bool>) -> ResolvedOperationBudget`
  - `pub async fn count_tokens_or_heuristic(&self, text: &str) -> TokenCountResult`
  - `pub async fn count_tokens_strict(&self, text: &str) -> Result<TokenCountResult, LlmError>`
  - `pub fn estimate_tokens_heuristic(&self, text: &str) -> TokenCountResult`
  - `pub fn cache_len(&self) -> usize`

## src/llm/prompt_builder.rs — сборка 7 слоёв контекста и детерминированное вытеснение по бюджету, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct EvidenceBlock { pub evidence_id: String, pub source_title: String, pub url_or_origin: String, pub snippet: String, pub is_primary: bool, pub token_cost: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum HistoryEntry { UserMessage { content: String, token_cost: u32 }, AssistantMessage { content: String, token_cost: u32 }, AtomicToolTurn { assistant_tool_call_json: String, tool_name: String, tool_call_id: String, tool_result_json: String, combined_token_cost: u32 } }`
  - `pub fn token_cost(&self) -> u32`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct PromptBuildInput { pub system_rules: String, pub tool_schemas: Vec<Value>, pub dynamic_state: Option<String>, pub retrieved_memory: Vec<ContextItem>, pub history: Vec<HistoryEntry>, pub evidence: Vec<EvidenceBlock>, pub approved_action_args_json: Option<String>, pub current_user_query: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct PromptTrimReport { pub dropped_memory_items: usize, pub dropped_history_entries: usize, pub dropped_secondary_evidence: usize, pub dropped_primary_evidence: usize, pub estimate_source: TokenEstimateSource, pub used_input_tokens: u32, pub available_input_tokens: u32, pub reserved_output_tokens: u32 }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct AssembledPrompt { pub messages: Vec<LlmMessage>, pub tools: Option<Vec<Value>>, pub max_tokens: u32, pub enable_thinking: bool, pub trim_report: PromptTrimReport }`
- `pub struct PromptBuilder`
  - `pub async fn build_with_budget_manager(input: PromptBuildInput, channel: Channel, external_client_active: bool, override_enable_thinking: Option<bool>, budget_mgr: &TokenBudgetManager) -> Result<AssembledPrompt, LlmError>`
  - `pub fn assemble_with_precomputed_costs(input: PromptBuildInput, budget: &ResolvedOperationBudget, system_rules_tokens: u32, dynamic_state_tokens: u32, approved_action_tokens: u32, current_query_tokens: u32, estimate_source: TokenEstimateSource) -> Result<AssembledPrompt, LlmError>`

## Wiki (Этапы 2A, 2B, 3)
- `src/wiki/mod.rs` — фасад Wiki; модули `llm_extract`, `markdown_export`, `markdown_import`, `models`, `pipeline`, `privacy`, `provenance`, `repository`, `retriever`, `semantic`, `stemmer`, `summaries`; `WikiConfig`; `WikiEngine`: `new`, `config`, `wiki_dir`, `storage`, `entity_locks`, `retriever`, `run_deterministic_ingest`, `run_llm_ingest`, `flush_pending_markdown_exports`, `scan_and_import_markdown_dir`, `read_summary_page`, `rebuild_stale_summaries`. Статус: done.
- `src/wiki/models.rs`, `src/wiki/provenance.rs`, `src/wiki/privacy.rs`, `src/wiki/repository.rs`, `src/wiki/llm_extract.rs`, `src/wiki/markdown_export.rs`, `src/wiki/markdown_import.rs`, `src/wiki/summaries.rs`, `src/wiki/pipeline.rs` — done.

## src/wiki/stemmer.rs — единая русская нормализация, Snowball и защищённые сегменты, статус: done
- `pub const NORMALIZER_VERSION: &str`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum ProtectedSegmentKind { WindowsPath, UnixOrRelativePath, UrlOrUri, VersionOrCommit, IpAddress, UuidLiteral, ModelIdentifier, CliFlagOrCommand, InlineCode }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct NormalizedToken { pub original: String, pub normalized: String, pub protected: Option<ProtectedSegmentKind>, pub is_negation: bool, pub char_start: usize, pub char_end: usize }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct NormalizedTextOutput { pub normalizer_version: &'static str, pub original_text: String, pub folded_original: String, pub normalized_text: String, pub tokens: Vec<NormalizedToken>, pub protected_literals: Vec<String>, pub has_negation: bool }`
- `#[derive(Debug, Clone)] pub struct RussianNormalizer { pub fold_yo_to_ye: bool }`
  - `pub fn new() -> Self`
  - `pub fn version(&self) -> &'static str`
  - `pub fn normalize(&self, input: &str) -> NormalizedTextOutput`
  - `pub fn build_safe_fts5_match_query(&self, raw_query: &str) -> Option<String>`
  - `pub fn build_safe_fts5_match_from_normalized(&self, norm: &NormalizedTextOutput, require_all: bool) -> Option<String>`

## src/wiki/semantic.rs — канонический трейт `SemanticIndex`, кэш и exact cosine search по SQLite BLOB, статус: done (модель эмбеддингов — planned)
- `#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)] pub struct SemanticIndexVersion { pub model_name: String, pub model_version: String, pub dimensions: usize, pub normalizer_version: String }`
  - `pub fn is_compatible_with(&self, other: &Self) -> bool`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SemanticDocumentInput { pub section_id: String, pub page_id: PageId, pub revision_id: RevisionId, pub normalized_text: String }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct SemanticHit { pub section_id: String, pub page_id: PageId, pub revision_id: RevisionId, pub cosine_score: f32 }`
- `pub trait SemanticIndex: Send + Sync`
  - `fn embed_documents(&self, docs: &[SemanticDocumentInput]) -> Result<Vec<Vec<f32>>, StorageError>`
  - `fn embed_query(&self, normalized_query: &str) -> Result<Vec<f32>, StorageError>`
  - `fn search(&self, query_vector: &[f32], top_k: usize) -> Result<Vec<SemanticHit>, StorageError>`
  - `fn index_version(&self) -> &SemanticIndexVersion`
- `#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)] pub struct QueryEmbeddingCacheKey { pub model_name: String, pub model_version: String, pub normalized_query: String }`
- `pub struct QueryEmbeddingCache`
  - `pub fn new(max_entries: usize) -> Self`
  - `pub fn get(&self, key: &QueryEmbeddingCacheKey) -> Option<Vec<f32>>`
  - `pub fn insert(&self, key: QueryEmbeddingCacheKey, vector: Vec<f32>)`
  - `pub fn len(&self) -> usize`
  - `pub fn is_empty(&self) -> bool`
- `pub fn encode_f32_vector_le(vec: &[f32]) -> Vec<u8>`
- `pub fn decode_f32_vector_le(blob: &[u8], expected_dims: usize) -> Result<Vec<f32>, StorageError>`
- `pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Result<f32, StorageError>`
- `pub fn verify_stored_semantic_index_version(conn: &Connection, expected: &SemanticIndexVersion) -> Result<bool, StorageError>`
- `pub fn upsert_section_vectors_tx(tx: &mut Transaction<'_>, version: &SemanticIndexVersion, items: &[(SemanticDocumentInput, Vec<f32>)]) -> Result<(), StorageError>`
- `pub fn search_exact_vectors_in_sqlite(conn: &Connection, expected_version: &SemanticIndexVersion, query_vector: &[f32], top_k: usize, max_scan_rows: usize) -> Result<Vec<SemanticHit>, StorageError>`

## src/wiki/retriever.rs — поиск по разделам FTS5, алиасы, граф, `ContextItem` и `ContextCandidates`, статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)] pub struct FtsColumnWeights { pub title: f64, pub aliases: f64, pub section_heading: f64, pub section_metadata: f64, pub original_text: f64, pub normalized_text: f64 }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct RetrievalConfig { pub fts_weights: FtsColumnWeights, pub alias_fuzzy_threshold: f64, pub max_fts_candidates: usize, pub max_graph_hops_default: u8, pub allow_second_hop_on_gap: bool, pub max_graph_nodes: usize, pub max_graph_edges: usize, pub max_graph_time_ms: u64, pub max_memory_tokens: u32, pub exclude_superseded_by_default: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum SelectionReason { ExactTitleOrSlugMatch, ExactAliasMatch { matched_alias: String }, FuzzyAliasMatch { matched_alias: String, score_milli: u32 }, FtsSectionMatch { bm25_rank_milli: i64 }, GraphExpansionHop1 { via_page: PageId, relation: RelationType }, GraphExpansionHop2Gap { via_page: PageId, relation: RelationType, gap_reason: String }, SemanticHybridMatch { cosine_milli: u32 } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ContextProvenance { pub page_slug: String, pub page_title: String, pub section_id: String, pub section_heading: String, pub claim_ids: Vec<ClaimId>, pub source_ids: Vec<SourceId>, pub fragment_ids: Vec<FragmentId>, pub verification_state: VerificationState, pub is_superseded: bool, pub superseded_by: Option<ClaimId>, pub is_stale_summary: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ContextItem { pub page_id: PageId, pub revision: RevisionId, pub fragment: String, pub provenance: ContextProvenance, pub freshness: FreshnessStatus, pub reason_selected: SelectionReason, pub token_cost: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum IndexLagStatus { UpToDate, CaughtUpSynchronously { reindexed_pages: usize }, LaggingPages { lagging_page_ids: Vec<PageId> } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ContextCandidates { pub normalized_query: String, pub index_lag: IndexLagStatus, pub items: Vec<ContextItem>, pub total_token_cost: u32, pub graph_nodes_visited: usize, pub graph_edges_traversed: usize, pub elapsed_ms: u64 }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct ParsedMarkdownSection { pub section_ordinal: usize, pub section_heading: String, pub section_metadata: String, pub original_text: String }`
- `pub fn split_markdown_into_sections(page_title: &str, page_slug: &str, markdown_body: &str) -> Vec<ParsedMarkdownSection>`
- `pub fn estimate_section_tokens_fast(text: &str) -> u32`
- `pub fn sync_page_fts_index_tx(tx: &Transaction<'_>, page_id: PageId, normalizer: &RussianNormalizer) -> Result<usize, StorageError>`
- `pub fn find_lagging_fts_pages(conn: &Connection, expected_normalizer_version: &str) -> Result<Vec<PageId>, StorageError>`
- `pub fn catch_up_fts_index_tx(tx: &mut Transaction<'_>, normalizer: &RussianNormalizer) -> Result<IndexLagStatus, StorageError>`
- `pub fn retrieve_from_conn(conn: &Connection, query: &str, config: &RetrievalConfig, normalizer: &RussianNormalizer, semantic: Option<&dyn SemanticIndex>, query_cache: Option<&QueryEmbeddingCache>, token_budget_override: Option<u32>, max_items_override: Option<usize>) -> Result<ContextCandidates, StorageError>`
- `#[derive(Clone)] pub struct WikiRetriever`
  - `pub fn new(storage: StorageDb, config: RetrievalConfig, semantic: Option<Arc<dyn SemanticIndex>>) -> Self`
  - `pub fn config(&self) -> &RetrievalConfig`
  - `pub fn normalizer(&self) -> &RussianNormalizer`
  - `pub async fn sync_page_fts_index(&self, page_id: PageId) -> Result<usize, StorageError>`
  - `pub async fn ensure_all_accepted_pages_indexed(&self) -> Result<IndexLagStatus, StorageError>`
  - `pub async fn retrieve(&self, query: &str, token_budget: Option<u32>) -> Result<ContextCandidates, StorageError>`
  - `pub async fn retrieve_candidates_readonly(&self, partial_query: &str, max_items: usize) -> Result<ContextCandidates, StorageError>`

## Тесты и бенчмарки
- `tests/llm_stream_tests.rs`, `tests/stage1a_core_and_storage_tests.rs`, `tests/stage1b_control_loop_tests.rs`, `tests/stage2a_wiki_core_tests.rs`, `tests/stage2b_wiki_llm_sync_tests.rs`, `tests/stage3_retrieval_and_budget_tests.rs` — done.
- `benches/wiki_retrieval_bench.rs` — done.

## Планируемые файлы
- Этап 4A / 4B: `src/web/*` (`SearxngProvider`, `public_fetcher`, SSRF-защита, `EvidencePacket`).
- Далее: `src/storage/backup.rs`, `src/skills/*` (5A/5B), `src/jobs/*`, `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `src/voice/*`, embedding-модель для `semantic` (planned, требует отдельного ADR).
- Вне v1: почта, соцсети, другие мессенджеры.