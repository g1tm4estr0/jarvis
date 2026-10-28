<!-- docs/FILE_MAP.md -->
# FILE_MAP (обновлено: этап 5A / done-5a)

## Корень
- `Cargo.toml` — workspace, пакет `jarvis`; features: `telegram`, `web-ui`, `voice`, `oww`, `semantic`, `tts-sidecar`; exclude: `tools/dep_probe`, `overlay/src-tauri`; bench: `wiki_retrieval_bench`. Статус: done.
- `rust-toolchain.toml` — `stable`, `x86_64-pc-windows-msvc`. Статус: done.
- `.gitignore`, `README.md`, `config/default.toml` — done.
- `migrations/0001_initial.sql`, `migrations/0002_wiki_core.sql`, `migrations/0003_wiki_fts5.sql` — done.

## src
- `src/lib.rs` — модули `adapters`, `config`, `core`, `error`, `llm`, `security`, `skills`, `storage`, `telemetry`, `web`, `wiki`. Статус: done.
- `src/main.rs` — точка входа бинарника и Tokio runtime. Статус: done.
- `src/error.rs` — `ConfigError`, `LlmError`, `CoreError`, `StorageError`, `AppError` (включая `Web(#[from] WebError)`). Статус: done.
- `src/config.rs` — `AppConfig { llm, limits, cpu_pool, storage, wiki, web: WebConfig (#[serde(default)]), telemetry, paths }`, `SecretsConfig`, `LoadedConfig`; `load`, `validate`, `to_effective_non_secret_toml`; `SecretsConfig::validate`. Статус: done.

## Core / Security / Storage / Telemetry / Adapters / LLM / Wiki / Web
- `src/core/*` — `CoreHandle`, `RequestContext`, `UiEvent`, `PrioritySchedulerQueue`, `CpuPool`, `ResourceGovernor`, `EntityLockManager`, `Orchestrator` (теперь владеет `SkillCatalog` и `SkillExecutor`; методы `catalog(&self) -> &SkillCatalog`, `executor(&self) -> &SkillExecutor`, `register_skill`, `get_skill`, `run_request`), `ShutdownReport`. Статус: done.
- `src/security/*` — `TrustSource`, `IdentityContext`, `ApprovalVote`, `ApprovalDecision`, `Capability`, `ApprovalRequired`, `Denied`, `PolicyDecision`, `PolicyError`, `SecurityPolicy`. Статус: done.
- `src/storage/*`, `src/telemetry/*`, `src/adapters/*`, `src/llm/*`, `src/wiki/*`, `src/web/*` — статус: done.

## Skills (Этап 5A — done; полный gate/verifier/approvals — 5B)

## src/skills/mod.rs — фасад подсистемы навыков, каталога, исполнителя и шлюза публикации, статус: partial (5A done, 5B planned)
- `pub mod builtin; pub mod catalog; pub mod executor; pub mod gate; pub mod types;`
- Реэкспорт всех публичных типов из `builtin`, `catalog`, `executor`, `gate`, `types`.

## src/skills/types.rs — канонические типы паспорта навыка `SkillDescriptor`, результата `SkillExecutionResult` и трейта `Skill`, статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum VerificationState { Unverified, Assumption, Supported, Disputed }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum SpeechPolicy { LowRiskStreaming, VerifyBeforeSpeak, TextOnly }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ResponseSegment { pub request: RequestId, pub generation: GenerationId, pub sequence: u32, pub text: String, pub verification_state: VerificationState, pub speech_policy: SpeechPolicy }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum SkillRiskClass { ReadOnly, MutatingRequiresApproval }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum SideEffectClass { ReadOnly, LocalStateMutation, ExternalNetworkRead, ExternalCommunication }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SkillRetryPolicy { pub max_retries: u32, pub backoff_ms: u64, pub retry_on_timeout: bool }` (`pub const fn no_retry() -> Self`, `pub const fn read_only_default() -> Self`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct IdempotencyCapabilities { pub is_idempotent: bool, pub supports_dedup_key: bool, pub safe_to_replay_on_unknown_outcome: bool }` (`pub const fn pure_read_only() -> Self`, `pub const fn non_idempotent_external() -> Self`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum ApprovalRequirement { Never, ConditionalPolicy, AlwaysHighImpact }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SkillResultLimits { pub max_output_bytes: usize, pub max_items: usize }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SkillSmokeTestCase { pub name: String, pub args_json: Value, pub expect_schema_valid: bool, pub expect_semantic_valid: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SkillDescriptor { pub name: String, pub description: String, pub required_capability: Capability, pub risk_class: SkillRiskClass, pub read_only: bool, pub parameters_json_schema: Value, pub id: String, pub version: String, pub semantic_description: String, pub aliases: Vec<String>, pub intent_examples: Vec<String>, pub result_json_schema: Value, pub capabilities: BTreeSet<Capability>, pub side_effect_class: SideEffectClass, pub timeout_ms: u64, pub retry_policy: SkillRetryPolicy, pub idempotency: IdempotencyCapabilities, pub approval_requirement: ApprovalRequirement, pub result_limits: SkillResultLimits, pub test_cases: Vec<SkillSmokeTestCase> }`
  - `pub fn validate_contract(&self) -> Result<(), SkillError>`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct ResolvedTarget { pub kind: String, pub identifier: String, pub summary: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum ObservedEffect { NoneReadOnly, ReadItems { count: usize }, BlockedBeforeExecution { reason: String }, ExternalAction { summary: String } }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum Retryability { Retryable, NonRetryable, RequiresNewApproval, UnsafeUnknownOutcome }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SkillEvidenceRef { pub evidence_id: String, pub source_id: String, pub locator_summary: String, pub verification_state: VerificationState }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SkillExecutionResult { pub operation_id: OperationId, pub tool_id: String, pub tool_version: String, pub outcome: OperationOutcome, pub provider_reference: Option<String>, pub observed_effect: ObservedEffect, pub safe_summary: String, pub retryability: Retryability, pub evidence: Vec<SkillEvidenceRef>, pub structured_output: Value, pub contains_external_claims: bool }`
  - `pub fn to_llm_observation_json(&self, max_bytes: usize) -> String`
- `#[derive(Debug, Clone)] pub struct SkillContext { pub request_id: RequestId, pub operation_id: OperationId, pub user_id: UserId, pub session_id: SessionId, pub cancel_token: CancellationToken }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SkillExecutionOutput { pub content: String, pub contains_external_claims: bool, pub structured_output: Option<Value>, pub outcome: OperationOutcome, pub provider_reference: Option<String>, pub observed_effect: ObservedEffect, pub safe_summary: String, pub retryability: Retryability, pub evidence: Vec<SkillEvidenceRef> }`
  - `pub fn plain_read_only(content: String, contains_external_claims: bool) -> Self`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)] pub enum SkillError { InvalidDescriptor { tool_id: String, reason: String }, UnknownTool { tool_id: String }, VersionMismatch { tool_id: String, requested: String, registered: String }, InvalidJson { tool_id: String, reason: String }, SchemaValidationFailed { tool_id: String, reason: String }, ResultSchemaValidationFailed { tool_id: String, reason: String }, SemanticConstraintViolation { tool_id: String, reason: String }, TargetResolutionFailed { tool_id: String, reason: String }, PolicyDenied { tool_id: String, capability: Capability, reason: String }, ApprovalBlockedUntil5B { tool_id: String, capability: Capability, summary: String }, SkillUnavailable { tool_id: String, reason: String }, Timeout { tool_id: String, timeout_ms: u64 }, Cancelled { tool_id: String }, ExecutionFailed { tool_id: String, reason: String } }`
- `pub fn validate_value_against_schema(schema: &Value, instance: &Value) -> Result<(), String>`
- `pub fn contains_forbidden_control_or_traversal(s: &str, check_path_traversal: bool) -> Option<&'static str>`
- `pub trait Skill: Send + Sync` (`fn descriptor`, `fn validate_args`, `fn check_semantic_constraints`, `fn resolve_targets`, `fn execute`)
- `pub struct ToolCandidate { pub call_id: String, pub tool_name: String, pub arguments_json: String }`
- `pub struct EchoReadOnlyTestSkill` (`pub fn new() -> Self`, implements `Skill`)

## src/skills/catalog.rs — статический реестр навыков и двухфазный поиск без утечки полных JSON-схем, статус: done
- `pub trait SkillSemanticSearchAdapter: Send + Sync` (`fn rank_skills(&self, query: &str, candidate_ids: &[String]) -> Vec<(String, f32)>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SkillCatalogSearchRequest { pub query: String, pub limit: usize, pub include_mutating: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SkillCatalogSearchHit { pub id: String, pub version: String, pub summary: String, pub semantic_description: String, pub aliases: Vec<String>, pub intent_examples: Vec<String>, pub side_effect_class: SideEffectClass, pub approval_requirement: ApprovalRequirement, pub read_only: bool, pub score: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SelectedSkillSchema { pub id: String, pub version: String, pub parameters_json_schema: Value, pub result_json_schema: Value }`
- `#[derive(Clone, Default)] pub struct SkillCatalog`
  - `pub fn new() -> Self`
  - `pub fn with_semantic_adapter(self, adapter: Arc<dyn SkillSemanticSearchAdapter>) -> Self`
  - `pub fn register(&self, skill: Arc<dyn Skill>) -> Result<(), SkillError>`
  - `pub fn register_unchecked(&self, skill: Arc<dyn Skill>)`
  - `pub fn verify_descriptor_smoke_tests(skill: &dyn Skill) -> Result<(), SkillError>`
  - `pub fn is_empty(&self) -> bool`
  - `pub fn len(&self) -> usize`
  - `pub fn get(&self, id_or_alias: &str) -> Option<Arc<dyn Skill>>`
  - `pub fn get_version(&self, id_or_alias: &str, requested_version: Option<&str>) -> Result<Arc<dyn Skill>, SkillError>`
  - `pub fn list_descriptors(&self) -> Vec<SkillDescriptor>`
  - `pub fn search(&self, req: &SkillCatalogSearchRequest) -> Vec<SkillCatalogSearchHit>`
  - `pub fn load_selected_schemas(&self, selected_ids: &[String]) -> Vec<SelectedSkillSchema>`
  - `pub fn build_llm_tools_spec_for(&self, selected_ids: Option<&[String]>) -> Option<Vec<Value>>`

## src/skills/builtin.rs — базовый каталог навыков v1 (`web.lookup`, `wiki.search`, `wiki.read`, `skills.search`, `jobs.list`, `telegram.notify_owner`), статус: done
- `pub fn register_v1_builtin_catalog(catalog: &SkillCatalog, web_engine: Option<Arc<WebLookupEngine>>, wiki_engine: Option<Arc<WikiEngine>>, wiki_retriever: Option<Arc<WikiRetriever>>) -> Result<(), SkillError>`
- `WebLookupSkillArgs`, `WebLookupSourceDto`, `WebLookupExcerptDto`, `WebLookupSkillResult`, `pub struct WebLookupSkill` (`pub fn new(engine: Arc<WebLookupEngine>) -> Self`, implements `Skill`)
- `WikiSearchArgs`, `WikiSearchHitDto`, `WikiSearchResult`, `pub struct WikiSearchSkill` (`pub fn new(retriever: Arc<WikiRetriever>) -> Self`, implements `Skill`)
- `WikiReadArgs`, `WikiReadSectionDto`, `WikiReadResult`, `pub struct WikiReadSkill` (`pub fn new(wiki: Arc<WikiEngine>) -> Self`, implements `Skill`)
- `SkillsSearchArgs`, `SkillsSearchResult`, `pub struct SkillsSearchSkill` (`pub fn new(catalog: SkillCatalog) -> Self`, implements `Skill`)
- `JobsListArgs`, `JobsListResult`, `pub struct JobsListPlaceholderSkill` (`pub fn new() -> Self`, implements `Skill`)
- `TelegramNotifyOwnerArgs`, `TelegramNotifyOwnerResult`, `pub struct TelegramNotifyOwnerPlaceholderSkill` (`pub fn new() -> Self`, implements `Skill`)

## src/skills/executor.rs — 10-шаговый исполнитель вызовов инструментов `SkillExecutor`, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct CompletedToolCall { pub call_id: String, pub tool_id: String, pub requested_version: Option<String>, pub raw_arguments_json: String }`
  - `pub fn from_assembled(call: &AssembledToolCall) -> Self`
  - `pub fn canonical_args_sha256(&self) -> String`
- `#[derive(Clone)] pub struct SkillExecutor`
  - `pub fn new(catalog: SkillCatalog, policy: SecurityPolicy, storage: StorageDb, ui_tx: broadcast::Sender<UiEvent>) -> Self`
  - `pub fn catalog(&self) -> &SkillCatalog`
  - `pub fn policy(&self) -> &SecurityPolicy`
  - `pub async fn execute_tool_call(&self, ctx: &mut RequestContext, identity: &IdentityContext, call: &CompletedToolCall) -> Result<SkillExecutionResult, SkillError>`

## src/skills/gate.rs — временный `PassThroughGate` демо-профиля (test double до 5B), статус: partial (5B planned)
- `pub enum GateMode { LowRiskConversational, FactualWithSourcesOrCitations, CodeOrStructuredText }`
- `pub struct PassThroughGate` (`pub fn new_demo_profile() -> Self`, `pub fn filter_segment(&self, request: RequestId, generation: GenerationId, sequence: u32, raw_text: &str, explicit_mode: Option<GateMode>) -> Option<ResponseSegment>`)

## Тесты и бенчмарки
- `tests/llm_stream_tests.rs`, `tests/stage1a_core_and_storage_tests.rs`, `tests/stage1b_control_loop_tests.rs`, `tests/stage2a_wiki_core_tests.rs`, `tests/stage2b_wiki_llm_sync_tests.rs`, `tests/stage3_retrieval_and_budget_tests.rs`, `tests/stage4a_web_lookup_snippet_tests.rs`, `tests/stage4b_web_fetcher_ssrf_cache_extractor_tests.rs`, `tests/stage5a_skills_catalog_and_executor_tests.rs` — done.
- `benches/wiki_retrieval_bench.rs` — done.

## Планируемые файлы
- Этап 7A / 7B / 8 / 9 / 10: `src/voice/*` (аудиозахват, VAD, KWS `OwwWake` + `AsrTextWake`, потоковый и финальный STT, TTS Piper, анти-эхо и barge-in).
- Этап 6 / 6.5A / 6.5B: `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `overlay/src-tauri/*`.
- Этап 5B: полные `ResponseGate`, `ClaimVerifier`, `ApprovalManager` и мутирующий жизненный цикл операций.
- Этап 11 / 12: `src/jobs/*`, `src/storage/backup.rs`.