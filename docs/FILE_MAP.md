<!-- docs/FILE_MAP.md -->
## Корень
- `Cargo.toml` — workspace, пакет `jarvis`; features: `telegram`, `web-ui`, `voice`, `oww`, `semantic`, `tts-sidecar`; exclude: `tools/dep_probe`, `overlay/src-tauri`; bench: `wiki_retrieval_bench`. Статус: done.
- `rust-toolchain.toml` — `stable`, `x86_64-pc-windows-msvc`. Статус: done.
- `.gitignore`, `README.md`, `config/default.toml` — done.
- `migrations/0001_initial.sql`, `migrations/0002_wiki_core.sql`, `migrations/0003_wiki_fts5.sql`, `migrations/0004_jobs_and_telegram.sql` — done.

## src
- `src/lib.rs` — модули `adapters`, `config`, `core`, `error`, `jobs`, `llm`, `security`, `skills`, `storage`, `telemetry`, `web`, `wiki`. Статус: done.
- `src/main.rs` — точка входа бинарника и Tokio runtime. Статус: done.
- `src/error.rs` — `ConfigError`, `LlmError`, `CoreError`, `StorageError`, `AppError` (включая `Web(#[from] WebError)`, `Job(#[from] JobError)`, `Telegram(#[from] TelegramError)`). Статус: done.
- `src/config.rs` — `AppConfig { llm, limits, cpu_pool, storage, wiki, web, jobs: JobsConfig (#[serde(default)]), telegram: TelegramConfig (#[serde(default)]), telemetry, paths }`, `SecretsConfig`, `LoadedConfig`; `load`, `validate`, `to_effective_non_secret_toml`; `SecretsConfig::validate`. Статус: done.

## Core
- `src/core/mod.rs` — `CoreHandle` (`new`, `register_skill`, `approval_manager`, `entity_locks`, `cpu_pool`, `storage`, `owned_children`, `submit`, `submit_with_options`, `submit_with_identity`, `cancel`, `decide_approval`, `decide_approval_with_source`, `subscribe`, `shutdown`). Статус: done.
- `src/core/orchestrator.rs` — `Orchestrator` (`new`, `with_approval_manager`, `catalog`, `executor`, `register_skill`, `get_skill`, `run_request`). Статус: done.
- `src/core/request.rs`, `src/core/events.rs`, `src/core/priority_queue.rs`, `src/core/cpu_pool.rs`, `src/core/resources.rs`, `src/core/entity_lock.rs`, `src/core/shutdown.rs` — статус: done.

## Security (Этап 1B + 5B — done)

## src/security/mod.rs — фасад подсистемы безопасности, контекста субъекта, политики прав и точных подтверждений, статус: done
- `pub mod approvals; pub mod identity; pub mod policy;`
- Реэкспорт публичных типов и функций из `approvals`, `identity`, `policy`.

## src/security/approvals.rs — точные одноразовые подтверждения `ApprovalPayload`, предпросмотр `ApprovalPreview` и `ApprovalManager` (п. 5 `5.md`, N10), статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum ApprovalVote { Approve, Reject }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ApprovalDecision { pub operation: OperationId, pub user: UserId, pub vote: ApprovalVote, pub decided_at: jiff::Timestamp, pub nonce: Uuid }` (`pub fn new(...) -> Self`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum ApprovalChannelSource { WebOrOverlayButton, TelegramCallback, VoiceConfirmation { voice_session: VoiceSessionId } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)] pub struct ApprovalPreview { pub recipient: Option<String>, pub target_path: Option<String>, pub diff_preview: Option<String>, pub scheduled_time: Option<String>, pub timezone: Option<String>, pub effect_summary: String }` (`pub fn format_human_summary(&self, tool_id: &str, tool_version: &str) -> String`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ApprovalPayload { pub user_id: UserId, pub operation_id: OperationId, pub tool_id: String, pub tool_version: String, pub capability: Capability, pub side_effect_class: SideEffectClass, pub approval_requirement: ApprovalRequirement, pub is_reversible_low_risk: bool, pub resolved_targets: Vec<ResolvedTarget>, pub canonical_args_json: String, pub canonical_args_hash: String, pub expected_resource_revision: Option<String>, pub content_attachment_hashes: BTreeMap<String, String>, pub preview: ApprovalPreview, pub originating_voice_session: Option<VoiceSessionId>, pub expires_at: jiff::Timestamp, pub nonce: Uuid, pub exact_operation_hash: String }`
  - `pub fn new(...) -> Self`
  - `pub fn allows_voice_confirmation(&self) -> bool`
  - `pub fn compute_exact_operation_hash(&self) -> String`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct PostApprovalCheckInput { pub current_targets: Vec<ResolvedTarget>, pub current_validated_args: Value, pub current_resource_revision: Option<String>, pub current_content_hashes: BTreeMap<String, String>, pub current_preview: ApprovalPreview }`
- `#[derive(Clone)] pub struct ApprovalManager`
  - `pub fn new(default_ttl: Duration, voice_ttl: Duration) -> Self`
  - `pub fn default_ttl(&self) -> Duration`
  - `pub fn voice_ttl(&self) -> Duration`
  - `pub fn register_pending(&self, payload: ApprovalPayload) -> oneshot::Receiver<ApprovalDecision>`
  - `pub fn get_pending_payload(&self, operation_id: OperationId) -> Option<ApprovalPayload>`
  - `pub fn remove_pending(&self, operation_id: OperationId) -> Option<ApprovalPayload>`
  - `pub fn decide_with_source(&self, decision: ApprovalDecision, source: ApprovalChannelSource) -> Result<ApprovalPayload, CoreError>`
  - `pub fn decide(&self, decision: ApprovalDecision) -> Result<ApprovalPayload, CoreError>`
  - `pub fn verify_post_approval_integrity(&self, approved: &ApprovalPayload, current: &PostApprovalCheckInput, identity: &IdentityContext, policy: &SecurityPolicy) -> Result<(), CoreError>`
- `pub fn canonicalize_json_value(value: &Value) -> String`
- `pub fn canonicalize_json_str(raw_json: &str) -> String`
- `pub fn sha256_hex(bytes: &[u8]) -> String`

## Storage / Telemetry / LLM / Wiki / Web
- `src/storage/mod.rs` — `pub mod db; pub mod migrations; pub mod outbox; pub mod repositories; pub use db::StorageDb;`. Статус: done.
- `src/storage/migrations.rs` — `MIGRATIONS` (версии 1..=4, включая `0004_jobs_and_telegram`). Статус: done.
- `src/storage/repositories.rs` — `SessionRecord`, `RequestRecord`, `OperationRecord`, `OperationEventRecord`, `ApprovalRecord`, `DurableJobStubRecord`; `upsert_session_tx`, `insert_request_from_context_tx`, `update_request_state_tx`, `get_request_by_id`, `insert_operation_tx`, `append_operation_event_tx`, `complete_operation_tx` (защита инварианта N4 от перезаписи `succeeded`), `get_operation_by_id`, `list_operation_events`, `insert_approval_tx`, `update_approval_status_tx`, `get_approval_by_operation_id`, `upsert_durable_job_stub_tx`, `get_durable_job_stub`. Статус: done.
- `src/llm/mod.rs` — `pub mod capabilities; pub mod client; pub mod output_parser; pub mod prompt_builder; pub mod protocol; pub mod scheduler; pub mod token_budget; pub type LlmEventStream; pub trait LlmBackend`. Статус: done.
- `src/storage/*`, `src/telemetry/*`, `src/llm/*`, `src/wiki/*`, `src/web/*` — статус: done.

## Skills (Этап 5A + 5B + 6 — done)

## src/skills/mod.rs — фасад подсистемы навыков, каталога, исполнителя, жизненного цикла, верификатора и шлюза публикации, статус: done
- `pub mod builtin; pub mod catalog; pub mod executor; pub mod gate; pub mod lifecycle; pub mod types; pub mod verifier;`
- Реэкспорт всех публичных типов из `builtin`, `catalog`, `executor`, `gate`, `lifecycle`, `types`, `verifier`.

## src/skills/lifecycle.rs — конечный автомат жизненного цикла операции `OperationLifecycleState` и `OperationLifecycleTracker` (п. 4 `5.md`, N4), статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)] pub enum OperationLifecycleState { Draft, Resolved, AwaitingApproval, Approved, Executing, Succeeded, Failed, Partial, UnknownOutcome, Rejected, Expired, CancelledBeforeExecution }`
  - `pub fn as_str(self) -> &'static str`
  - `pub fn is_terminal(self) -> bool`
  - `pub fn is_committed_success(self) -> bool`
  - `pub fn can_transition_to(self, next: OperationLifecycleState) -> bool`
  - `pub fn to_operation_outcome(self) -> Option<OperationOutcome>`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OperationLifecycleStep { pub state: OperationLifecycleState, pub reason: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OperationLifecycleTracker { pub operation_id: OperationId, pub tool_id: String, pub state: OperationLifecycleState, pub history: Vec<OperationLifecycleStep> }`
  - `pub fn new_draft(operation_id: OperationId, tool_id: impl Into<String>) -> Self`
  - `pub fn transition(&mut self, next: OperationLifecycleState, reason: impl Into<String>) -> Result<OperationLifecycleState, SkillError>`
  - `pub fn apply_cancellation(&mut self, is_idempotent: bool) -> OperationLifecycleState`

## src/skills/verifier.rs — детерминированный верификатор утверждений и результатов действий `ClaimVerifier` (п. 7 `5.md`, N11, N12), статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct KnownSourceRecord { pub source_id: String, pub exact_revision: Option<String>, pub exact_date: Option<String>, pub is_superseded: bool, pub is_private_restricted: bool, pub text_excerpt: String }`
- `#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] pub struct VerificationContext { pub known_sources: Vec<KnownSourceRecord>, pub executed_operations: Vec<SkillExecutionResult>, pub unverified_or_rejected_tool_args: Vec<String>, pub forbidden_disclosure_patterns: Vec<String> }`
  - `pub fn record_skill_result(&mut self, result: SkillExecutionResult)`
  - `pub fn record_rejected_or_unverified_args(&mut self, summary_or_arg: impl Into<String>)`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum VerificationViolation { FabricatedOrMissingSourceId { source_id: String }, NonSucceededOperationClaimedAsDone { operation_id: String, actual_outcome: String }, ExactMetadataMismatch { field: String, expected: String, found: String }, SupersededClaimUsedAsCurrent { source_id: String }, DisclosurePolicyExceeded { matched_pattern: String }, UnverifiedToolArgsPresent { detail: String }, InsufficientEvidenceOverlap { segment_preview: String } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct VerificationReport { pub verification_state: VerificationState, pub violations: Vec<VerificationViolation>, pub cited_source_ids: Vec<String>, pub claims_action_completed: bool }` (`pub fn is_clean_supported(&self) -> bool`)
- `#[derive(Debug, Clone, Default)] pub struct ClaimVerifier`
  - `pub fn new() -> Self`
  - `pub fn verify_segment(&self, segment_text: &str, ctx: &VerificationContext) -> VerificationReport`
  - `pub fn extract_cited_source_ids(text: &str) -> Vec<String>`
  - `pub fn text_claims_action_completed(text: &str) -> bool`

## src/skills/gate.rs — шлюз публикации `PublicationGate`, `ResponsePolicy` и `PassThroughGate` (п. 8 `5.md`, N13), статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum GateMode { LowRiskConversational, FactualWithSourcesOrCitations, CodeOrStructuredText }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum ResponsePolicy { LowRiskConversationalStreaming, EvidenceGatedFactual, ActionResultAfterObserved, HighImpactAfterVerification }`
- `#[derive(Debug, Clone, Default)] pub struct PassThroughGate` (`pub fn new_demo_profile() -> Self`, `pub fn filter_segment(...) -> Option<ResponseSegment>`, `pub fn filter_segment_verified(...) -> Option<ResponseSegment>`, `pub fn detect_mode(text: &str) -> GateMode`, `pub fn looks_like_citations_or_sources(text: &str) -> bool`, `pub fn looks_like_code_or_paths(text: &str) -> bool`)
- `#[derive(Debug, Clone, Default)] pub struct PublicationGate`
  - `pub fn new(verifier: ClaimVerifier) -> Self`
  - `pub fn verifier(&self) -> &ClaimVerifier`
  - `pub fn classify_policy(&self, raw_text: &str, explicit: Option<ResponsePolicy>) -> ResponsePolicy`
  - `pub fn evaluate_and_build_segment(&self, request: RequestId, generation: GenerationId, sequence: u32, raw_text: &str, explicit_policy: Option<ResponsePolicy>, verification_ctx: &VerificationContext) -> Option<ResponseSegment>`

## src/skills/types.rs, src/skills/catalog.rs, src/skills/builtin.rs, src/skills/executor.rs — статус: done
- В `JobsListPlaceholderSkill` добавлен `pub fn with_scheduler(scheduler: Arc<JobScheduler>) -> Self`.
- В `TelegramNotifyOwnerPlaceholderSkill` добавлен `pub fn with_dispatcher(dispatcher: Arc<TelegramUpdateDispatcher>) -> Self`.

## Jobs (Этап 6 — done)

## src/jobs/mod.rs — фасад домена фоновых задач и расписаний, статус: done
- `pub mod repository; pub mod scheduler; pub mod time; pub mod types;`
- Реэкспорт `JobRepository`, `JobDeliveryOutcome`, `JobNotificationSink`, `JobScheduler`, `RecoveryReport`, `TickReport`, функций `time::*` и типов `types::*`.

## src/jobs/types.rs — канонические типы расписаний, повторов и статусов исполнения (п. 4, 5 `6.md`, ADR-0003), статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub struct JobRunId(pub Uuid);` (`pub fn new_v7() -> Self`, `pub fn parse_str(s: &str) -> Result<Self, uuid::Error>`)
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct JobsConfig { pub default_timezone: String, pub tick_interval_ms: u64, pub lease_ttl_secs: u64, pub clock_jump_threshold_secs: i64, pub max_catchup_runs_limit: u32, pub max_active_jobs_per_user: usize }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)] pub enum WeekdaySpec { Mon, Tue, Wed, Thu, Fri, Sat, Sun }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum RecurrenceSpec { Once { local_datetime: String }, EveryInterval { every_seconds: u64 }, Daily { hour: u8, minute: u8, second: u8 }, Weekly { days: Vec<WeekdaySpec>, hour: u8, minute: u8, second: u8 } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum MisfirePolicy { Skip, FireOnceNow { max_lateness_secs: u64 }, CatchUpBounded { max_catchup_runs: u32 } }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum JobStatus { Active, Paused, Completed, Cancelled, Failed }` (`pub fn as_str(self) -> &'static str`, `pub fn parse_db(s: &str) -> Result<Self, JobError>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct StandingGrantScope { pub grant_id: String, pub allowed_action_kind: String, pub allowed_action_version: u32, pub remaining_runs: u32, pub expires_at_utc: i64 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum JobApprovalPolicy { PreApprovedLowRisk, RequireApprovalEveryRun, ScopedStandingGrant { scope: StandingGrantScope } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum JobActionSpec { Reminder { message: String, deliver_via_telegram: bool, deliver_via_voice: bool }, NotifyOwner { message: String, urgency: String }, SkillCall { skill_id: String, skill_version: String, args: Value, has_external_side_effect: bool } }` (`pub fn action_kind_str(&self) -> &'static str`, `pub fn has_external_side_effect(&self) -> bool`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct Job { pub job_id: JobId, pub owner: UserId, pub title: String, pub action: JobActionSpec, pub action_version: u32, pub timezone_iana: String, pub local_rule_text: String, pub recurrence: RecurrenceSpec, pub next_run_at_utc: Option<i64>, pub misfire_policy: MisfirePolicy, pub status: JobStatus, pub approval_policy: JobApprovalPolicy, pub created_at_utc: i64, pub updated_at_utc: i64 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct JobLease { pub lease_owner: String, pub lease_expires_at_utc: i64 }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum JobRunState { Leased, Executing, AwaitingApproval, Succeeded, Failed, SkippedMisfire, UnknownOutcome, Cancelled }` (`pub fn as_str(self) -> &'static str`, `pub fn parse_db(s: &str) -> Result<Self, JobError>`, `pub fn is_terminal(self) -> bool`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct JobRun { pub run_id: JobRunId, pub job_id: JobId, pub scheduled_for_utc: i64, pub attempt: u32, pub lease: Option<JobLease>, pub execution_state: JobRunState, pub has_external_side_effect: bool, pub result_reference: Option<String>, pub error_message: Option<String>, pub started_at_utc: i64, pub finished_at_utc: Option<i64> }`
- `#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)] pub struct DeliveryDedupKey { pub job_id: JobId, pub scheduled_for_utc: i64, pub channel: Channel }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct DeliveryRecord { pub key: DeliveryDedupKey, pub run_id: JobRunId, pub provider_message_ref: Option<String>, pub delivered_at_utc: i64 }`
- `#[derive(Debug, Error)] pub enum JobError`

## src/jobs/time.rs — расчёт расписаний на `jiff`, DST gap/fold, misfire и детекция скачков системных часов, статус: done
- `pub fn compute_initial_next_run_utc(recurrence: &RecurrenceSpec, tz_iana: &str, now_utc: i64) -> Result<Option<i64>, JobError>`
- `pub fn compute_next_run_after_utc(recurrence: &RecurrenceSpec, tz_iana: &str, reference_utc: i64) -> Result<Option<i64>, JobError>`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct MisfireDecision { pub runs_to_fire_now: Vec<i64>, pub skipped_slots_count: u32, pub next_future_run_utc: Option<i64> }`
- `pub fn evaluate_misfire(recurrence: &RecurrenceSpec, tz_iana: &str, first_due_utc: i64, now_utc: i64, policy: &MisfirePolicy, hard_catchup_cap: u32) -> Result<MisfireDecision, JobError>`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct ClockJumpEvent { pub expected_wall_utc: i64, pub observed_wall_utc: i64, pub drift_secs: i64 }`
- `#[derive(Debug, Clone)] pub struct ClockJumpDetector` (`pub fn new(initial_wall_utc: i64, initial_monotonic: Instant, threshold_secs: i64) -> Self`, `pub fn observe(&mut self, now_wall_utc: i64, now_monotonic: Instant) -> Option<ClockJumpEvent>`)

## src/jobs/repository.rs — транзакционное хранилище SQLite для `jobs`, `job_runs`, `job_deliveries` и `adapter_checkpoints`, статус: done
- `#[derive(Clone)] pub struct JobRepository` (`pub fn new(db: StorageDb) -> Self`, `pub fn db(&self) -> &StorageDb`)
- `pub fn get_adapter_checkpoint(conn: &Connection, adapter_name: &str, key: &str) -> Result<Option<String>, StorageError>`
- `pub fn upsert_adapter_checkpoint_tx(tx: &Transaction<'_>, adapter_name: &str, key: &str, value: &str, updated_at_utc: i64) -> Result<(), StorageError>`
- `pub fn insert_job_tx(tx: &Transaction<'_>, job: &Job) -> Result<(), JobError>`
- `pub fn get_job(conn: &Connection, job_id: JobId) -> Result<Option<Job>, JobError>`
- `pub fn list_jobs_for_user(conn: &Connection, owner: Option<UserId>, status_filter: Option<JobStatus>, limit: usize) -> Result<Vec<Job>, JobError>`
- `pub fn list_due_jobs(conn: &Connection, now_utc: i64, limit: usize) -> Result<Vec<Job>, JobError>`
- `pub fn update_job_schedule_and_status_tx(tx: &Transaction<'_>, job_id: JobId, next_run_at_utc: Option<i64>, status: JobStatus, approval_policy: &JobApprovalPolicy, now_utc: i64) -> Result<(), JobError>`
- `pub fn update_job_timezone_tx(tx: &Transaction<'_>, job_id: JobId, new_timezone_iana: &str, now_utc: i64) -> Result<Job, JobError>`
- `pub fn try_acquire_job_run_lease_tx(tx: &Transaction<'_>, job_id: JobId, scheduled_for_utc: i64, lease_owner: &str, lease_ttl_secs: u64, has_external_side_effect: bool, now_utc: i64) -> Result<Option<JobRun>, JobError>`
- `pub fn mark_run_executing_tx(tx: &Transaction<'_>, run_id: JobRunId, lease_owner: &str, now_utc: i64) -> Result<bool, JobError>`
- `pub fn complete_job_run_tx(tx: &Transaction<'_>, run_id: JobRunId, final_state: JobRunState, result_reference: Option<&str>, error_message: Option<&str>, now_utc: i64) -> Result<(), JobError>`
- `pub fn recover_expired_leases_tx(tx: &Transaction<'_>, now_utc: i64) -> Result<Vec<JobRun>, JobError>`
- `pub fn list_runs_for_job(conn: &Connection, job_id: JobId) -> Result<Vec<JobRun>, JobError>`
- `pub fn is_delivered(conn: &Connection, key: &DeliveryDedupKey) -> Result<bool, JobError>`
- `pub fn record_delivery_tx(tx: &Transaction<'_>, record: &DeliveryRecord) -> Result<bool, JobError>`

## src/jobs/scheduler.rs — автономный планировщик `JobScheduler` (без Qwen, инварианты N4, N8, N11), статус: done
- `#[derive(Debug, Clone, PartialEq, Eq)] pub enum JobDeliveryOutcome { Delivered { provider_ref: Option<String> }, Failed { reason: String }, UnknownOutcome { reason: String } }`
- `pub trait JobNotificationSink: Send + Sync { fn deliver<'a>(&'a self, job: &'a Job, run_id: JobRunId, scheduled_for_utc: i64, channel: Channel, message: &'a str) -> Pin<Box<dyn Future<Output = JobDeliveryOutcome> + Send + 'a>>; }`
- `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub struct RecoveryReport { pub expired_runs_recovered: usize, pub unknown_outcome_runs: Vec<JobRunId>, pub failed_leased_runs: Vec<JobRunId> }`
- `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub struct TickReport { pub clock_jump: Option<ClockJumpEvent>, pub expired_runs_recovered: usize, pub runs_succeeded: Vec<JobRunId>, pub runs_awaiting_approval: Vec<JobRunId>, pub runs_unknown_outcome: Vec<JobRunId>, pub runs_failed: Vec<JobRunId>, pub misfire_skipped_slots: u32 }`
- `pub struct JobScheduler`
  - `pub fn new(storage: StorageDb, config: JobsConfig, worker_id: impl Into<String>, sink: Option<Arc<dyn JobNotificationSink>>, proactive_external_enabled: bool) -> Self`
  - `pub fn set_proactive_external_enabled(&self, enabled: bool)`
  - `pub fn is_proactive_external_enabled(&self) -> bool`
  - `pub async fn create_job(&self, job: Job) -> Result<Job, JobError>`
  - `pub async fn get_job(&self, job_id: JobId) -> Result<Option<Job>, JobError>`
  - `pub async fn list_jobs(&self, owner: Option<UserId>, status_filter: Option<JobStatus>, limit: usize) -> Result<Vec<Job>, JobError>`
  - `pub async fn list_job_runs(&self, job_id: JobId) -> Result<Vec<JobRun>, JobError>`
  - `pub async fn change_job_timezone(&self, job_id: JobId, new_timezone_iana: &str, now_utc: i64) -> Result<Job, JobError>`
  - `pub async fn cancel_job(&self, job_id: JobId, now_utc: i64) -> Result<(), JobError>`
  - `pub async fn recover_on_startup(&self, now_utc: i64) -> Result<RecoveryReport, JobError>`
  - `pub async fn tick_at(&self, now_utc: i64, now_monotonic: Instant) -> Result<TickReport, JobError>`
  - `pub async fn run_loop(self: Arc<Self>, cancel: CancellationToken)`

## Adapters (CLI + Telegram + Web UI — done)
- `src/adapters/mod.rs` — `pub mod cli; pub mod telegram; pub mod web_ui;`. Статус: done.
- `src/adapters/cli.rs` — статус: done.

## src/adapters/telegram/mod.rs — фасад Telegram-адаптера, конфигурация и контракт транспорта, статус: done
- `pub mod callbacks; pub mod dispatcher; pub mod formatting; pub mod identity;`
- `pub const ADAPTER_NAME_TELEGRAM: &str = "telegram";`
- `pub const CHECKPOINT_KEY_LAST_UPDATE_ID: &str = "last_update_id";`
- `pub const TELEGRAM_MAX_MESSAGE_CHARS: usize = 4096;`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct TelegramConfig` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TgIncomingMessage`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TgIncomingCallbackQuery`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum TgUpdateKind { Message(TgIncomingMessage), CallbackQuery(TgIncomingCallbackQuery), Unsupported }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TgUpdate { pub update_id: i64, pub kind: TgUpdateKind }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TgSentMessage { pub chat_id: i64, pub message_id: i64 }`
- `pub trait TelegramBotTransport: Send + Sync` (`get_updates`, `send_html_message`, `disable_message_buttons`, `answer_callback_query`)
- `#[derive(Debug, Error)] pub enum TelegramError`

## src/adapters/telegram/identity.rs — проверка числовых `user_id`/`chat_id`, типа чата и явный `resume`, статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum TelegramChatType { Private, Group, Supergroup, Channel }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct AuthorizeMessageInput`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct AuthorizeCallbackInput`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct AuthorizedTelegramContext`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub enum ExplicitResumeRef { Session(SessionId), Request { request_id: RequestId, derived_session: SessionId } }`
- `pub fn extract_explicit_resume_ref(raw_text: &str) -> (Option<ExplicitResumeRef>, String)`
- `pub struct TelegramIdentityGuard` (`pub fn new(config: TelegramConfig) -> Result<Self, TelegramError>`, `pub fn owner_user_id(&self) -> UserId`, `pub fn authorize_message(&self, input: &AuthorizeMessageInput, explicit_resume: Option<&ExplicitResumeRef>) -> Result<AuthorizedTelegramContext, TelegramError>`, `pub fn authorize_callback(&self, input: &AuthorizeCallbackInput) -> Result<UserId, TelegramError>`)

## src/adapters/telegram/formatting.rs — безопасное экранирование HTML, маркировка `VerificationState` и разбиение текста, статус: done
- `pub fn escape_html(raw: &str) -> String`
- `pub fn format_response_html(text: &str, verification_state: VerificationState) -> String`
- `pub fn chunk_telegram_message(text: &str, max_chars: usize) -> Vec<String>`

## src/adapters/telegram/callbacks.rs — непрозрачные одноразовые server-side inline-кнопки подтверждения, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ApprovalInlineButton { pub text: String, pub callback_data: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TelegramCallbackRecord`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct CallbackRegistration`
- `#[derive(Clone)] pub struct TelegramApprovalCallbackManager` (`pub fn new(storage: StorageDb, ttl_secs: u64) -> Self`, `pub async fn register_approval_card(...) -> Result<CallbackRegistration, TelegramError>`, `pub async fn bind_sent_message_id(&self, callback_id: &str, telegram_message_id: i64) -> Result<(), TelegramError>`, `pub fn parse_callback_data(data: &str) -> Result<(String, ApprovalVote), TelegramError>`, `pub async fn get_record(&self, callback_id: &str) -> Result<Option<TelegramCallbackRecord>, TelegramError>`, `pub async fn handle_callback_decision(...) -> Result<(TelegramCallbackRecord, ApprovalVote), TelegramError>`)

## src/adapters/telegram/dispatcher.rs — диспетчер `Update`, checkpoint `update_id`, rate limit, команды и HTTP-транспорт, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq)] pub enum TelegramDispatchOutcome`
- `pub struct TelegramUpdateDispatcher` (`pub fn new(...) -> Result<Self, TelegramError>`, `pub fn callback_manager(&self) -> &TelegramApprovalCallbackManager`, `pub fn identity_guard(&self) -> &TelegramIdentityGuard`, `pub async fn load_checkpoint_update_id(&self) -> Result<Option<i64>, TelegramError>`, `pub async fn handle_update(&self, update: TgUpdate, now_utc: i64, now_monotonic: Instant) -> Result<TelegramDispatchOutcome, TelegramError>`, `pub async fn send_approval_request_card(...) -> Result<(String, TgSentMessage), TelegramError>`, `pub async fn send_proactive_owner_message(&self, raw_message: &str) -> Result<TgSentMessage, TelegramError>`)
- `pub struct TelegramAdapter` (`pub fn new(...) -> Self`, `pub async fn run(&self, cancel: CancellationToken) -> Result<(), TelegramError>`)
- `pub fn resolve_bot_token(secrets: &SecretsConfig) -> Result<String, TelegramError>`
- `pub struct ReqwestTelegramTransport` (`pub fn new(config: &TelegramConfig, bot_token: &str) -> Result<Self, TelegramError>`)

## Web UI (Этап 6.5A — done)

## src/adapters/web_ui/mod.rs — фасад адаптера локального веб-интерфейса, конфигурация `WebUiConfig` и сервер `WebUiAdapter`, статус: done
- `pub mod handlers; pub mod protocol; pub mod security; pub mod state;`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] #[serde(deny_unknown_fields)] pub struct WebUiConfig { pub enabled: bool, pub bind_addr: String, pub static_dir: PathBuf, pub token_path: PathBuf, pub protocol_schema_path: PathBuf, pub owner_user_id: String, pub max_body_bytes: usize, pub ws_send_queue_capacity: usize }`
  - `pub fn validate(&self) -> Result<(), String>`
  - `pub fn parsed_socket_addr(&self) -> Result<SocketAddr, WebUiError>`
  - `pub fn parsed_owner_user_id(&self) -> Result<UserId, WebUiError>`
- `#[derive(Debug, Error)] pub enum WebUiError { NonLoopbackBind(String), InvalidConfig(String), TokenIo { path: String, reason: String }, ForbiddenHost, ForbiddenOrigin, UnauthorizedToken, Core(#[from] CoreError), Io(#[from] std::io::Error) }`
- `pub struct WebUiAdapter`
  - `pub fn new(config: WebUiConfig, core: CoreHandle) -> Result<Self, WebUiError>`
  - `pub fn token(&self) -> &str`
  - `pub fn state(&self) -> &Arc<WebUiRuntimeState>`
  - `pub fn router(&self) -> Router`
  - `pub async fn run(self, cancel_token: CancellationToken) -> Result<(), WebUiError>`

## src/adapters/web_ui/protocol.rs — контракт пакетов WebSocket (`WsEventEnvelope`), DTO REST `/api/*` и генератор схемы `docs/ui_protocol.json`, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct WsEventEnvelope { pub v: u8, pub seq: u64, #[serde(flatten)] pub payload: WsEventPayload }` (`pub fn new(seq: u64, payload: WsEventPayload) -> Self`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] #[serde(tag = "type", content = "data", rename_all = "snake_case")] pub enum WsEventPayload { VoiceState { state: VoiceState, at: String }, WakeDetected { voice_session: VoiceSessionId, source: WakeSource }, PartialTranscript { voice_session: VoiceSessionId, revision: u32, text: String }, RequestAccepted { request: RequestId, channel: Channel }, RequestState { request: RequestId, state: RequestState }, ResponseSegment(UiResponseSegmentDto), ApprovalRequested { operation: OperationId, summary: String, card: Option<UiApprovalCardDto> }, OperationResult { operation: OperationId, outcome: OperationOutcome }, System { level: SystemLevel, message: String } }` (`pub fn from_ui_event(event: &UiEvent, approval_card: Option<UiApprovalCardDto>) -> Self`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct UiSourceCitationDto { pub source_id: String, pub final_url: String, pub fetched_at: Option<String>, pub snippet_only: bool, pub note: String }` (`pub fn fetched(...) -> Self`, `pub fn snippet_only(...) -> Self`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct UiResponseSegmentDto { pub request: String, pub generation: String, pub sequence: u32, pub text: String, pub verification_state: VerificationState, pub speech_policy: SpeechPolicy, pub sources: Vec<UiSourceCitationDto> }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct UiWakeIndicatorDto { pub voice_session: String, pub source: String, pub detected_at: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct UiActiveRequestDto { pub request_id: String, pub channel: String, pub state: String, pub user_text: Option<String>, pub accumulated_response: String, pub verification_state: Option<VerificationState>, pub speech_policy: Option<SpeechPolicy>, pub sources: Vec<UiSourceCitationDto> }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct UiApprovalCardDto { pub operation_id: String, pub tool_id: String, pub tool_version: String, pub summary: String, pub preview: ApprovalPreview, pub nonce: String, pub expires_at: String }` (`pub fn from_payload(payload: &ApprovalPayload, summary: String) -> Self`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct UiJobSummaryDto { pub job_id: String, pub title: String, pub status: String, pub detail: String, pub progress_percent: u8 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct UiServiceStatusDto { pub name: String, pub online: bool, pub detail: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct ApiStateResponse { pub v: u8, pub seq: u64, pub voice_state: String, pub voice_state_updated_at: String, pub last_wake: Option<UiWakeIndicatorDto>, pub partial_transcript: Option<String>, pub training_mode_active: bool, pub active_request: Option<UiActiveRequestDto>, pub pending_approvals: Vec<UiApprovalCardDto>, pub jobs: Vec<UiJobSummaryDto>, pub services: Vec<UiServiceStatusDto> }`
- `pub struct PostMessageRequest`, `pub struct PostMessageResponse`, `pub struct PostCancelRequest`, `pub struct PostCancelResponse`, `pub struct PostApprovalRequest`, `pub struct PostApprovalResponse`, `pub struct PostTrainingModeRequest`, `pub struct UiProtocolSchema`
- `pub fn generate_ui_protocol_schema_json() -> Result<String, serde_json::Error>`
- `pub fn write_ui_protocol_schema_file(path: &Path) -> std::io::Result<()>`

## src/adapters/web_ui/security.rs — управление токеном `data/ui_token` и проверки `Host`, `Origin` (включая `tauri.localhost`), `Sec-Fetch-Site` и `ui_token`, статус: done
- `pub const HEADER_UI_TOKEN: &str = "x-ui-token";`
- `pub const HEADER_SEC_FETCH_SITE: &str = "sec-fetch-site";`
- `#[derive(Debug, Clone)] pub struct UiSecurityConfig { pub port: u16, pub expected_token: String }`
- `#[derive(Debug, Clone)] pub struct UiTokenStore` (`pub fn load_or_create(path: impl AsRef<Path>) -> Result<Self, WebUiError>`, `pub fn token(&self) -> &str`, `pub fn path(&self) -> &Path`)
- `pub fn verify_host_header(headers: &HeaderMap, expected_port: u16) -> Result<(), WebUiError>`
- `pub fn is_tauri_overlay_origin(origin: &str) -> bool`
- `pub fn verify_origin_header(headers: &HeaderMap, expected_port: u16) -> Result<(), WebUiError>`
- `pub fn verify_same_origin_navigation(headers: &HeaderMap, expected_port: u16) -> Result<(), WebUiError>`
- `pub fn verify_ui_token(headers: &HeaderMap, query_token: Option<&str>, expected_token: &str) -> Result<(), WebUiError>`
- `pub fn inject_bootstrap_token_into_html(raw_html: &str, token: &str) -> String`

## src/adapters/web_ui/state.rs — реактивный трекер состояния `WebUiRuntimeState` и широковещательный канал `WsEventEnvelope`, статус: done
- `#[derive(Debug, Clone)] pub struct ServiceHealthSnapshot { pub llama_online: bool, pub llama_detail: String, pub searxng_online: bool, pub searxng_detail: String, pub telegram_online: bool, pub telegram_detail: String }`
- `pub struct WebUiRuntimeState` (владеет каналом `broadcast::Sender<WsEventEnvelope>`, ёмкость `ws_send_queue_capacity`, по умолчанию 128)
  - `pub fn new(core: CoreHandle, security: UiSecurityConfig, owner_user_id: UserId, static_dir: PathBuf, max_body_bytes: usize, ws_capacity: usize) -> Arc<Self>`
  - `pub fn core(&self) -> &CoreHandle`, `pub fn security(&self) -> &UiSecurityConfig`, `pub fn owner_user_id(&self) -> UserId`, `pub fn static_dir(&self) -> &PathBuf`, `pub fn max_body_bytes(&self) -> usize`, `pub fn current_seq(&self) -> u64`
  - `pub fn subscribe_ws(&self) -> broadcast::Receiver<WsEventEnvelope>`
  - `pub fn record_outbound_user_message(&self, request_id: RequestId, text: String)`
  - `pub fn attach_sources_to_request(&self, request_id: RequestId, sources: Vec<UiSourceCitationDto>)`
  - `pub fn remove_pending_approval(&self, operation_id: OperationId)`
  - `pub fn set_service_health(&self, health: ServiceHealthSnapshot)`
  - `pub fn set_jobs_snapshot(&self, jobs: Vec<UiJobSummaryDto>)`
  - `pub fn set_training_mode(&self, active: bool) -> WsEventEnvelope`
  - `pub fn ingest_ui_event(&self, event: UiEvent) -> Option<WsEventEnvelope>`
  - `pub fn snapshot_state(&self) -> ApiStateResponse`

## src/adapters/web_ui/handlers.rs — маршруты HTTP/WS `axum` и middleware безопасности, статус: done
- `pub fn build_web_ui_router(state: Arc<WebUiRuntimeState>) -> Router`

## Overlay (Этап 6.5B — done)

## overlay/src-tauri/src/lib.rs — библиотека тонкого клиента `jarvis-overlay`, конфигурация, чтение `data/ui_token` и расчёт `click-through`, статус: done
- `pub mod commands; pub mod diagnostics;`
- `#[derive(Debug, Error, Clone, PartialEq, Eq)] pub enum OverlayError { WebView2Missing { instructions: String }, TokenRead { path: String, reason: String }, TokenInvalid { path: String }, Window(String) }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OverlayConfig { pub api_base_url: String, pub ws_url: String, pub token_path: PathBuf, pub force_opaque: bool }` (`pub fn from_env() -> Self`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OverlayBootstrapPayload { pub api_base_url: String, pub ws_url: String, pub ui_token: String, pub opaque_fallback: bool, pub initial_click_through: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OverlayUiStateSummary { pub voice_state: String, pub has_active_request: bool, pub pending_approvals_count: usize, pub backend_connected: bool, pub training_mode_active: bool }` (`pub fn should_ignore_cursor_events(&self) -> bool`)
- `pub fn read_local_ui_token(path: &Path) -> Result<String, OverlayError>`

## overlay/src-tauri/src/diagnostics.rs — pre-flight диагностика Microsoft Edge WebView2 Runtime и прозрачности DWM на Windows 10, статус: done
- `pub const WEBVIEW2_INSTALL_INSTRUCTIONS_RU: &str`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum WebView2RuntimeStatus { Installed { version: String, source: String }, Missing { instructions: String } }` (`pub fn is_installed(&self) -> bool`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct DwmTransparencyStatus { pub composition_enabled: bool, pub transparency_allowed: bool, pub use_opaque_fallback: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OverlayPreflightReport { pub webview2: WebView2RuntimeStatus, pub dwm: DwmTransparencyStatus }`
- `pub fn evaluate_webview2_candidates(env_override: Option<&str>, registry_versions: &[(&str, Option<String>)]) -> WebView2RuntimeStatus`
- `pub fn evaluate_dwm_transparency(composition_enabled: bool, transparency_allowed: bool, force_opaque: bool) -> DwmTransparencyStatus`
- `pub fn check_webview2_runtime() -> WebView2RuntimeStatus`
- `pub fn check_dwm_transparency(force_opaque: bool) -> DwmTransparencyStatus`
- `pub fn run_preflight_diagnostics(force_opaque: bool) -> Result<OverlayPreflightReport, OverlayError>`
- `pub fn report_missing_webview2_to_user(instructions: &str)`

## overlay/src-tauri/src/commands.rs — состояние рантайма оверлея, расчёт backoff и IPC-команды Tauri v2 (feature `gui`), статус: done
- `pub const BACKOFF_INITIAL_MS: u64 = 500; pub const BACKOFF_MAX_MS: u64 = 8_000;`
- `pub fn compute_backoff_delay_ms(attempt: u32) -> u64`
- `pub struct OverlayRuntimeState { pub config: OverlayConfig, pub opaque_fallback: bool, pub click_through_enabled: AtomicBool, pub backend_connected: AtomicBool, pub last_token: Mutex<Option<String>> }` (`pub fn new(...) -> Self`, `pub fn is_click_through(&self) -> bool`, `pub fn is_backend_connected(&self) -> bool`, `pub fn load_or_refresh_token(&self) -> Result<String, String>`, `pub fn build_bootstrap_payload(&self) -> Result<OverlayBootstrapPayload, String>`, `pub fn apply_state_summary(&self, summary: &OverlayUiStateSummary) -> bool`)
- `pub fn get_overlay_bootstrap(state: State<'_, OverlayRuntimeState>) -> Result<OverlayBootstrapPayload, String>` (feature `gui`)
- `pub fn set_overlay_interactive(window: WebviewWindow, state: State<'_, OverlayRuntimeState>, interactive: bool) -> Result<bool, String>` (feature `gui`)
- `pub fn sync_interactivity_from_state(window: WebviewWindow, state: State<'_, OverlayRuntimeState>, summary: OverlayUiStateSummary) -> Result<bool, String>` (feature `gui`)
- `pub fn report_connection_state(window: WebviewWindow, state: State<'_, OverlayRuntimeState>, connected: bool) -> Result<(), String>` (feature `gui`)

## overlay/src-tauri/src/main.rs — точка входа бинарника `jarvis-overlay.exe`, статус: done
- `overlay/ui/{index.html,overlay.css,overlay.js}` — фронтенд оверлея, статус: done.
- `overlay/src-tauri/tests/overlay_preflight_and_state_tests.rs` — модульные тесты pre-flight диагностики, DWM fallback и `click-through`, статус: done.


## Voice (Этап 7A + 7B — done)

## src/voice/mod.rs — фасад подсистемы голоса, конфигурации `VoiceConfig`, проверки `models/manifest.toml` и ошибок `VoiceError`, статус: done
- `pub mod callback; pub mod device; pub mod dsp; pub mod features; pub mod history; pub mod matcher; pub mod metrics; pub mod training; pub mod vad; pub mod wake;`
- `pub const INTERNAL_SAMPLE_RATE: u32 = 16_000; pub const INTERNAL_CHANNELS: u8 = 1; pub const VAD_FRAME_SAMPLES: usize = 512; pub const DEFAULT_HISTORY_DURATION_SECS: u32 = 30; pub const DEFAULT_PRE_ROLL_MS: u32 = 500;`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)] #[serde(deny_unknown_fields)] pub struct VoiceConfig { pub enabled: bool, pub preferred_input_device: Option<String>, pub callback_ring_capacity_samples: usize, pub dsp_chunk_frames: usize, pub history_duration_secs: u32, pub pre_roll_ms: u32, pub device_loss_timeout_ms: u64, pub models_manifest_path: PathBuf, #[serde(default)] pub vad: SileroVadConfig, #[serde(default)] pub features: FeatureConfigV1, #[serde(default)] pub wake: WakeConfig, #[serde(default)] pub training: TrainingConfig }`
  - `pub fn validate(&self) -> Result<(), String>`, `pub fn history_capacity_samples(&self) -> usize`, `pub fn pre_roll_samples(&self) -> usize`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct ModelArtifactEntry { pub path: PathBuf, pub sha256: String, #[serde(default)] pub license: Option<String>, #[serde(default)] pub personal_use_only: bool }`
- `#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct ModelsManifest { #[serde(default)] pub models: BTreeMap<String, ModelArtifactEntry> }` (`pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, VoiceError>`, `pub fn verify_model(&self, key: &str) -> Result<PathBuf, VoiceError>`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)] pub struct AudioPipelineMetrics`
- `#[derive(Debug, Clone, PartialEq, Eq, Error)] pub enum VoiceError { NoInputDevice(String), PreferredDeviceNotFound(String), FormatNegotiationFailed { device: String, reason: String }, StreamError { device: String, reason: String }, DeviceLost { elapsed_ms: u64 }, Resampler(String), InvalidHistoryRange { start_sample: u64, end_sample: u64, reason: String }, HistoryRangeOverwritten { requested_start: u64, requested_end: u64, oldest_available: u64 }, Vad(String), Features(String), Lexicon { path: String, reason: String }, Wake(String), Training { path: String, reason: String }, ManifestIo { path: String, reason: String }, ManifestParse { path: String, reason: String }, ModelNotConfigured { model_key: String }, ModelFileMissing { model_key: String, path: String, reason: String }, ModelChecksumMismatch { model_key: String, path: String, expected: String, actual: String } }`

## src/voice/device.rs, src/voice/callback.rs, src/voice/dsp.rs, src/voice/history.rs, src/voice/vad.rs — статус: done (см. сигнатуры 7A выше)

## src/voice/features.rs — версионируемое извлечение Log-Mel признаков (`FeatureConfigV1`, `LogMelFeatureExtractor`) и решатель `WakeDecisionGate` (п. 6 `7.md`), статус: done
- `pub const FEATURE_SCHEMA_VERSION_V1: u32 = 1;`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum FeatureNormalization { None, LogMelZeroMeanUnitVar, OpenWakeWordScale }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum FeatureTensorLayout { FramesByBins, BatchFramesBins, BatchChannelsFramesBins }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct FeatureConfigV1 { pub schema_version: u32, pub sample_rate: u32, pub stft_window_samples: usize, pub stft_hop_samples: usize, pub fft_size: usize, pub mel_bins: usize, pub classifier_window_ms: u32, pub classifier_step_ms: u32, pub normalization: FeatureNormalization, pub layout: FeatureTensorLayout }`
  - `pub fn validate(&self) -> Result<(), String>`, `pub fn classifier_window_samples(&self) -> usize`, `pub fn classifier_step_samples(&self) -> usize`, `pub fn expected_frames_per_window(&self) -> usize`
- `pub struct LogMelFeatureExtractor`
  - `pub fn new(config: FeatureConfigV1) -> Result<Self, VoiceError>`, `pub fn config(&self) -> &FeatureConfigV1`, `pub fn reset(&mut self)`, `pub fn push_samples_and_poll_window(&mut self, samples_16k: &[f32], end_sample_index: u64) -> Option<(u64, u64, Vec<f32>)>`, `pub fn compute_window_features(&self, window_16k: &[f32]) -> Result<Vec<f32>, VoiceError>`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct WakeDecisionConfig { pub threshold: f32, pub speaking_threshold: f32, pub consecutive_detections: u32, pub hysteresis_release_threshold: f32, pub cooldown_after_wake_ms: u32, pub cooldown_after_tts_ms: u32, pub score_is_calibrated_probability: bool }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq)] pub struct WakeFrameDecision { pub triggered: bool, pub raw_score: f32, pub effective_threshold: f32, pub consecutive_hits: u32, pub suppressed_by_cooldown: bool, pub suppressed_by_hysteresis: bool }`
- `#[derive(Debug, Clone)] pub struct WakeDecisionGate` (`pub fn new(config: WakeDecisionConfig, sample_rate: u32) -> Self`, `pub fn config(&self) -> &WakeDecisionConfig`, `pub fn set_config(&mut self, config: WakeDecisionConfig)`, `pub fn reset(&mut self)`, `pub fn notify_tts_finished(&mut self, at_sample_index: u64)`, `pub fn notify_wake_confirmed(&mut self, at_sample_index: u64)`, `pub fn evaluate(&mut self, raw_score: f32, frame_end_sample: u64, is_speaking: bool) -> WakeFrameDecision`)

## src/voice/matcher.rs — текстовый матчер `WakeMatcher`, нормализация русского текста, ведущая позиция (`leading`), отсев похожих слов и анти-эхо `EchoTextFilter` (п. 4a `7.md`), статус: done
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct WakeLexiconConfig { pub canonical_word: String, pub accepted_variants: Vec<String>, pub anti_variants: Vec<String>, pub cancel_commands: Vec<String>, pub strsim_threshold: f64, pub speaking_strsim_threshold: f64, pub min_leading_pause_ms: u32, pub echo_similarity_reject_threshold: f64 }` (`pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, VoiceError>`, `pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TokenWithTiming { pub text: String, pub start_sample: Option<u64>, pub end_sample: Option<u64> }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct WakeMatchCandidate { pub matched_token: String, pub matched_variant: String, pub similarity_score: f64, pub wake_start_sample: u64, pub wake_end_sample: u64, pub boundary_is_estimated: bool, pub trailing_query_text: String, pub is_cancel_command: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum WakeMatchRejection { EmptyTranscript, AntiVariantMatched { word: String }, NotInLeadingPosition { preceding_word: String, pause_ms: Option<u32> }, BelowSimilarityThreshold { best_score_milli: u32, required_milli: u32 }, RejectedAsTtsEcho }`
- `pub fn normalize_wake_text(raw: &str) -> String`
- `pub fn collapse_sibilant_affricates(normalized: &str) -> String`
- `#[derive(Debug, Clone)] pub struct EchoTextFilter` (`pub fn new(reject_threshold: f64) -> Self`, `pub fn set_current_tts_utterance(&mut self, utterance: Option<String>)`, `pub fn current_tts_utterance(&self) -> Option<&str>`, `pub fn is_likely_echo(&self, candidate_transcript: &str) -> bool`)
- `#[derive(Debug, Clone)] pub struct WakeMatcher` (`pub fn new(config: WakeLexiconConfig) -> Result<Self, VoiceError>`, `pub fn config(&self) -> &WakeLexiconConfig`, `pub fn evaluate_transcript(&self, raw_transcript: &str, tokens: Option<&[TokenWithTiming]>, segment_start_sample: u64, segment_end_sample: u64, is_speaking_state: bool, echo_filter: &EchoTextFilter) -> Result<WakeMatchCandidate, WakeMatchRejection>`)

## src/voice/wake.rs — контракт `WakeDetector`, `OwwWake` (`tract-onnx`), `AsrTextWake` (`sherpa-onnx` + `AsrDutyCycleTracker`) и оркестратор `WakePipeline` (п. 4, 4a `7.md`), статус: done
- `pub const MANIFEST_KEY_OWW_MODEL: &str = "oww_jarvis";`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum WakeMode { Both, Oww, AsrText, Either }` (`pub fn as_str(self) -> &'static str`)
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct WakeConfig { pub mode: WakeMode, pub lexicon_path: PathBuf, pub oww_model_manifest_key: String, pub asr_model_manifest_key: String, pub confirm_window_ms: u32, pub asr_duty_cycle_max: f32, pub followup_window_ms: u32, pub end_of_query_silence_ms: u32, pub max_query_duration_ms: u32, #[serde(default)] pub decision: WakeDecisionConfig }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WakeAudioRequirements { pub sample_rate: u32, pub channels: u8, pub preferred_frame_samples: usize }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WakeModelMetadata { pub backend_name: String, pub model_key: String, pub feature_schema_version: u32, pub is_candidate_until_owner_eval: bool, pub personal_use_only: bool }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct WakeThresholdConfig { pub threshold: f32, pub speaking_threshold: f32, pub consecutive_detections: u32, pub hysteresis_release_threshold: f32 }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct SampleBoundaryEstimate { pub wake_start_sample: u64, pub wake_end_sample: u64, pub is_estimated: bool }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct WakeEvent { pub voice_session: VoiceSessionId, pub wake_start_sample: u64, pub wake_end_sample: u64, pub boundary_is_estimated: bool, pub source: WakeSource, pub raw_score: f32, pub matched_variant: String, pub trailing_query_text: String, pub is_cancel_command: bool, pub detected_at: jiff::Timestamp }`
- `pub trait WakeDetector: Send { fn audio_requirements(&self) -> WakeAudioRequirements; fn metadata(&self) -> &WakeModelMetadata; fn threshold_config(&self) -> WakeThresholdConfig; fn set_threshold_config(&mut self, cfg: WakeThresholdConfig); fn reset(&mut self); fn process_frame(&mut self, frame_16k: &[f32], frame_start_sample: u64, is_speaking: bool) -> Result<Option<WakeEvent>, VoiceError>; }`
- `pub struct OwwWake` (`pub fn from_manifest(...) -> Result<Self, VoiceError>`, `pub fn new_with_scorer<F>(...) -> Result<Self, VoiceError>`, `pub fn notify_tts_finished(&mut self, at_sample_index: u64)`)
- `pub trait StreamingWakeAsr: Send { fn accept_waveform(&mut self, samples_16k: &[f32]) -> Result<(), VoiceError>; fn partial_transcript(&mut self) -> Result<(String, Option<Vec<TokenWithTiming>>), VoiceError>; fn reset(&mut self); }`
- `pub struct SherpaStreamingWakeAsr` (feature `voice`; `pub fn create(config: &sherpa_onnx::OnlineRecognizerConfig, hotwords: Option<String>) -> Result<Self, VoiceError>`)
- `pub struct ScriptedWakeAsr` (`pub fn new_test_double<F>(handler: F) -> Self`)
- `#[derive(Debug, Clone)] pub struct AsrDutyCycleTracker` (`pub fn new(max_duty_cycle: f32, sample_rate: u32) -> Self`, `pub fn allow_asr_step(&mut self, now_sample: u64) -> bool`, `pub fn record_asr_samples(&mut self, end_sample: u64, processed_samples: usize)`, `pub fn asr_seconds_per_minute(&self) -> f64`, `pub fn current_duty_cycle(&self) -> f32`, `pub fn throttled_count(&self) -> u64`)
- `pub struct AsrTextWake` (`pub fn new(asr: Box<dyn StreamingWakeAsr>, lexicon: WakeLexiconConfig, asr_duty_cycle_max: f32) -> Result<Self, VoiceError>`, `pub fn set_current_tts_utterance(&mut self, utterance: Option<String>)`, `pub fn duty_tracker(&self) -> &AsrDutyCycleTracker`, `pub fn reset(&mut self)`, `pub fn verify_audio_window(...) -> Result<Option<WakeEvent>, VoiceError>`)
- `#[derive(Debug, Clone, PartialEq)] pub struct CapturedVoiceQuery { pub anchor: WakeAnchor, pub source: WakeSource, pub initial_trailing_text: String, pub query_start_sample: u64, pub query_end_sample: u64, pub query_samples_16k: Vec<f32> }`
- `#[derive(Debug, Clone, PartialEq)] pub enum WakePipelineStepOutcome { Idle, WakeConfirmed(WakeEvent), CancelRequested { voice_session: VoiceSessionId, target: CancelTarget }, QueryCaptured(CapturedVoiceQuery) }`
- `pub struct WakePipeline` (`pub fn new(...) -> Result<Self, VoiceError>`, `pub fn state(&self) -> VoiceState`, `pub fn mode(&self) -> WakeMode`, `pub fn metrics(&self) -> &Arc<WakeRuntimeMetrics>`, `pub fn set_speaking_state(&mut self, speaking: bool, current_tts_text: Option<String>, at_sample_index: u64) -> UiEvent`, `pub fn process_16k_chunk<V: Vad>(&mut self, chunk_16k: &[f32], chunk_start_sample: u64, history: &mut AudioHistory, vad: &mut V, ui_events: &mut Vec<UiEvent>) -> Result<WakePipelineStepOutcome, VoiceError>`)

## src/voice/training.rs — запись калибровочных и обучающих WAV 16 кГц mono (`hound`) и манифеста в `data/kws_samples/` (п. 5 `7.md`), статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum TrainingSampleKind { Wake, Background }` (`pub fn as_str(self) -> &'static str`)
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct TrainingSampleMeta { pub sample_id: String, pub file_name: String, pub kind: TrainingSampleKind, pub speaker: String, pub session_id: String, pub distance_cm: u32, pub noise_condition: String, pub recorded_at: String, pub duration_secs: f32, pub sample_rate: u32, pub sha256: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct TrainingConfig { pub enabled: bool, pub output_dir: PathBuf, pub manifest_file_name: String, pub default_speaker: String, pub default_distance_cm: u32, pub default_noise: String, pub wake_sample_duration_ms: u32 }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct TrainingManifest { pub version: u32, pub samples: Vec<TrainingSampleMeta> }` (`pub fn load_from_dir(dir: &Path, manifest_name: &str) -> Result<Self, VoiceError>`, `pub fn save_to_dir(&self, dir: &Path, manifest_name: &str) -> Result<(), VoiceError>`, `pub fn add_sample(&mut self, sample: TrainingSampleMeta)`)
- `#[derive(Debug, Clone)] pub struct TrainingRecorder` (`pub fn new(config: TrainingConfig) -> Result<Self, VoiceError>`, `pub fn config(&self) -> &TrainingConfig`, `pub fn record_from_microphone(...) -> Result<TrainingSampleMeta, VoiceError>`, `pub fn save_sample(...) -> Result<TrainingSampleMeta, VoiceError>`, `pub fn load_sample_wav_16k(&self, meta: &TrainingSampleMeta) -> Result<Vec<f32>, VoiceError>`)

## src/voice/metrics.rs — счётчики `WakeRuntimeMetrics` и генератор отчёта `WakeQualityReport` (FAR/час, FRR, задержка, CPU/RAM; п. 7 `7.md`), статус: done
- `pub const MIN_RECOMMENDED_NEGATIVE_HOURS: f64 = 1.0;`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct LatencySummaryMs { pub p50: f64, pub p95: f64, pub max: f64 }`
- `#[derive(Debug, Default)] pub struct WakeRuntimeMetrics` (`pub fn new() -> Self`, `pub fn inc_duty_cycle_throttled(&self)`, `pub fn inc_rejected_pre_wake(&self)`, `pub fn inc_echo_rejected(&self)`, `pub fn inc_cooldown_suppressed(&self)`, `pub fn inc_audio_overruns(&self)`, `pub fn record_asr_seconds_per_minute(&self, seconds: f64)`, `pub fn snapshot(&self) -> WakeRuntimeMetricsSnapshot`)
- `#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)] pub struct WakeRuntimeMetricsSnapshot`
- `#[derive(Debug, Clone, PartialEq)] pub enum WakeEvaluationCase { Positive { name: String, samples_16k: Vec<f32>, expected_wake_end_sample_offset: u64 }, Negative { name: String, samples_16k: Vec<f32> } }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct WakeQualityReport` (`pub fn evaluate_cases<V: Vad>(...) -> Result<Self, VoiceError>`, `pub fn compute(...) -> Self`, `pub fn format_markdown(&self) -> String`)

## src/voice/stt.rs — раздельные контракты `StreamingRecognizer` и `OfflineRecognizer` (Ядро §6, п. 1–2 `8.md`), кандидаты `T-one` (8 кГц) и `GigaAM-v2` (16 кГц), диагностика `Disabled` и маркированные test doubles, статус: done
- `pub const MANIFEST_KEY_TONE_CTC_MODEL: &str = "tone_ctc_ru_8k"; pub const MANIFEST_KEY_TONE_TOKENS: &str = "tone_ctc_ru_tokens"; pub const MANIFEST_KEY_GIGAAM_ENCODER: &str = "gigaam_v2_encoder"; pub const MANIFEST_KEY_GIGAAM_DECODER: &str = "gigaam_v2_decoder"; pub const MANIFEST_KEY_GIGAAM_JOINER: &str = "gigaam_v2_joiner"; pub const MANIFEST_KEY_GIGAAM_TOKENS: &str = "gigaam_v2_tokens";`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SttBackendChoice { GigaAmOffline, ToneStreaming }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct SttConfig { pub primary_backend: SttBackendChoice, pub enable_streaming_partials: bool, pub tone_model_key: String, pub tone_tokens_key: String, pub tone_chunk_ms: u32, pub gigaam_encoder_key: String, pub gigaam_decoder_key: String, pub gigaam_joiner_key: String, pub gigaam_tokens_key: String, pub num_threads: u32 }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SttFinalizationReason { EndPauseReached, MaxDurationReached, ControlCommandDetected, ExplicitFlush, Cancelled }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SttWordTimestamp { pub token: String, pub start_ms: u32, pub end_ms: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SttModelMetadata { pub backend_id: String, pub model_key: String, pub artifact_sha256: Option<String>, pub expected_sample_rate_hz: u32, pub chunk_size_ms: Option<u32>, pub is_streaming: bool, pub is_test_double: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum SttBackendAvailability { Ready(SttModelMetadata), Disabled { model_key: String, reason: String } }` (`pub fn is_ready(&self) -> bool`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct PartialTranscriptEvent { pub voice_session: VoiceSessionId, pub revision: u32, pub partial_text: String, pub stability_estimate_permille: u16 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SttResult { pub raw_text: String, pub normalized_text: String, pub timestamps: Vec<SttWordTimestamp>, pub model: SttModelMetadata, pub finalization_reason: SttFinalizationReason, pub warnings: Vec<NormalizationWarning> }`
- `pub trait StreamingRecognizer: Send { fn availability(&self) -> &SttBackendAvailability; fn accept_audio_16k(&mut self, voice_session: VoiceSessionId, samples_16k: &[f32]) -> Result<Option<PartialTranscriptEvent>, VoiceError>; fn partial(&self) -> Option<&PartialTranscriptEvent>; fn finalize(&mut self, reason: SttFinalizationReason, strip_leading_wake: bool) -> Result<SttResult, VoiceError>; fn reset(&mut self); }`
- `pub trait OfflineRecognizer: Send { fn availability(&self) -> &SttBackendAvailability; fn recognize(&mut self, segment_16k: &[f32], reason: SttFinalizationReason, strip_leading_wake: bool) -> Result<SttResult, VoiceError>; }`
- `pub struct ToneStreamingRecognizer` (`pub fn from_manifest_or_disabled(cfg: &SttConfig, manifest: Option<&ModelsManifest>, lexicon: WakeLexiconConfig) -> Result<Self, VoiceError>`)
- `pub struct GigaAmOfflineRecognizer` (`pub fn from_manifest_or_disabled(cfg: &SttConfig, manifest: Option<&ModelsManifest>, lexicon: WakeLexiconConfig) -> Self`, `pub fn normalizer(&self) -> &VoiceTranscriptNormalizer`)
- `pub struct ScriptedStreamingRecognizer` (`pub fn new_test_double<F>(lexicon: WakeLexiconConfig, step_fn: F) -> Self`)
- `pub struct ScriptedOfflineRecognizer` (`pub fn new_test_double<F>(lexicon: WakeLexiconConfig, recognize_fn: F) -> Self`)

## src/voice/normalizer.rs — детерминированная нормализация русской речи `VoiceTranscriptNormalizer` с защитой отрицаний, чисел, имён и внутреннего слова «Джарвис» (п. 6 `8.md`), статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum NormalizationWarning { ContainsSelfCorrectionOrNegation { fragment: String }, EmptyAfterWakeStrip, AmbiguousParameterNeedsClarification { detail: String } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum NormalizedUtteranceKind { UserQuery, ControlCancelCommand { matched_word: String }, EmptyQuery }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct NormalizedTranscript { pub raw_text: String, pub normalized_text: String, pub leading_wake_stripped: bool, pub kind: NormalizedUtteranceKind, pub warnings: Vec<NormalizationWarning> }`
- `#[derive(Debug, Clone)] pub struct VoiceTranscriptNormalizer` (`pub fn new(lexicon: WakeLexiconConfig) -> Self`, `pub fn lexicon(&self) -> &WakeLexiconConfig`, `pub fn normalize(&self, raw_text: &str, strip_confirmed_leading_wake: bool) -> NormalizedTranscript`)

## src/voice/audio_io.rs — подменяемый источник аудиовхода `AudioInputSource` (`WavFileInputSource` и `InMemoryAudioInputSource` с явной маркировкой test double, п. 8 `8.md`), статус: done
- `#[derive(Debug, Clone, PartialEq, Eq)] pub enum AudioSourceKind { RealtimeMicrophone { device_name: String }, DeterministicWavTestDouble { path: PathBuf }, InMemorySliceTestDouble { label: String } }`
- `pub trait AudioInputSource: Send { fn source_kind(&self) -> &AudioSourceKind; fn is_test_double(&self) -> bool; fn voice_meta(&self) -> VoiceMeta; fn next_16k_chunk(&mut self) -> Result<Option<AudioDspChunk>, VoiceError>; fn reset(&mut self) -> Result<(), VoiceError>; }`
- `pub struct WavFileInputSource` (`pub fn open_test_double(path: impl AsRef<Path>, chunk_samples_16k: usize) -> Result<Self, VoiceError>`, `pub fn total_samples_16k(&self) -> usize`, `pub fn duration_secs(&self) -> f32`)
- `pub struct InMemoryAudioInputSource` (`pub fn new_test_double(label: impl Into<String>, samples_16k: Vec<f32>, chunk_samples_16k: usize) -> Self`, `pub fn with_default_vad_frame(label: impl Into<String>, samples_16k: Vec<f32>) -> Self`, `pub fn total_samples_16k(&self) -> usize`)

## src/voice/pipeline.rs — автомат голосовой сессии `VoiceSessionPipeline`, внутренние подшаги `InternalCaptureSubstate`, гейтинг `PartialTranscript` и `SpeculativeContextTracker` (п. 4–5 `8.md`), статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct VoiceSessionConfig { pub followup_window_ms: u32, pub pre_roll_ms: u32, pub min_speech_ms: u32, pub hangover_ms: u32, pub end_pause_ms: u32, pub clause_continuation_pause_ms: u32, pub max_duration_ms: u32, pub dictation_mode: bool, pub dictation_end_pause_ms: u32 }` (`pub fn validate(&self) -> Result<(), String>`, `pub fn effective_end_pause_ms(&self, trailing_text_hint: &str) -> u32`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum InternalCaptureSubstate { Standby, SpeechDetected, WakeScanning, WakeConfirmed, CapturingQuery, Endpointing, Finalizing, Submitted, ReadyForNextWake, DeviceError }` (`pub fn to_public_voice_state(self, active_request_thinking: bool, tts_speaking_or_queued: bool) -> VoiceState`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SpeculativeContextSnapshot { pub voice_session: VoiceSessionId, pub revision: u32, pub based_on_partial: String, pub candidate_keywords: Vec<String> }`
- `#[derive(Debug, Clone, Default)] pub struct SpeculativeContextTracker` (`pub fn new() -> Self`, `pub fn current(&self) -> Option<&SpeculativeContextSnapshot>`, `pub fn invalidated_count(&self) -> u64`, `pub fn clear(&mut self)`, `pub fn on_post_wake_partial(&mut self, ev: &PartialTranscriptEvent)`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum VoiceSessionExitOutcome { NoWake, NoSpeech { voice_session: VoiceSessionId }, ControlCommand { voice_session: VoiceSessionId, command: String }, Cancelled { voice_session: VoiceSessionId }, MaxDuration { voice_session: VoiceSessionId, request_id: Option<RequestId> }, SubmittedRequest { voice_session: VoiceSessionId, request_id: RequestId, inbound: InboundMessage }, DeviceError { reason: String } }`
- `#[derive(Debug, Clone, PartialEq)] pub struct PipelineTickReport { pub internal_substate: InternalCaptureSubstate, pub public_voice_state: VoiceState, pub emitted_ui_events: Vec<UiEvent>, pub last_stt_result: Option<SttResult>, pub session_exit: Option<VoiceSessionExitOutcome> }`
- `pub struct VoiceSessionPipeline` (`pub fn new(...) -> Result<Self, VoiceError>`, `pub fn public_voice_state(&self) -> VoiceState`, `pub fn internal_substate(&self) -> InternalCaptureSubstate`, `pub fn speculative_tracker(&self) -> &SpeculativeContextTracker`, `pub fn history(&self) -> &AudioHistory`, `pub fn history_mut(&mut self) -> &mut AudioHistory`, `pub fn update_downstream_lifecycle(...) -> Vec<UiEvent>`, `pub fn report_device_error(&mut self, reason: impl Into<String>) -> PipelineTickReport`, `pub async fn process_16k_chunk<V: Vad>(...) -> Result<PipelineTickReport, VoiceError>`, `pub async fn flush_at_eof(...) -> Result<Option<PipelineTickReport>, VoiceError>`, `pub async fn replay_all_from_source<S: AudioInputSource, V: Vad>(...) -> Result<Vec<PipelineTickReport>, VoiceError>`)

## src/voice/tts_normalizer.rs — потоковая сегментация предложений `StatefulSentenceSplitter` и нормализация текста для TTS `TtsTextNormalizer` с защитой от произнесения «Джарвис» (п. 2–4 `9.md`, Приложение А), статус: done
- `pub const DEFAULT_TTS_NORMALIZER_VERSION: u32 = 1;`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)] pub enum SpeechFormattingMode { ConversationalSafe, ReadFull }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct PhoneticsDictionary { pub version: u32, pub wake_word_replacement: String, pub forbidden_wake_stems: Vec<String>, pub code_block_spoken_placeholder: String, pub table_spoken_placeholder: String, pub stress_overrides: BTreeMap<String, String>, pub homographs_conservative: BTreeMap<String, String>, pub abbreviations: BTreeMap<String, String>, pub latin_terms: BTreeMap<String, String>, pub units: BTreeMap<String, String> }` (`pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, VoiceError>`, `pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct SentenceSplitterConfig { pub max_sentence_chars: usize, pub min_sentence_chars: usize }`
- `#[derive(Debug, Clone)] pub struct StatefulSentenceSplitter` (`pub fn new(config: SentenceSplitterConfig) -> Self`, `pub fn config(&self) -> &SentenceSplitterConfig`, `pub fn push_text(&mut self, chunk: &str) -> Vec<String>`, `pub fn finish(&mut self) -> Option<String>`, `pub fn reset(&mut self)`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct NormalizedTtsPhrase { pub original_text: String, pub spoken_text: String, pub wake_word_filtered: bool, pub urls_stripped: usize, pub code_blocks_replaced: usize, pub normalizer_version: u32 }`
- `#[derive(Debug, Clone)] pub struct TtsTextNormalizer` (`pub fn new(dictionary: PhoneticsDictionary) -> Self`, `pub fn dictionary(&self) -> &PhoneticsDictionary`, `pub fn normalizer_version(&self) -> u32`, `pub fn normalize_for_speech(&self, raw_text: &str, mode: SpeechFormattingMode) -> NormalizedTtsPhrase`, `pub fn contains_forbidden_wake_word(&self, text: &str) -> bool`)
- `pub fn cardinal_ru_u64(n: u64) -> String`

## src/voice/tts_cache.rs — дисковый кэш синтезированного PCM `TtsAudioCache` с SHA-256 ключом и JSON-метаданными формата (п. 7 `9.md`), статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TtsCacheKeyInputs { pub normalized_text: String, pub model_sha256: String, pub voice_id: String, pub speaker_id: i32, pub sample_rate_hz: u32, pub normalizer_version: u32, pub length_scale_milli: u32, pub noise_scale_milli: u32, pub noise_w_milli: u32 }` (`pub fn text_sha256(&self) -> String`, `pub fn compute_key(&self) -> TtsCacheKey`)
- `#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub struct TtsCacheKey(pub String)` (`pub fn as_str(&self) -> &str`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct CachedPcmMetadata { pub cache_key: String, pub text_sha256: String, pub model_sha256: String, pub voice_id: String, pub speaker_id: i32, pub sample_rate_hz: u32, pub channels: u8, pub sample_count: usize, pub pcm_sha256: String, pub normalizer_version: u32, pub length_scale_milli: u32, pub noise_scale_milli: u32, pub noise_w_milli: u32, pub created_at_utc: String }` (`pub fn matches_inputs(&self, inputs: &TtsCacheKeyInputs, expected_key: &TtsCacheKey) -> bool`)
- `#[derive(Debug, Clone, PartialEq)] pub struct CachedTtsAudio { pub metadata: CachedPcmMetadata, pub samples_f32: Vec<f32> }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct TtsCacheConfig { pub enabled: bool, pub cache_dir: PathBuf, pub max_entries: usize }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone)] pub struct TtsAudioCache` (`pub fn new(config: TtsCacheConfig) -> Result<Self, VoiceError>`, `pub fn config(&self) -> &TtsCacheConfig`, `pub fn get(&self, inputs: &TtsCacheKeyInputs) -> Result<Option<CachedTtsAudio>, VoiceError>`, `pub fn put(&self, inputs: &TtsCacheKeyInputs, samples_f32: &[f32]) -> Result<CachedPcmMetadata, VoiceError>`, `pub fn invalidate_all(&self) -> Result<usize, VoiceError>`)

## src/voice/tts.rs — контракт `TtsEngine` (Ядро §6), базовый движок `PiperEngine`, правило кандидатов `TtsCandidatePolicyConfig`, `SidecarTtsEngine` и `ScriptedTtsEngine` (п. 5 `9.md`), статус: done
- `pub const MANIFEST_KEY_PIPER_MODEL: &str = "piper_ru_model"; pub const MANIFEST_KEY_PIPER_CONFIG: &str = "piper_ru_config"; pub const DEFAULT_PIPER_SAMPLE_RATE_HZ: u32 = 22_050;`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)] pub enum TtsBackendChoice { Piper, Sidecar }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct TtsCandidatePolicyConfig { pub max_ram_overhead_mb: u64, pub min_free_system_ram_mb: u64, pub owner_approved_listening_check: bool }` (`pub fn evaluate_candidate_switch(&self, observed_ram_overhead_mb: u64, observed_free_system_ram_mb: u64, license_allows_personal_use: bool) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct TtsConfig { pub enabled: bool, pub backend: TtsBackendChoice, pub preferred_output_device: Option<String>, pub phonetics_dict_path: PathBuf, pub piper_binary_path: Option<PathBuf>, pub piper_model_key: String, pub piper_config_key: String, pub espeak_data_dir: Option<PathBuf>, pub voice_id: String, pub speaker_id: i32, pub sample_rate_hz: u32, pub num_threads: u32, pub length_scale_milli: u32, pub noise_scale_milli: u32, pub noise_w_milli: u32, pub formatting_mode: SpeechFormattingMode, pub max_text_segments_queue: usize, pub max_queued_pcm_duration_ms: u32, pub max_parallel_synth_jobs: usize, pub splitter: SentenceSplitterConfig, pub cache: TtsCacheConfig, pub candidate_policy: TtsCandidatePolicyConfig }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TtsModelMetadata { pub backend_id: String, pub model_key: String, pub model_sha256: String, pub voice_id: String, pub speaker_id: i32, pub sample_rate_hz: u32, pub license: String, pub personal_use_allowed: bool, pub is_test_double: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum TtsBackendAvailability { Ready(TtsModelMetadata), Disabled { model_key: String, reason: String } }` (`pub fn is_ready(&self) -> bool`)
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct TtsSynthesisRequest { pub spoken_text: String, pub speaker_id: i32, pub length_scale_milli: u32, pub noise_scale_milli: u32, pub noise_w_milli: u32 }`
- `#[derive(Debug, Clone, PartialEq)] pub struct TtsSynthesizedAudio { pub samples_f32: Vec<f32>, pub sample_rate_hz: u32, pub from_cache: bool }`
- `pub trait TtsEngine: Send + Sync { fn availability(&self) -> &TtsBackendAvailability; fn metadata(&self) -> Option<&TtsModelMetadata>; fn synthesize(&self, request: &TtsSynthesisRequest, abort_flag: &AtomicBool) -> Result<TtsSynthesizedAudio, VoiceError>; }`
- `pub struct PiperEngine` (`pub fn from_manifest_or_disabled(cfg: &TtsConfig, manifest: Option<&ModelsManifest>) -> Self`)
- `pub struct SidecarTtsEngine` (`pub fn new_checked(...) -> Self`)
- `pub struct ScriptedTtsEngine` (`pub fn new_test_double<F>(voice_id: impl Into<String>, sample_rate_hz: u32, handler: F) -> Self`)

## src/voice/playback.rs — координатор озвучки `TtsPlaybackController`, приём только `ResponseSegment` после gate, ограниченные очереди, ресемплинг вне callback и мгновенная отмена (п. 1, 6, 8 `9.md`), статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OutputDeviceFormat { pub device_name: String, pub sample_rate_hz: u32, pub channels: u8 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum SegmentSpeechRejection { PolicyTextOnly, UnverifiedSignificantSegment, DisputedVerificationState, StaleOrCancelledGeneration { generation: GenerationId }, EmptyAfterNormalization, TextQueueFull { max_segments: usize }, PcmDurationLimitExceeded { max_duration_ms: u32 }, OutputDeviceUnavailable { fallback_to_text_only: bool, reason: String } }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)] pub struct TtsPlaybackMetricsSnapshot { pub segments_accepted: u64, pub segments_rejected_policy_or_unverified: u64, pub phrases_synthesized: u64, pub cache_hits: u64, pub late_chunks_dropped: u64, pub cancellations_count: u64, pub last_logical_stop_latency_ms: Option<u64>, pub last_audible_stop_latency_ms: Option<u64>, pub output_device_failures: u64 }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct TtsSpeakingLifecycleState { pub is_speaking_or_queued: bool, pub active_request: Option<RequestId>, pub active_generation: Option<GenerationId>, pub current_tts_utterance: Option<String> }`
- `pub trait AudioOutputSink: Send + Sync { fn output_format(&self) -> Result<OutputDeviceFormat, VoiceError>; fn enqueue_device_pcm(&self, generation: GenerationId, interleaved_samples: &[f32]) -> Result<(), VoiceError>; fn stop_and_mute_immediately(&self) -> u64; fn queued_duration_ms(&self) -> u32; fn is_test_double(&self) -> bool; }`
- `pub struct InMemoryAudioOutputSink` (`pub fn new_test_double(...) -> Self`, `pub fn set_simulate_device_failure(&self, fail: bool)`, `pub fn is_muted(&self) -> bool`, `pub fn total_queued_interleaved_samples(&self) -> usize`, `pub fn pop_next_played_chunk(&self) -> Option<(GenerationId, Vec<f32>)>`)
- `pub struct TtsPlaybackController` (`pub fn new(...) -> Self`, `pub fn submit_verified_segment(&self, segment: &ResponseSegment) -> Result<usize, SegmentSpeechRejection>`, `pub fn finish_generation(&self, generation: GenerationId) -> Result<usize, SegmentSpeechRejection>`, `pub fn mark_playback_drained(&self, generation: GenerationId)`, `pub fn cancel_generation(&self, generation: Option<GenerationId>) -> Vec<UiEvent>`, `pub fn lifecycle_state(&self) -> TtsSpeakingLifecycleState`, `pub fn metrics_snapshot(&self) -> TtsPlaybackMetricsSnapshot`, `pub fn drain_aec_reference_16k(&self, max_samples: usize) -> Vec<f32>`, `pub fn handle_device_failure_ui_events(&self, reason: &str) -> Vec<UiEvent>`)
- `pub fn resample_linear_f32(input: &[f32], src_rate_hz: u32, dst_rate_hz: u32) -> Vec<f32>`
- `pub fn upmix_mono_to_channels(mono: &[f32], channels: u8) -> Vec<f32>`

## src/voice/aec.rs — синхронизация таймлайнов `EchoReferenceTimeline` (capture/render, delay estimate, clock drift, discontinuity reset) и контракт `EchoCanceller` (п. 3–4 `10.md`, ADR-0004), статус: done
- `pub const AEC_SAMPLE_RATE_HZ: u32 = 16_000; pub const AEC_DEFAULT_FRAME_SAMPLES: usize = 160;`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)] pub enum AecBackendChoice { NlmsAdaptive, WindowsSystemVoiceDsp, Passthrough }` (`pub fn as_str(self) -> &'static str`)
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct AecConfig { pub backend: AecBackendChoice, pub frame_samples: usize, pub filter_length_samples: usize, pub max_delay_ms: u32, pub nlms_step_size: f32, pub nlms_regularization: f32, pub double_talk_hold_frames: u32, pub nlp_attenuation_db: f32, pub max_clock_drift_ppm: f32, pub discontinuity_gap_samples: u64 }` (`pub fn validate(&self) -> Result<(), String>`, `pub fn max_delay_samples(&self) -> usize`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct AecBackendMetadata { pub backend_id: String, pub supported_os: Vec<String>, pub frame_samples: usize, pub sample_rate_hz: u32, pub dependencies: String, pub license: String, pub double_talk_behavior: String, pub supports_delay_estimation: bool, pub system_dsp_active: bool, pub is_test_double: bool }`
- `#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)] pub struct TimelineSyncSnapshot { pub capture_sample_index: u64, pub render_sample_index: u64, pub estimated_delay_samples: usize, pub estimated_delay_ms: f32, pub estimated_drift_ppm: f32, pub discontinuity_resets: u64, pub reference_available: bool }`
- `pub struct EchoReferenceTimeline` (`pub fn new(config: &AecConfig) -> Result<Self, VoiceError>`, `pub fn reset(&mut self)`, `pub fn push_render_reference(&mut self, render_start_sample: u64, samples_16k: &[f32])`, `pub fn align_reference_for_capture(&mut self, capture_start_sample: u64, capture_frame_16k: &[f32]) -> (Vec<f32>, TimelineSyncSnapshot)`, `pub fn snapshot(&self) -> TimelineSyncSnapshot`)
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct AecFrameOutput { pub cleaned_capture_16k: Vec<f32>, pub residual_echo_ratio: f32, pub erle_db: f32, pub double_talk_detected: bool, pub echo_present: bool, pub timeline: TimelineSyncSnapshot }`
- `pub trait EchoCanceller: Send { fn metadata(&self) -> &AecBackendMetadata; fn reset(&mut self); fn push_render_reference(&mut self, render_start_sample: u64, render_samples_16k: &[f32]); fn process_capture_chunk(&mut self, capture_start_sample: u64, capture_samples_16k: &[f32]) -> Result<AecFrameOutput, VoiceError>; fn timeline_snapshot(&self) -> TimelineSyncSnapshot; }`
- `pub struct NlmsEchoCanceller` (`pub fn new(config: AecConfig) -> Result<Self, VoiceError>`)
- `pub struct WindowsVoiceDspProbeBackend` (`pub fn new(config: AecConfig, system_dsp_detected: bool) -> Result<Self, VoiceError>`)
- `pub struct PassthroughEchoCanceller` (`pub fn new(config: AecConfig) -> Result<Self, VoiceError>`)
- `pub struct ScriptedEchoCanceller` (`pub fn new_test_double<F>(handler: F) -> Self`)
- `pub fn build_echo_canceller(config: &AecConfig) -> Result<Box<dyn EchoCanceller>, VoiceError>`

## src/voice/barge_in.rs — режимы `DuplexMode`, единый stop через `CoreHandle::cancel`, `DuplexVoiceController` и метрики `BargeInEvaluationReport` (п. 1, 2, 5–7 `10.md`), статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)] pub enum DuplexMode { Headphones, SpeakersWithAec, SpeakersHalfDuplexWake, HalfDuplexStrict }` (`pub fn as_str(self) -> &'static str`, `pub fn allows_free_speech_barge_in(self) -> bool`, `pub fn allows_new_wake_command_during_tts(self) -> bool`, `pub fn safer_fallback(self) -> Self`)
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct FreeBargeInConfig { pub enabled: bool, pub min_speech_duration_ms: u32, pub vad_hysteresis_hold_frames: u32, pub max_residual_echo_ratio: f32, pub min_erle_db: f32, pub min_energy_above_echo_db: f32 }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct DuplexConfig { pub mode: DuplexMode, pub tts_ducking_gain: f32, pub max_false_interruptions_per_hour: f32, pub auto_downgrade_on_high_far: bool, #[serde(default)] pub aec: AecConfig, #[serde(default)] pub free_barge_in: FreeBargeInConfig }` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum BargeInTriggerReason { WakeStopCommand { matched_phrase: String }, WakeNewCommand { trailing_query: String }, FreeSpeechDoubleTalk { sustained_ms: u32 }, ExplicitNonVoiceStop { source: Channel } }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct BargeInDecision { pub interrupted: bool, pub reason: Option<BargeInTriggerReason>, pub invalidated_generation: Option<GenerationId>, pub pre_roll_start_sample: Option<u64>, pub effective_mode: DuplexMode }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct DuplexDiagnosticsSnapshot { pub configured_mode: DuplexMode, pub effective_mode: DuplexMode, pub fallback_reason: Option<String>, pub tts_ducking_gain: f32, pub aec_metadata: AecBackendMetadata, pub timeline: TimelineSyncSnapshot, pub false_interruptions_count: u64, pub valid_interruptions_count: u64 }`
- `pub struct DuplexVoiceController` (`pub fn new(...) -> Result<Self, VoiceError>`, `pub fn from_config(config: DuplexConfig, owner_user_id: UserId) -> Result<Self, VoiceError>`, `pub fn config(&self) -> &DuplexConfig`, `pub fn effective_mode(&self) -> DuplexMode`, `pub fn set_mode(&mut self, mode: DuplexMode, reason: Option<String>)`, `pub fn downgrade_to_safer_mode(&mut self, reason: impl Into<String>) -> DuplexMode`, `pub fn record_false_interruption(&mut self, observed_hours: f64) -> Option<DuplexMode>`, `pub fn trigger_unified_stop(&mut self, source: Channel, core: &CoreHandle, playback: &TtsPlaybackController) -> BargeInDecision`, `pub fn process_speaking_capture_step(...) -> Result<(AecFrameOutput, BargeInDecision), VoiceError>`, `pub fn diagnostics(&self) -> DuplexDiagnosticsSnapshot`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum DoubleTalkScenarioKind`
- `#[derive(Debug, Clone, PartialEq)] pub struct DoubleTalkCorpusCase`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct BargeInEvaluationReport` (`pub fn evaluate_corpus(evaluated_mode: DuplexMode, max_far_per_hour: f64, cases: &[DoubleTalkCorpusCase]) -> Self`, `pub fn format_markdown(&self) -> String`)

## src/skills/workspace_types.rs — типы конфигурации, двухфазных патчей, карантина и песочницы Этапа 11 (ADR-0005), статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)] pub enum FileCapabilityKind { Read, List, Create, Modify, Delete, Execute }` (`pub fn to_security_capability(self) -> Capability`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] #[serde(deny_unknown_fields)] pub struct AllowedRootSpec { pub root_id: String, pub path: PathBuf, pub allowed_ops: BTreeSet<FileCapabilityKind>, pub sensitive_read: bool, pub max_file_bytes: usize }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)] pub enum BackupPolicy { RequiredBeforeModify, SkipBackupLowValueTemp }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] #[serde(deny_unknown_fields)] pub struct QuarantinePolicyConfig { pub quarantine_dir: PathBuf, pub retention_days: u32, pub allow_permanent_purge_after_retention: bool }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum FileContentKind { Utf8Text, EmptyNewFile, BinaryRejected }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SingleFilePatchProposal`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct MultiFilePatchProposal`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct QuarantineEntryManifest`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub enum SymbolBackendKind { LexicalRustAndCommonParser, Unavailable }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] #[serde(deny_unknown_fields)] pub struct TestProfileSpec`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)] pub enum SandboxExecutionMode { StrictWindowsJobAndRestrictedToken, ResourceBoundedUnsandboxedWithExplicitOwnerGrant, Disabled }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] #[serde(deny_unknown_fields)] pub struct SandboxLimitsConfig`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct WorkspaceSkillsConfig` (`pub fn validate(&self) -> Result<(), String>`)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)] pub struct SandboxExecutionReport`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)] pub enum WorkspaceSkillError`
- `pub trait ProcessSandboxRunner: Send + Sync { fn execute_profile<'a>(...) -> Pin<Box<dyn Future<Output = Result<SandboxExecutionReport, WorkspaceSkillError>> + Send + 'a>>; }`

## src/skills/path_guard.rs — реестр разрешённых корней, handle-relative доступ на `cap-std`, проверка `FILE_ATTRIBUTE_REPARSE_POINT` и `GetFileInformationByHandle` против TOCTOU (п. 1–2 `11.md`), статус: done
- `pub const WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct FileHandleIdentity { pub volume_serial: u64, pub file_index: u128, pub size_bytes: u64, pub is_reparse_point: bool }`
- `pub struct VerifiedWorkspacePath`
- `#[derive(Debug, Clone)] pub struct WorkspacePathGuard` (`pub fn new(roots: Vec<AllowedRootSpec>) -> Result<Self, WorkspaceSkillError>`, `pub fn get_root(&self, root_id: &str) -> Result<&AllowedRootSpec, WorkspaceSkillError>`, `pub fn roots(&self) -> &BTreeMap<String, AllowedRootSpec>`, `pub fn resolve_file_in_root(...) -> Result<VerifiedWorkspacePath, WorkspaceSkillError>`, `pub fn resolve_directory_in_root(...) -> Result<(AllowedRootSpec, PathBuf, PathBuf, Dir), WorkspaceSkillError>`)
- `pub fn read_verified_utf8_file(verified: &VerifiedWorkspacePath) -> Result<(String, String, FileHandleIdentity), WorkspaceSkillError>`
- `pub fn sha256_bytes_hex(bytes: &[u8]) -> String`
- `pub fn is_std_metadata_reparse_or_symlink(meta: &fs::Metadata) -> bool`
- `pub fn is_cap_metadata_reparse_or_symlink(meta: &CapMetadata) -> bool`
- `pub fn inspect_open_file_identity(file: &CapFile, display_path: &str) -> Result<FileHandleIdentity, WorkspaceSkillError>`

## src/skills/file_ops.rs — двухфазные патчи (`similar`), бэкапы, откат многофайловых изменений, карантин удаления и навыки `fs.read`, `fs.list`, `fs.apply_patch`, `fs.delete` (п. 3 `11.md`), статус: done
- `pub const EMPTY_NEW_FILE_BASE_HASH: &str = "new_file_absent";`
- `pub fn compute_unified_diff(display_path: &str, base_content: &str, proposed_content: &str) -> (String, String)`
- `pub fn prepare_single_file_patch(...) -> Result<SingleFilePatchProposal, WorkspaceSkillError>`
- `pub fn prepare_multi_file_patch(...) -> Result<MultiFilePatchProposal, WorkspaceSkillError>`
- `pub fn apply_single_file_patch(...) -> Result<Option<PathBuf>, WorkspaceSkillError>`
- `pub fn apply_multi_file_patch(...) -> Result<Vec<String>, WorkspaceSkillError>`
- `pub fn quarantine_delete_file(...) -> Result<QuarantineEntryManifest, WorkspaceSkillError>`
- `pub struct FsReadSkill`, `pub struct FsListSkill`, `pub struct FsApplyPatchSkill`, `pub struct FsDeleteSkill`

## src/skills/sandbox.rs — исполнение тест-профилей в Windows Job Object, очистка секретов из окружения и ограничение `stdout`/`stderr` (п. 5 `11.md`), статус: done
- `pub fn is_forbidden_secret_or_home_env_key(key: &str) -> bool`
- `pub fn validate_test_filter_arg(raw_filter: &str) -> Result<String, WorkspaceSkillError>`
- `pub fn build_sanitized_environment(profile: &TestProfileSpec, isolated_run_dir: &Path) -> BTreeMap<String, String>`
- `pub struct WindowsJobObjectGuard` (cfg `windows`: `create_and_configure`, `assign_process_raw_handle`, `terminate_all`)
- `#[derive(Debug, Clone)] pub struct WindowsJobSandboxRunner` (`pub fn new(strict_os_filesystem_network_jail_verified: bool) -> Self`)
- `pub struct ScriptedSandboxRunner` (`pub fn new_test_double<F>(handler: F) -> Self`)

## src/skills/coding.rs — навыки разработки кода `code.tree`, `code.read_range`, `code.search`, `code.symbols`, `code.patch_propose`, `code.patch_apply`, `code.run_test_profile` (п. 4 `11.md`), статус: done
- `pub struct CodeTreeSkill`, `pub struct CodeReadRangeSkill`, `pub struct CodeSearchSkill`, `pub struct CodeSymbolsSkill`, `pub struct CodePatchProposeSkill`, `pub struct CodePatchApplySkill`, `pub struct CodeRunTestProfileSkill`
- `pub fn register_stage11_workspace_skills(catalog: &SkillCatalog, config: &WorkspaceSkillsConfig, sandbox_runner: Arc<dyn ProcessSandboxRunner>) -> Result<Arc<WorkspacePathGuard>, SkillError>`

## Тесты, инструменты и бенчмарки
- `tools/kws/pipeline.py`, `tools/kws/README.md` — офлайн-конвейер подготовки данных, сплитов, negative mining, сверки препроцессинга и экспорта ONNX (п. 5 `7.md`), статус: done.
- `tests/stage7a_audio_pipeline_and_vad_tests.rs`, `tests/stage7b_wake_pipeline_training_and_metrics_tests.rs` и все тесты этапов 0..6.5B — done.
- `benches/wiki_retrieval_bench.rs` — done.

## Запланированные каналы и модули (НЕ v1, кода нет)
- `BraveProvider` (web) — planned.
- Голосовые сообщения внутри Telegram — planned после этапа 8.
- Почта, соцсети, другие мессенджеры — planned (вне v1).
