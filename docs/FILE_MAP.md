<!-- docs/FILE_MAP.md -->
# FILE_MAP (обновлено: этап 4A / done-4a)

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

## Core / Security / Skills / Storage / Telemetry / Adapters / LLM / Wiki
- `src/core/*` — `CoreHandle`, `RequestContext`, `UiEvent`, `PrioritySchedulerQueue`, `CpuPool`, `ResourceGovernor`, `EntityLockManager`, `Orchestrator`, `ShutdownReport`. Статус: done.
- `src/security/*` — `TrustSource`, `IdentityContext`, `ApprovalVote`, `ApprovalDecision`, `Capability`, `ApprovalRequired`, `Denied`, `PolicyDecision`, `PolicyError`, `SecurityPolicy`. Статус: done.
- `src/skills/*` — `VerificationState`, `SpeechPolicy`, `ResponseSegment`, `SkillRiskClass`, `SkillDescriptor`, `SkillContext`, `SkillExecutionOutput`, trait `Skill`, `EchoReadOnlyTestSkill`, `GateMode`, `PassThroughGate`. Статус: partial (5A/5B).
- `src/storage/*`, `src/telemetry/*`, `src/adapters/*` — done.
- `src/llm/*` — `LlamaHttpClient`, `SseByteStreamDecoder`, `LlmRequest`, `LlmEvent`, `StatefulOutputParser`, `LlmScheduler`, `TokenBudgetManager`, `PromptBuilder`, `EvidenceBlock`. Статус: done.
- `src/wiki/*` — `WikiEngine`, `RussianNormalizer`, `SemanticIndex`, `WikiRetriever`, `ContextItem`, `ContextCandidates` и модули конвейера 2A/2B/3. Статус: done.

## Web (Этап 4A — сниппет-режим; Этап 4B — planned)

## src/web/mod.rs — фасад и координатор `WebLookupEngine`, статус: partial (4A done, 4B fetcher/extractor planned)
- `pub mod privacy; pub mod profiles; pub mod provider; pub mod types;`
- `#[derive(Clone)] pub struct WebLookupEngine`
  - `pub fn new(config: WebConfig, primary_provider: Arc<dyn SearchProvider>, experimental_fallback_provider: Option<Arc<dyn SearchProvider>>, privacy_guard: Arc<OutboundPrivacyGuard>) -> Self`
  - `pub fn from_config(config: WebConfig, known_secrets: Vec<String>) -> Result<Self, WebError>`
  - `pub fn config(&self) -> &WebConfig`
  - `pub fn privacy_guard(&self) -> &Arc<OutboundPrivacyGuard>`
  - `pub async fn lookup(&self, request: LookupRequest, cancel: CancellationToken) -> Result<EvidencePacket, WebError>`
  - `pub async fn to_prompt_evidence_blocks(&self, packet: &EvidencePacket, max_evidence_tokens: u32, budget_mgr: Option<&TokenBudgetManager>) -> Vec<EvidenceBlock>`
  - `pub async fn check_primary_provider_health(&self, cancel: CancellationToken) -> ProviderHealthReport`

## src/web/types.rs — типы контракта `web.lookup`, конфигурации провайдеров и `EvidencePacket`, статус: done
- `pub mod ts_serde` (`serialize`, `deserialize`)
- `pub mod opt_ts_serde` (`serialize`, `deserialize`)
- `#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub struct WebSourceId(pub String)` (`pub fn as_str(&self) -> &str`)
- `#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)] pub struct EvidenceId(pub String)` (`pub fn as_str(&self) -> &str`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum LookupDepth { Fast, Standard, Research }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum AnswerForm { Brief, Normal, Detailed }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum FreshnessRequirement { Any, PastDay, PastWeek, PastMonth, PastYear }`
  - `pub fn searxng_time_range(self) -> Option<&'static str>`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct LookupBudget { pub max_queries: usize, pub max_parallel_queries: usize, pub max_sources: usize, pub max_pages_to_fetch: usize, pub max_evidence_tokens: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct LookupPrivacyContext { pub allow_personal_wiki_details: bool, pub approved_personal_terms: Vec<String>, pub redact_local_paths_and_secrets: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct LookupRequest { pub primary_query: String, pub aspects: Vec<String>, pub locale: String, pub language: String, pub depth: LookupDepth, pub answer_form: AnswerForm, pub freshness: FreshnessRequirement, pub deadline_ms: u64, pub budget: Option<LookupBudget>, pub privacy: LookupPrivacyContext }`
  - `pub fn new_fast(query: impl Into<String>) -> Self`
  - `pub fn deadline_duration(&self) -> Duration`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SourceKind { SearchEngineResult, OfficialDocumentation, NewsOrArticle, ForumOrDiscussion, RepositoryOrCode, UnknownWeb }`
  - `pub fn classify_by_url(raw_url: &str) -> Self`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SourceFetchStatus { NotFetched, Fetched, SkippedByBudget, BlockedByPolicy, Failed }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WebSource { pub id: WebSourceId, pub search_result_url: String, pub final_url: Option<String>, pub title: String, pub fetched_at: Option<Timestamp>, pub published_at: Option<String>, pub snippet_hash: String, pub content_hash: Option<String>, pub source_kind: SourceKind, pub fetch_status: SourceFetchStatus, pub provider_name: String, pub upstream_engines: Vec<String> }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum EvidenceKind { SnippetOnly, FullTextExcerpt }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum EvidenceLocator { SearchResultRank { query: String, rank: usize }, DocumentSection { heading_path: Vec<String>, paragraph_index: usize, char_range: (usize, usize) } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct EvidenceItem { pub id: EvidenceId, pub source_id: WebSourceId, pub exact_quote: String, pub locator: EvidenceLocator, pub relevant_aspect: String, pub kind: EvidenceKind, pub verification_state: VerificationState, pub limitations: Vec<String>, pub estimated_tokens: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct AspectCoverageStatus { pub aspect: String, pub covered_by_sources: Vec<WebSourceId>, pub has_verified_fulltext: bool, pub has_snippet_match: bool, pub conflict_note: Option<String> }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum CoverageStatus { Complete, Partial, Unavailable }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct CoverageReport { pub status: CoverageStatus, pub aspects: Vec<AspectCoverageStatus>, pub covered_aspects: Vec<String>, pub unverified_or_missing_aspects: Vec<String>, pub conflicts: Vec<String>, pub sufficiency_notes: Vec<String> }`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum UnavailableReason { ConnectionRefused, JsonFormatForbidden403, RateLimited429, UpstreamServerError5xx, CaptchaOrBotChallenge, TimeoutOrDeadlineExceeded, AllProvidersDisabled, PrivacyBlocked }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ProviderEngineDegradation { pub engine: String, pub reason: String }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum LookupAvailability { Available { provider: String, degraded_engines: Vec<ProviderEngineDegradation> }, Unavailable { provider: String, reason: UnavailableReason, diagnostic: String, retry_after_ms: Option<u64> } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct EvidencePacket { pub depth: LookupDepth, pub answer_form: AnswerForm, pub availability: LookupAvailability, pub executed_queries: Vec<String>, pub sources: Vec<WebSource>, pub evidence: Vec<EvidenceItem>, pub coverage: CoverageReport, pub elapsed_ms: u64 }`
  - `pub fn find_source(&self, id: &WebSourceId) -> Option<&WebSource>`
  - `pub fn is_available(&self) -> bool`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct SearxngConfig { pub enabled: bool, pub base_url: String, pub default_language: String, pub categories: Vec<String>, pub safesearch: u8, pub request_timeout_ms: u64, pub max_retries: usize, pub rate_limit_per_sec: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct DuckDuckGoHtmlConfig { pub enabled: bool, pub endpoint_url: String, pub request_timeout_ms: u64, pub min_interval_ms: u64 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WebConfig { pub searxng: SearxngConfig, pub duckduckgo_html: DuckDuckGoHtmlConfig, pub default_deadline_ms: u64, pub max_parallel_queries: usize, pub fast_max_sources: usize, pub standard_max_sources: usize, pub research_max_sources: usize, pub default_max_evidence_tokens: u32 }`
  - `pub fn validate(&self) -> Result<(), WebError>`
- `#[derive(Debug, Error)] pub enum WebError { InvalidConfig(String), EmptyQuery, PrivacyViolation { reason: String }, Cancelled, HttpClientBuild(String) }`
- `pub fn compute_snippet_sha256(snippet: &str) -> String`
- `pub(crate) fn split_http_url(raw: &str) -> Option<(&str, &str, &str)>`

## src/web/privacy.rs — проверка исходящей приватности поисковых запросов и аудит, статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum PrivacyViolationKind { SecretOrTokenDetected, LocalFilePathDetected, PrivateNetworkTargetDetected, UnapprovedPersonalWikiData }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct OutboundSearchAuditRecord { pub timestamp: Timestamp, pub provider_target: String, pub query_sha256: String, pub masked_query_preview: String, pub allowed: bool, pub violation_kind: Option<PrivacyViolationKind> }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ValidatedOutboundQuery { pub sanitized_query: String, pub query_sha256: String, pub masked_preview: String }`
- `pub struct OutboundPrivacyGuard`
  - `pub fn new(known_secrets: Vec<String>, forbidden_personal_markers: Vec<String>) -> Self`
  - `pub fn validate_query(&self, raw_query: &str, context: &LookupPrivacyContext, provider_target: &str) -> Result<ValidatedOutboundQuery, WebError>`
  - `pub fn recent_audit_records(&self) -> Vec<OutboundSearchAuditRecord>`

## src/web/profiles.rs — планировщик профилей `Fast` / `Standard` / `Research` и оценка покрытия сниппетов, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ExecutionProfilePlan { pub depth: LookupDepth, pub budget: LookupBudget, pub round1_queries: Vec<(String, String)>, pub allow_second_round_for_gaps: bool, pub snippet_sufficient_for_primary_answer: bool }`
- `pub fn build_execution_plan(request: &LookupRequest, config: &WebConfig) -> ExecutionProfilePlan`
- `pub fn plan_second_round_gap_queries(request: &LookupRequest, plan: &ExecutionProfilePlan, round1_coverage: &[AspectCoverageStatus]) -> Vec<(String, String)>`
- `pub fn evaluate_snippet_coverage(request: &LookupRequest, plan: &ExecutionProfilePlan, sources: &[WebSource], aspect_matches: &[(String, Vec<WebSourceId>)]) -> CoverageReport`

## src/web/provider.rs — трейт `SearchProvider`, `SearxngProvider` и `DuckDuckGoHtmlProvider`, статус: done (BraveProvider — planned)
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ProviderSearchQuery { pub query: String, pub language: String, pub locale: String, pub freshness: FreshnessRequirement, pub max_results: usize, pub page_no: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct RawSearchHit { pub url: String, pub title: String, pub snippet: String, pub published_date: Option<String>, pub engines: Vec<String> }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum ProviderSearchOutcome { Success { provider: String, hits: Vec<RawSearchHit>, degraded_engines: Vec<ProviderEngineDegradation> }, Unavailable { provider: String, reason: UnavailableReason, diagnostic: String, retry_after_ms: Option<u64> } }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ProviderHealthReport { pub provider: String, pub available: bool, pub reason: Option<UnavailableReason>, pub diagnostic: String }`
- `pub struct TokenBucketLimiter`
  - `pub fn new(min_interval: Duration) -> Self`
  - `pub async fn acquire(&self, cancel: &CancellationToken) -> Result<(), WebError>`
- `pub trait SearchProvider: Send + Sync`
  - `fn name(&self) -> &'static str`
  - `fn is_enabled(&self) -> bool`
  - `fn search<'a>(&'a self, query: &'a ProviderSearchQuery, deadline: Instant, cancel: CancellationToken) -> Pin<Box<dyn Future<Output = Result<ProviderSearchOutcome, WebError>> + Send + 'a>>`
- `pub struct SearxngProvider` (`pub fn new(config: SearxngConfig) -> Result<Self, WebError>`, `pub fn config(&self) -> &SearxngConfig`)
- `pub struct DuckDuckGoHtmlProvider` (`pub fn new(config: DuckDuckGoHtmlConfig) -> Result<Self, WebError>`, `pub fn config(&self) -> &DuckDuckGoHtmlConfig`)
- `BraveProvider` — статус: `planned` (кода нет до появления API-ключа).

## Тесты и бенчмарки
- `tests/llm_stream_tests.rs`, `tests/stage1a_core_and_storage_tests.rs`, `tests/stage1b_control_loop_tests.rs`, `tests/stage2a_wiki_core_tests.rs`, `tests/stage2b_wiki_llm_sync_tests.rs`, `tests/stage3_retrieval_and_budget_tests.rs`, `tests/stage4a_web_lookup_snippet_tests.rs` — done.
- `benches/wiki_retrieval_bench.rs` — done.

## Планируемые файлы
- Этап 5A / 5B: `src/skills/*` (реестр навыков, JSON Schema валидация, `web.lookup` как навык, полный gate/verifier и подтверждения).
- Этап 4B: `src/web/fetcher.rs`, `src/web/ssrf.rs`, `src/web/cache.rs`, `src/web/extractor.rs` (`public_fetcher`, SSRF-защита DNS/IP, кэш HTTP/текста и HTML-экстрактор).
- Далее: `src/voice/*`, `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `src/jobs/*`, `src/storage/backup.rs`.
- Вне v1: почта, соцсети, другие мессенджеры.