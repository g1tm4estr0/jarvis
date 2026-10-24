<!-- docs/FILE_MAP.md -->
# FILE_MAP (обновлено: этап 1A / done-1a)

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

## src/core/mod.rs — точка входа модуля `core` (в 1A — типы, очереди и пулы; в 1B добавляется `CoreHandle`, `orchestrator`, `shutdown`). Статус: partial
- `pub mod cpu_pool;`
- `pub mod events;`
- `pub mod priority_queue;`
- `pub mod request;`
- `pub mod resources;`

## src/core/request.rs — `RequestContext`, Uuid v7 IDs, `Priority`, `InboundMessage`, автомат `RequestState`. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub struct RequestId(pub Uuid)` (аналогично `SessionId`, `UserId`, `GenerationId`, `OperationId`, `JobId`, `VoiceSessionId` с методами `new_v7()`, `from_uuid(Uuid)`, `as_uuid(&self) -> Uuid`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)] pub enum Channel { Voice, WebUi, Overlay, Telegram, Cli, Scheduler }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub enum Priority { Control, ActiveInteractive, User, Speculative, Background }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum AudioFormat { Pcm16le, F32le }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct VoiceMeta { pub sample_rate: u32, pub channels: u8, pub device_name: Option<String>, pub format: AudioFormat }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct InboundMessage { pub channel: Channel, pub user: UserId, pub session: Option<SessionId>, pub text: String, pub raw_text: Option<String>, pub voice: Option<VoiceMeta>, pub received_at: jiff::Timestamp }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)] pub enum CancelTarget { Request(RequestId), CurrentInteractive(UserId), Operation(OperationId) }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)] pub enum RequestState { Received, Queued, Preparing, WaitingForLlm, Generating, WaitingForTool, AwaitingApproval, Verifying, Responding, Completed, Cancelled, Failed, Expired }`
- `impl RequestState { pub fn as_str(self) -> &'static str; pub fn is_terminal(self) -> bool; pub fn can_transition_to(self, next: RequestState) -> bool; pub fn transition(&mut self, request_id: RequestId, next: RequestState) -> Result<bool, CoreError>; }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum OperationOutcome { Succeeded, Failed, Partial, UnknownOutcome }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct ToolLoopBudget { pub max_steps: u32, pub steps_used: u32, pub max_identical_failed_args: u32, pub max_tool_result_bytes: usize }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum TextSource { DirectText { text: String }, VoiceTranscript { text: String, raw_text: Option<String>, meta: VoiceMeta } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct RequestOutcome { pub request_id: RequestId, pub final_state: RequestState, pub response_text: Option<String>, pub operations: Vec<OperationId>, pub error: Option<CoreError> }`
- `pub struct RequestHandle { pub id: RequestId, pub rx: oneshot::Receiver<RequestOutcome> }`
- `#[derive(Debug, Clone)] pub struct RequestContext { pub request_id: RequestId, pub user_id: UserId, pub channel: Channel, pub session_id: SessionId, pub priority: Priority, pub received_at: jiff::Timestamp, pub deadline: Instant, pub cancel_token: CancellationToken, pub token_budget: TokenBudget, pub tool_budget: ToolLoopBudget, pub source: TextSource, pub operations: Vec<OperationId>, pub state: RequestState }`
- `impl RequestContext { pub fn from_inbound(msg: InboundMessage, priority: Priority, timeout: Duration, token_budget: TokenBudget, tool_budget: ToolLoopBudget, parent_cancel: Option<&CancellationToken>) -> Self; pub fn transition_to(&mut self, next: RequestState) -> Result<bool, CoreError>; pub fn check_deadline_and_cancel(&mut self) -> Result<(), CoreError>; pub fn spawn_operation_id(&mut self) -> OperationId; pub fn attach_operation(&mut self, op_id: OperationId); }`

## src/core/events.rs — типизированные события конвейера (`UiEvent`, `VoiceState`, `WakeSource`, `ResponseSegment`). Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum VoiceState { Disabled, Standby, SpeechDetected, WakeScanning, WakeConfirmed, CapturingQuery, Finalizing, Thinking, Speaking, Training, DeviceError }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum WakeSource { AsrText, Oww, Both }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SystemLevel { Info, Warn, Error }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum VerificationState { Unverified, Assumption, Supported, Disputed }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SpeechPolicy { LowRiskStreaming, VerifyBeforeSpeak, TextOnly }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ResponseSegment { pub request: RequestId, pub generation: GenerationId, pub sequence: u32, pub text: String, pub verification_state: VerificationState, pub speech_policy: SpeechPolicy }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum UiEvent { VoiceState { state: VoiceState, at: jiff::Timestamp }, WakeDetected { voice_session: VoiceSessionId, source: WakeSource }, PartialTranscript { voice_session: VoiceSessionId, revision: u32, text: String }, RequestAccepted { request: RequestId, channel: Channel }, RequestState { request: RequestId, state: RequestState }, ResponseSegment(ResponseSegment), ApprovalRequested { operation: OperationId, summary: String }, OperationResult { operation: OperationId, outcome: OperationOutcome }, System { level: SystemLevel, message: String } }`

## src/core/priority_queue.rs — пятиклассовая приоритетная очередь с aging/fairness, coalescing и мгновенной отменой. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct QueueCapacities { pub control: usize, pub active_interactive: usize, pub user: usize, pub speculative: usize, pub background: usize }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub enum EnqueueOutcome<T> { Enqueued, Coalesced { replaced: T }, DiscardedOldest { discarded: T }, DeferredRetry { retry_after_ms: u64 } }`
- `#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] pub struct QueueClassMetrics { pub len: usize, pub capacity: usize, pub total_enqueued: u64, pub total_dequeued: u64, pub total_cancelled_purged: u64, pub total_rejected_or_deferred: u64, pub total_coalesced_or_discarded: u64, pub max_wait_ms: u64, pub last_wait_ms: u64 }`
- `#[derive(Debug, Clone)] pub struct QueuedItem<T> { pub request_id: RequestId, pub user_id: UserId, pub operation_id: Option<OperationId>, pub priority: Priority, pub coalesce_key: Option<String>, pub enqueued_at: Instant, pub cancel_token: CancellationToken, pub payload: T }`
- `pub struct PrioritySchedulerQueue<T>`
- `impl<T> PrioritySchedulerQueue<T> { pub fn new(capacities: QueueCapacities, aging_promote_after_streak: u32) -> Self; pub fn from_limits(limits: &LimitsConfig) -> Self; pub fn enqueue(&mut self, request_id: RequestId, user_id: UserId, operation_id: Option<OperationId>, priority: Priority, coalesce_key: Option<String>, cancel_token: CancellationToken, payload: T) -> Result<EnqueueOutcome<T>, CoreError>; pub fn cancel(&mut self, target: CancelTarget) -> usize; pub fn purge_cancelled(&mut self) -> usize; pub fn pop_next(&mut self) -> Option<QueuedItem<T>>; pub fn has_pending_user_work(&mut self) -> bool; pub fn metrics(&self, priority: Priority) -> QueueClassMetrics; pub fn total_len(&self) -> usize; }`

## src/core/cpu_pool.rs — ограниченный пул CPU-потоков (`Short` / `Heavy`) с кооперативной и непрерываемой отменой. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum CpuTaskClass { Short, Heavy }`
- `#[derive(Clone)] pub struct CpuPool`
- `impl CpuPool { pub fn new(cfg: CpuPoolConfig) -> Result<Self, CoreError>; pub fn active_workers(&self, class: CpuTaskClass) -> usize; pub fn queued_tasks(&self, class: CpuTaskClass) -> usize; pub async fn run_cooperative<F, R>(&self, class: CpuTaskClass, cancel: CancellationToken, work: F) -> Result<R, CoreError>; pub async fn run_uninterruptible_native<F, R>(&self, class: CpuTaskClass, cancel: CancellationToken, work: F) -> Result<R, CoreError>; }`
- Каналы: `tokio::sync::mpsc::channel(short_queue_capacity)` и `tokio::sync::mpsc::channel(heavy_queue_capacity)`.

## src/core/resources.rs — контроль допуска задач по системной RAM и RSS процесса. Статус: done
- `pub const DEFAULT_MIN_AVAILABLE_SYSTEM_RAM_BYTES: u64`
- `pub const DEFAULT_MAX_PROCESS_RSS_BYTES: u64`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct ResourceLimits { pub min_available_system_ram_bytes: u64, pub max_process_rss_bytes: u64 }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct ResourceSnapshot { pub available_system_ram_bytes: Option<u64>, pub process_rss_bytes: Option<u64> }`
- `#[derive(Debug, Clone)] pub struct ResourceGovernor`
- `impl ResourceGovernor { pub fn new(limits: ResourceLimits) -> Self; pub fn limits(&self) -> ResourceLimits; pub fn check_admission_with_snapshot(&self, priority: Priority, snapshot: ResourceSnapshot) -> Result<(), CoreError>; pub fn check_admission(&self, priority: Priority) -> Result<(), CoreError>; }`

## src/telemetry/mod.rs — инициализация `tracing` и ротации логов. Статус: done
- `pub struct TelemetryGuard { pub _file_guard: Option<WorkerGuard> }`
- `pub fn init_telemetry(cfg: &TelemetryConfig) -> Result<TelemetryGuard, AppError>`

## src/telemetry/metrics.rs — задержки, токены и ресурсные метрики LLM-вызова. Статус: done
- `WarmupState`, `CancellationTimings`, `LlmCallMetrics`, `CallMetricsCollector`, `has_completed_utterance`, `sample_current_process_rss_bytes`, `sample_gpu_vram_used_bytes`

## src/telemetry/trace.rs — корреляция событий и отслеживание 4 фаз отмены. Статус: done
- `CancelPhase`, `CancelTracker`, `log_call_metrics`

## src/llm/mod.rs — точка входа модуля `llm` и трейт `LlmBackend`. Статус: done
- `pub type LlmEventStream = Pin<Box<dyn Stream<Item = Result<LlmEvent, LlmError>> + Send>>;`
- `pub trait LlmBackend: Send + Sync { fn stream(&self, req: LlmRequest, cancel: CancellationToken) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>; }`

## src/llm/capabilities.rs — проверенные возможности backend. Статус: done
## src/llm/protocol.rs — `LlmRequest`, `LlmEvent` и сборка фрагментированных `ToolCallDelta`. Статус: done
## src/llm/output_parser.rs — разделение `content`/`reasoning_content` и удержание тегов `<think>`. Статус: done
## src/llm/client.rs — долгоживущий HTTP/SSE-клиент, дедлайны, отмена, проверка `/slots`. Статус: done

## src/llm/scheduler.rs — единственный владелец LLM permit (`LlmPermitGate` + приоритетный `LlmScheduler`). Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SlotProfile { ProfileA, ProfileB }`
- `#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] pub struct SchedulerStats { pub active_requests: usize, pub waiting_requests: usize, pub preempted_background_steps: u64, pub abort_restart_overhead_ms: u64, pub rejected_due_to_no_progress: u64 }`
- `pub struct LlmPermitGate`
- `pub struct LlmScheduler`
- `impl LlmScheduler { pub fn new(backend: Arc<dyn LlmBackend>, limits: &LimitsConfig, profile: SlotProfile) -> Self; pub fn with_llama_client(client: LlamaHttpClient, limits: &LimitsConfig, profile: SlotProfile) -> Self; pub fn select_slot_for(&self, priority: Priority) -> u32; pub fn should_yield_background_step(&self) -> bool; pub fn stats(&self) -> SchedulerStats; pub fn cancel(&self, target: CancelTarget); pub async fn execute_scheduled<F>(&self, request_id: RequestId, user_id: UserId, priority: Priority, coalesce_key: Option<String>, restart_count: u32, req: LlmRequest, cancel: CancellationToken, on_event: F) -> Result<LlmCallMetrics, CoreError> where F: FnMut(&LlmEvent) + Send; }`
- Ресурсы: `tokio::sync::Semaphore(1)`, `PrioritySchedulerQueue`.

## src/storage/mod.rs — точка входа модуля `storage`. Статус: done
- `pub mod db;`
- `pub mod migrations;`
- `pub mod outbox;`
- `pub mod repositories;`

## src/storage/migrations.rs — применение и проверка схемы SQLite, проверка `ENABLE_FTS5` (ADR-0001). Статус: done
- `pub struct MigrationSpec { pub version: u32, pub name: &'static str, pub sql: &'static str }`
- `pub const MIGRATIONS: &[MigrationSpec]`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct AppliedMigrationRecord { pub version: u32, pub name: String, pub checksum_sha256: String, pub applied_at: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct MigrationReport { pub applied_versions: Vec<u32>, pub current_version: u32, pub fts5_enabled: bool }`
- `pub fn compute_sql_sha256(sql: &str) -> String`
- `pub fn check_fts5_enabled(conn: &Connection) -> Result<bool, StorageError>`
- `pub fn list_sqlite_compile_options(conn: &Connection) -> Result<Vec<String>, StorageError>`
- `pub fn apply_migrations(conn: &mut Connection) -> Result<MigrationReport, StorageError>`
- `pub fn list_applied_migrations(conn: &Connection) -> Result<Vec<AppliedMigrationRecord>, StorageError>`

## src/storage/db.rs — выделенный writer-поток, пул readers, WAL и checkpoint control. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct WalCheckpointStats { pub busy: i32, pub log_frames: i32, pub checkpointed_frames: i32 }`
- `#[derive(Clone)] pub struct StorageDb`
- `impl StorageDb { pub fn open(cfg: StorageConfig) -> Result<Self, StorageError>; pub fn config(&self) -> &StorageConfig; pub fn migration_report(&self) -> &MigrationReport; pub async fn execute_write<F, R>(&self, f: F) -> Result<R, StorageError>; pub async fn execute_read<F, R>(&self, f: F) -> Result<R, StorageError>; pub async fn wal_checkpoint(&self, truncate: bool) -> Result<WalCheckpointStats, StorageError>; pub async fn shutdown(&self) -> Result<(), StorageError>; }`
- Каналы: `tokio::sync::mpsc::channel(writer_queue_capacity)`, `tokio::sync::Semaphore(reader_pool_size)`.

## src/storage/repositories.rs — типизированные операции чтения/записи таблиц этапа 1A. Статус: done
- Структуры: `SessionRecord`, `RequestRecord`, `OperationRecord`, `OperationEventRecord`, `ApprovalRecord`, `DurableJobStubRecord`
- Функции: `upsert_session_tx`, `insert_request_from_context_tx`, `update_request_state_tx`, `get_request_by_id`, `insert_operation_tx`, `append_operation_event_tx`, `complete_operation_tx`, `get_operation_by_id`, `list_operation_events`, `insert_approval_tx`, `upsert_durable_job_stub_tx`, `get_durable_job_stub`

## src/storage/outbox.rs — транзакционная очередь отложенной публикации. Статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OutboxMessage { pub outbox_id: String, pub topic: String, pub entity_id: String, pub payload_json: String, pub status: String, pub attempts: u32, pub next_attempt_at: String, pub last_error: Option<String>, pub created_at: String, pub updated_at: String }`
- Функции: `enqueue_outbox_tx`, `fetch_ready_outbox`, `mark_outbox_published_tx`, `mark_outbox_retry_tx`

## src/adapters/mod.rs и src/adapters/cli.rs — CLI (`config`, `doctor`, `ask`). Статус: done
## tests/llm_stream_tests.rs — интеграционные тесты SSE-потока. Статус: done
## tests/stage1a_core_and_storage_tests.rs — тесты автоматов, очередей, `LlmScheduler`, `CpuPool` и `StorageDb`. Статус: done

---

## Планируемые файлы следующих частей (`planned`)
- Части 1B: `src/core/orchestrator.rs`, `src/core/shutdown.rs`, расширение `src/core/mod.rs` (`CoreHandle`), `src/security/mod.rs`, `src/security/identity.rs`, `src/security/policy.rs`, `src/security/approvals.rs`, `src/skills/mod.rs`, `src/skills/types.rs`, `src/skills/gate.rs` (pass-through test double).
- Следующих этапов: `src/storage/backup.rs`, `src/llm/prompt_builder.rs`, `src/llm/token_budget.rs`, `src/wiki/*`, `src/web/*`, `src/skills/*`, `src/jobs/*`, `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `src/voice/*`.
- `planned (вне v1, кода нет)`: почта, соцсети, другие мессенджеры.