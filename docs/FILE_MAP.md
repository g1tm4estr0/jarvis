<!-- docs/FILE_MAP.md -->
# FILE_MAP (обновлено: этап 1B / done-1b)

## Cargo.toml — workspace с основным пакетом `jarvis` в корне. Статус: done
- Features: `telegram`, `web-ui`, `voice`, `oww`, `semantic`, `tts-sidecar`
- Workspace exclude: `tools/dep_probe`, `overlay/src-tauri`

## rust-toolchain.toml — проверенная версия Rust (`stable`, `x86_64-pc-windows-msvc`). Статус: done
## .gitignore — исключает секреты, данные, модели, записи, кэши. Статус: done
## README.md — запуск и границы возможностей. Статус: done
## config/default.toml — несекретные настройки, лимиты очередей, CPU-пула и SQLite по умолчанию. Статус: done
## migrations/0001_initial.sql — начальная схема SQLite (`schema_metadata`, `sessions`, `requests`, `operations`, `operation_events`, `approvals`, `durable_jobs`, `outbox`). Статус: done

## src/lib.rs — экспорт модулей библиотеки `jarvis`. Статус: done
- `pub mod adapters;`
- `pub mod config;`
- `pub mod core;`
- `pub mod error;`
- `pub mod llm;`
- `pub mod security;`
- `pub mod skills;`
- `pub mod storage;`
- `pub mod telemetry;`

## src/main.rs — точка входа бинарника `jarvis` и инициализация Tokio runtime. Статус: done
- `fn main() -> anyhow::Result<()>`

## src/error.rs — общие категории ошибок конфигурации, LLM, ядра, хранилища и приложения. Статус: done
- `#[derive(Debug, Error)] pub enum ConfigError { Io { path: String, source: std::io::Error }, Parse { path: String, source: toml::de::Error }, Validation { field: &'static str, reason: String }, Contradiction(String) }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)] pub enum LlmError { Transport(String), Protocol(String), Timeout { phase: String, elapsed_ms: u64 }, Cancelled, BackendUnavailable(String), ContextOverflow { requested_tokens: Option<u32>, limit_tokens: Option<u32>, details: String }, UnsupportedCapability(String) }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)] pub enum CoreError { QueueOverloaded { priority: String, capacity: usize }, InvalidStateTransition { from: String, to: String }, Cancelled, Expired, CpuPool(String), ResourceRejected(String), MaxRestartsExceeded { max_restarts: u32 }, ApprovalsUnavailable, Llm(LlmError), Storage(String) }`
- `#[derive(Debug, Error)] pub enum StorageError { Sqlite(rusqlite::Error), Io(std::io::Error), WriterOverloaded { capacity: usize }, WriterClosed, MigrationChecksumMismatch { version: u32, expected: String, actual: String }, MissingCompileOption(String), NotFound { entity: &'static str, id: String }, Conflict(String) }`
- `#[derive(Debug, Error)] pub enum AppError { Config(ConfigError), Llm(LlmError), Core(CoreError), Storage(StorageError), Io(std::io::Error) }`

## src/config.rs — чтение и валидация конфигурации, разделение секретов. Статус: done
- `pub const DEFAULT_CONFIG_PATH: &str`
- `pub const DEFAULT_SECRETS_PATH: &str`
- `#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)] pub struct TokenBudget { pub input: u32, pub output: u32, pub reasoning: u32, pub tool_result: u32, pub total: u32 }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct AppConfig { pub llm: LlmConfig, pub limits: LimitsConfig, pub cpu_pool: CpuPoolConfig, pub storage: StorageConfig, pub telemetry: TelemetryConfig, pub paths: PathsConfig }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct LlmConfig { pub base_url: String, pub declared_ctx: u32, pub profile: String, pub model_gguf_path: Option<PathBuf>, pub llama_server_exe: Option<PathBuf>, pub connect_timeout_ms: u64, pub read_timeout_ms: u64, pub overall_timeout_ms: u64, pub cancel_grace_timeout_ms: u64, pub max_sse_event_bytes: usize, pub max_response_bytes: usize }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct LimitsConfig { pub admission_queue_capacity: usize, pub control_queue_capacity: usize, pub active_interactive_queue_capacity: usize, pub user_queue_capacity: usize, pub speculative_queue_capacity: usize, pub background_queue_capacity: usize, pub aging_promote_after_streak: u32, pub max_bg_restarts_without_progress: u32, pub max_tool_steps: u32, pub max_identical_failed_args: u32, pub max_tool_result_bytes: usize, pub max_input_tokens: u32, pub max_output_tokens: u32, pub max_reasoning_tokens: u32, pub max_tool_result_tokens: u32, pub total_budget_tokens: u32, pub tokio_worker_threads: usize }`
- `impl LimitsConfig { pub fn default_token_budget(&self) -> TokenBudget; }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct CpuPoolConfig { pub short_workers: usize, pub heavy_workers: usize, pub short_queue_capacity: usize, pub heavy_queue_capacity: usize }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct StorageConfig { pub db_path: PathBuf, pub writer_queue_capacity: usize, pub reader_pool_size: usize, pub busy_timeout_ms: u64, pub enable_wal: bool, pub wal_autocheckpoint_pages: u32, pub max_wal_size_bytes: u64 }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct TelemetryConfig { pub log_level: String, pub log_dir: PathBuf, pub log_prompts: bool }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct PathsConfig { pub cache_dir: PathBuf, pub compatibility_doc_path: PathBuf }`
- `#[derive(Clone, Default, Deserialize, PartialEq, Eq)] pub struct SecretsConfig { pub llm_api_key: Option<String>, pub telegram_bot_token: Option<String> }`
- `#[derive(Debug, Clone)] pub struct LoadedConfig { pub config_path: PathBuf, pub app: AppConfig, pub secrets: SecretsConfig }`
- `impl AppConfig { pub fn load(explicit_path: Option<&Path>, secrets_path: Option<&Path>) -> Result<LoadedConfig, ConfigError>; pub fn validate(&self) -> Result<(), ConfigError>; pub fn to_effective_non_secret_toml(&self) -> Result<String, toml::ser::Error>; }`
- `impl SecretsConfig { pub fn validate(&self) -> Result<(), ConfigError>; }`

## src/core/mod.rs — точка входа модуля `core` и `CoreHandle`. Статус: done
- `pub mod cpu_pool; pub mod entity_lock; pub mod events; pub mod orchestrator; pub mod priority_queue; pub mod request; pub mod resources; pub mod shutdown;`
- `#[derive(Clone)] pub struct CoreHandle`
- `impl CoreHandle { pub fn new(scheduler: Arc<LlmScheduler>, storage: StorageDb, cpu_pool: CpuPool, limits: LimitsConfig, request_timeout: Duration) -> Self; pub fn register_skill(&self, skill: Arc<dyn Skill>); pub fn entity_locks(&self) -> &EntityLockManager; pub fn cpu_pool(&self) -> &CpuPool; pub fn storage(&self) -> &StorageDb; pub fn owned_children(&self) -> &OwnedChildRegistry; pub async fn submit(&self, msg: InboundMessage) -> Result<RequestHandle, CoreError>; pub async fn submit_with_options(&self, msg: InboundMessage, priority: Priority, coalesce_key: Option<String>, enable_thinking: Option<bool>) -> Result<RequestHandle, CoreError>; pub fn cancel(&self, target: CancelTarget); pub async fn decide_approval(&self, _decision: ApprovalDecision) -> Result<(), CoreError>; pub fn subscribe(&self) -> broadcast::Receiver<UiEvent>; pub async fn shutdown(&self) -> Result<ShutdownReport, CoreError>; }`
- Каналы: `tokio::sync::broadcast::channel(admission_queue_capacity.max(64))` для `UiEvent`; `tokio::sync::mpsc::channel(control_queue_capacity.max(16))` для control-пути отмены.

## src/core/request.rs — `RequestContext`, Uuid v7 IDs, `Priority`, `InboundMessage`, автомат `RequestState`. Статус: done
- `RequestId`, `SessionId`, `UserId`, `GenerationId`, `OperationId`, `JobId`, `VoiceSessionId`
- `Channel`, `Priority`, `AudioFormat`, `VoiceMeta`, `InboundMessage`, `CancelTarget`, `RequestState`, `OperationOutcome`, `ToolLoopBudget`, `TextSource`, `RequestOutcome`, `RequestHandle`, `RequestContext`

## src/core/events.rs — типизированные события конвейера (`UiEvent`, `VoiceState`, `WakeSource`, реэкспорт `ResponseSegment`). Статус: done
- `pub use crate::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};`
- `VoiceState`, `WakeSource`, `SystemLevel`, `UiEvent`

## src/core/priority_queue.rs — пятиклассовая приоритетная очередь с aging/fairness, coalescing и мгновенной отменой. Статус: done
- `QueueCapacities`, `EnqueueOutcome<T>`, `QueueClassMetrics`, `QueuedItem<T>`, `PrioritySchedulerQueue<T>`

## src/core/cpu_pool.rs — ограниченный пул CPU-потоков (`Short` / `Heavy`) с кооперативной и непрерываемой отменой. Статус: done
- `CpuTaskClass`, `CpuPool`

## src/core/resources.rs — контроль допуска задач по системной RAM и RSS процесса. Статус: done
- `ResourceLimits`, `ResourceSnapshot`, `ResourceGovernor`

## src/core/entity_lock.rs — внутрипроцессная сериализация сущностей по ключу и ревизии со стабильным порядком блокировки. Статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub struct EntityKey { pub namespace: String, pub entity_id: String }`
- `pub struct EntityLockGuard` (`key`, `current_revision`, `verify_expected`, `sync_and_verify_db_revision`, `advance_revision`, `set_revision`, `release_before_approval`)
- `pub struct MultiEntityLockGuard` (`get`, `get_mut`, `keys_in_lock_order`, `advance_all`)
- `#[derive(Clone, Default)] pub struct EntityLockManager` (`new`, `lock_one`, `lock_many`, `execute_versioned_db_mutation`)

## src/core/orchestrator.rs — оркестратор жизненного цикла запроса и явных шагов tool loop. Статус: done
- `#[derive(Clone)] pub struct Orchestrator`
- `impl Orchestrator { pub fn new(scheduler: Arc<LlmScheduler>, storage: StorageDb, policy: SecurityPolicy, gate: PassThroughGate, limits: LimitsConfig, ui_tx: broadcast::Sender<UiEvent>) -> Self; pub fn register_skill(&self, skill: Arc<dyn Skill>); pub fn get_skill(&self, name: &str) -> Option<Arc<dyn Skill>>; pub async fn run_request(&self, ctx: RequestContext, identity: IdentityContext, enable_thinking: Option<bool>) -> RequestOutcome; }`

## src/core/shutdown.rs — последовательное завершение работы без убийства внешнего `llama-server`. Статус: done
- `#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] pub struct ShutdownReport { pub admission_closed: bool, pub cancelled_background_requests: usize, pub marked_incomplete_requests: usize, pub marked_incomplete_operations: usize, pub terminated_owned_processes: usize, pub writer_closed: bool }`
- `#[derive(Clone, Default)] pub struct OwnedChildRegistry` (`new`, `register_owned_child`, `terminate_all_owned`)
- `pub async fn mark_incomplete_records_on_shutdown(storage: &StorageDb) -> Result<(usize, usize), CoreError>`

## src/security/mod.rs, src/security/identity.rs, src/security/approvals.rs, src/security/policy.rs — базовая политика безопасности. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum TrustSource { OwnerAuthenticated, LocalProcess, UntrustedExternalContent, SkillInstruction }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct IdentityContext { pub user: UserId, pub channel: Channel, pub session: Option<SessionId>, pub trust_source: TrustSource, pub granted_capabilities: BTreeSet<Capability> }`
- `impl IdentityContext { pub fn owner_read_only(user: UserId, channel: Channel, session: Option<SessionId>) -> Self; pub fn empty(user: UserId, channel: Channel, session: Option<SessionId>, trust_source: TrustSource) -> Self; pub fn with_capabilities(user: UserId, channel: Channel, session: Option<SessionId>, trust_source: TrustSource, granted: impl IntoIterator<Item = Capability>) -> Self; pub fn has_capability(&self, cap: &Capability) -> bool; pub fn try_grant_from_source(&mut self, caller_source: TrustSource, cap: Capability) -> Result<(), PolicyError>; }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum ApprovalVote { Approve, Reject }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ApprovalDecision { pub operation: OperationId, pub user: UserId, pub vote: ApprovalVote, pub nonce: Uuid, pub decided_at: jiff::Timestamp }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub enum Capability { ReadLocalState, ReadWiki, WriteWiki, DeleteWiki, NetworkSearch, NetworkFetch, ExecuteMutatingSkill, NotifyExternal }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ApprovalRequired { pub capability: Capability, pub target_summary: String, pub arguments_hash_sha256: String, pub effect_summary: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct Denied { pub capability: Capability, pub reason: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum PolicyDecision { Allow, ApprovalRequired(ApprovalRequired), Denied(Denied) }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)] pub enum PolicyError { Denied { capability: Capability, reason: String }, ApprovalRequiredBlocked { capability: Capability, summary: String }, UntrustedPolicyModification { source: TrustSource } }`
- `#[derive(Debug, Clone, Default)] pub struct SecurityPolicy` (`stage1_read_only`, `compute_args_sha256`, `evaluate`, `enforce_stage1`)

## src/skills/mod.rs, src/skills/types.rs, src/skills/gate.rs — канонические типы сегментов ответа, трейт `Skill` и временный `PassThroughGate`. Статус: partial (расширяется на этапе 5A/5B)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum VerificationState { Unverified, Assumption, Supported, Disputed }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SpeechPolicy { LowRiskStreaming, VerifyBeforeSpeak, TextOnly }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ResponseSegment { pub request: RequestId, pub generation: GenerationId, pub sequence: u32, pub text: String, pub verification_state: VerificationState, pub speech_policy: SpeechPolicy }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SkillRiskClass { ReadOnly, MutatingRequiresApproval }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SkillDescriptor { pub name: String, pub description: String, pub required_capability: Capability, pub risk_class: SkillRiskClass, pub read_only: bool, pub parameters_json_schema: Value }`
- `#[derive(Debug, Clone)] pub struct SkillContext { pub request_id: RequestId, pub operation_id: OperationId, pub user_id: UserId, pub session_id: SessionId, pub cancel_token: CancellationToken }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SkillExecutionOutput { pub content: String, pub contains_external_claims: bool }`
- `pub trait Skill: Send + Sync { fn descriptor(&self) -> &SkillDescriptor; fn validate_args(&self, raw_json: &str) -> Result<Value, String>; fn execute<'a>(&'a self, validated_args: Value, ctx: SkillContext) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>>; }`
- `pub struct EchoReadOnlyTestSkill`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum GateMode { LowRiskConversational, FactualWithSourcesOrCitations, CodeOrStructuredText }`
- `#[derive(Debug, Clone, Default)] pub struct PassThroughGate` (`new_demo_profile`, `filter_segment`)

## src/telemetry/*, src/llm/*, src/storage/*, src/adapters/* — модули телеметрии, LLM, SQLite и CLI (`ask` работает через `CoreHandle`). Статус: done
## tests/llm_stream_tests.rs, tests/stage1a_core_and_storage_tests.rs, tests/stage1b_control_loop_tests.rs — интеграционные тесты этапов 0, 1A и 1B. Статус: done

---

## Планируемые файлы следующих частей (`planned`)
- Части 2A: `src/wiki/mod.rs`, `src/wiki/models.rs`, `src/wiki/ingest.rs`, `src/wiki/provenance.rs`, `src/wiki/stemmer.rs`, `src/wiki/retriever.rs`, миграция `migrations/0002_wiki_core.sql`.
- Следующих этапов: `src/storage/backup.rs`, `src/llm/prompt_builder.rs`, `src/llm/token_budget.rs`, `src/wiki/*` (2B), `src/web/*`, `src/skills/*` (5A/5B), `src/jobs/*`, `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `src/voice/*`.
- `planned (вне v1, кода нет)`: почта, соцсети, другие мессенджеры.