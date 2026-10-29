<!-- docs/FILE_MAP.md -->
# FILE_MAP (обновлено: этап 5B / done-5b)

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
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ApprovalDecision { pub operation: OperationId, pub user: UserId, pub vote: ApprovalVote, pub nonce: Uuid, pub decided_at: jiff::Timestamp }` (`pub fn new(...) -> Self`)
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

## Storage / Telemetry / Adapters / LLM / Wiki / Web
- `src/storage/repositories.rs` — `SessionRecord`, `RequestRecord`, `OperationRecord`, `OperationEventRecord`, `ApprovalRecord`, `DurableJobStubRecord`; `upsert_session_tx`, `insert_request_from_context_tx`, `update_request_state_tx`, `get_request_by_id`, `insert_operation_tx`, `append_operation_event_tx`, `complete_operation_tx` (защита инварианта N4 от перезаписи `succeeded`), `get_operation_by_id`, `list_operation_events`, `insert_approval_tx`, `update_approval_status_tx`, `get_approval_by_operation_id`, `upsert_durable_job_stub_tx`, `get_durable_job_stub`. Статус: done.
- `src/storage/*`, `src/telemetry/*`, `src/adapters/*`, `src/llm/*`, `src/wiki/*`, `src/web/*` — статус: done.

## Skills (Этап 5A + 5B — done)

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

## src/skills/types.rs — канонические типы паспорта навыка `SkillDescriptor`, результата `SkillExecutionResult`, ошибок `SkillError` и трейта `Skill`, статус: done
- Все типы 5A + новые варианты `SkillError`: `ApprovalRejected`, `ApprovalExpired`, `ApprovalStateChanged`, `CancelledBeforeExecution`.
- Расширение трейта `Skill`: `fn build_approval_preview`, `fn expected_resource_revision`, `fn content_attachment_hashes`, `fn is_reversible_low_risk`.

## src/skills/catalog.rs, src/skills/builtin.rs, src/skills/executor.rs — статус: done
- В `SkillExecutor` добавлены `pub fn with_approval_manager(self, approval_manager: ApprovalManager) -> Self` и `pub fn approval_manager(&self) -> Option<&ApprovalManager>`.

## Тесты и бенчмарки
- `tests/llm_stream_tests.rs`, `tests/stage1a_core_and_storage_tests.rs`, `tests/stage1b_control_loop_tests.rs`, `tests/stage2a_wiki_core_tests.rs`, `tests/stage2b_wiki_llm_sync_tests.rs`, `tests/stage3_retrieval_and_budget_tests.rs`, `tests/stage4a_web_lookup_snippet_tests.rs`, `tests/stage4b_web_fetcher_ssrf_cache_extractor_tests.rs`, `tests/stage5a_skills_catalog_and_executor_tests.rs`, `tests/stage5b_approvals_verifier_gate_and_limits_tests.rs` — done.
- `benches/wiki_retrieval_bench.rs` — done.