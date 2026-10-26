<!-- docs/FILE_MAP.md -->
# FILE_MAP (обновлено: этап 4B / done-4b)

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

## Web (Этапы 4A + 4B — done)

## src/web/mod.rs — фасад и координатор `WebLookupEngine`, статус: done
- `pub mod cache; pub mod extractor; pub mod fetcher; pub mod privacy; pub mod profiles; pub mod provider; pub mod ssrf; pub mod types;`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WebSourceSnapshotCandidate { pub source_id: WebSourceId, pub final_url: String, pub title: String, pub fetched_at: Option<Timestamp>, pub content_hash: String, pub clean_text: String }`
- `#[derive(Clone)] pub struct WebLookupEngine`
  - `pub fn new(config: WebConfig, primary_provider: Arc<dyn SearchProvider>, experimental_fallback_provider: Option<Arc<dyn SearchProvider>>, privacy_guard: Arc<OutboundPrivacyGuard>) -> Self`
  - `pub fn with_fetcher_and_cache(config: WebConfig, primary_provider: Arc<dyn SearchProvider>, experimental_fallback_provider: Option<Arc<dyn SearchProvider>>, privacy_guard: Arc<OutboundPrivacyGuard>, fetcher: Arc<PublicWebFetcher>, cache: Arc<WebCacheStore>) -> Self`
  - `pub fn with_cpu_pool(self, cpu_pool: CpuPool) -> Self`
  - `pub fn from_config(config: WebConfig, known_secrets: Vec<String>) -> Result<Self, WebError>`
  - `pub fn config(&self) -> &WebConfig`
  - `pub fn privacy_guard(&self) -> &Arc<OutboundPrivacyGuard>`
  - `pub fn cache(&self) -> &Arc<WebCacheStore>`
  - `pub async fn lookup(&self, request: LookupRequest, cancel: CancellationToken) -> Result<EvidencePacket, WebError>`
  - `pub fn verify_citation_id<'a>(&self, packet: &'a EvidencePacket, citation_id: &str) -> Result<(&'a EvidenceItem, &'a WebSource), WebError>`
  - `pub fn export_verified_snapshot_candidate(&self, packet: &EvidencePacket, source_id: &WebSourceId) -> Option<WebSourceSnapshotCandidate>`
  - `pub async fn to_prompt_evidence_blocks(&self, packet: &EvidencePacket, max_evidence_tokens: u32, budget_mgr: Option<&TokenBudgetManager>) -> Vec<EvidenceBlock>`
  - `pub async fn check_primary_provider_health(&self, cancel: CancellationToken) -> ProviderHealthReport`

## src/web/types.rs — типы контракта `web.lookup`, конфигурации провайдеров/fetcher/cache и `EvidencePacket`, статус: done
- `pub mod ts_serde` (`serialize`, `deserialize`), `pub mod opt_ts_serde` (`serialize`, `deserialize`)
- `WebSourceId`, `EvidenceId`, `LookupDepth`, `AnswerForm`, `FreshnessRequirement`, `LookupBudget`, `LookupPrivacyContext`, `LookupRequest`, `SourceKind`, `SourceFetchStatus`, `WebSource`, `EvidenceKind`, `EvidenceLocator`, `EvidenceItem`, `AspectCoverageStatus`, `CoverageStatus`, `CoverageReport`, `UnavailableReason`, `ProviderEngineDegradation`, `LookupAvailability`, `EvidencePacket`
- `SearxngConfig`, `DuckDuckGoHtmlConfig`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct FetcherConfig { pub enabled: bool, pub user_agent: String, pub connect_timeout_ms: u64, pub page_timeout_ms: u64, pub max_total_concurrent_fetches: usize, pub max_per_domain_concurrent_fetches: usize, pub min_domain_interval_ms: u64, pub max_redirects: usize, pub max_compressed_bytes: usize, pub max_decompressed_bytes: usize, pub max_html_parse_bytes: usize, pub allowed_ports: Vec<u16>, pub allow_http: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WebCacheConfig { pub enabled: bool, pub max_search_entries: usize, pub max_http_documents: usize, pub max_extracted_documents: usize, pub max_evidence_entries: usize, pub default_search_ttl_secs: u64, pub default_document_ttl_secs: u64 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WebConfig { pub searxng: SearxngConfig, pub duckduckgo_html: DuckDuckGoHtmlConfig, pub fetcher: FetcherConfig, pub cache: WebCacheConfig, pub default_deadline_ms: u64, pub max_parallel_queries: usize, pub fast_max_sources: usize, pub standard_max_sources: usize, pub research_max_sources: usize, pub fast_max_pages_to_fetch: usize, pub standard_max_pages_to_fetch: usize, pub research_max_pages_to_fetch: usize, pub default_max_evidence_tokens: u32 }`
  - `pub fn validate(&self) -> Result<(), WebError>`
- `#[derive(Debug, Error)] pub enum WebError { InvalidConfig(String), EmptyQuery, PrivacyViolation { reason: String }, SsrfBlocked { url: String, reason: String }, FetchFailed { url: String, reason: String }, BodyTooLarge { url: String, limit_bytes: usize }, UnsupportedContentType { url: String, content_type: String }, ExtractionFailed { url: String, reason: String }, UnknownCitationId(String), Cancelled, HttpClientBuild(String) }`
- `pub fn compute_snippet_sha256(snippet: &str) -> String`
- `pub fn compute_content_sha256(bytes: &[u8]) -> String`
- `pub(crate) fn split_http_url(raw: &str) -> Option<(&str, &str, &str)>`

## src/web/ssrf.rs — SSRF-политика, классификация IPv4/IPv6/IPv4-mapped адресов и DNS-резолвер, статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum SsrfBlockReason { UnsupportedScheme, CredentialsInUrl, MissingHost, ForbiddenPort(u16), ForbiddenHostname, LoopbackAddress, PrivateNetworkAddress, LinkLocalAddress, UnspecifiedAddress, MulticastOrBroadcastAddress, DocumentationOrReservedAddress, Ipv6UniqueLocalAddress, Ipv4MappedDisallowedAddress, DnsResolutionEmpty, DnsResolutionFailed }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct SsrfPolicy { pub allow_http: bool, pub allowed_ports: Vec<u16>, pub allow_loopback_for_tests: bool }`
  - `pub fn strict_public(allow_http: bool, allowed_ports: Vec<u16>) -> Self`
  - `pub fn validate_url_syntax(&self, raw_url: &str) -> Result<Url, (SsrfBlockReason, String)>`
  - `pub fn validate_parsed_url(&self, url: &Url) -> Result<u16, (SsrfBlockReason, String)>`
  - `pub fn validate_ip(&self, ip: IpAddr) -> Result<(), SsrfBlockReason>`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct VerifiedUrlTarget { pub canonical_url: Url, pub host: String, pub port: u16, pub verified_addrs: Vec<SocketAddr> }`
- `pub trait HostDnsResolver: Send + Sync` (`fn resolve_host`)
- `pub struct HickoryDnsResolver` (`pub fn new_system() -> Result<Self, WebError>`)
- `pub struct SsrfGuard` (`pub fn new`, `pub fn new_system`, `pub fn policy`, `pub async fn verify_url(&self, raw_url: &str) -> Result<VerifiedUrlTarget, WebError>`)
- `pub struct SsrfSafeReqwestResolver` (`pub fn new(guard: Arc<SsrfGuard>) -> Self`, `pub fn register_verified_target(&self, target: &VerifiedUrlTarget)`, implements `reqwest::dns::Resolve`)

## src/web/fetcher.rs — публичный HTTP-загрузчик страниц с семафорами, редиректами и лимитами, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Default)] pub struct ConditionalValidators { pub etag: Option<String>, pub last_modified: Option<String> }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct FetchedWebDocument { pub requested_url: String, pub final_url: String, pub status_code: u16, pub content_type: String, pub body_text: String, pub raw_byte_len: usize, pub content_hash: String, pub fetched_at: Timestamp, pub etag: Option<String>, pub last_modified: Option<String>, pub cache_control_max_age_secs: Option<u64>, pub redirect_count: usize }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub enum FetchPageOutcome { Fetched(FetchedWebDocument), NotModified { final_url: String, fetched_at: Timestamp, etag: Option<String>, last_modified: Option<String>, cache_control_max_age_secs: Option<u64> }, BlockedByPolicy { url: String, reason: String }, RateLimited { url: String, retry_after_ms: Option<u64> }, Failed { url: String, status: SourceFetchStatus, reason: String } }`
- `pub struct PublicWebFetcher`
  - `pub fn new(config: FetcherConfig, ssrf_guard: Arc<SsrfGuard>) -> Result<Self, WebError>`
  - `pub fn config(&self) -> &FetcherConfig`
  - `pub fn ssrf_guard(&self) -> &Arc<SsrfGuard>`
  - `pub async fn fetch_page(&self, raw_url: &str, validators: Option<&ConditionalValidators>, deadline: Instant, cancel: CancellationToken) -> Result<FetchPageOutcome, WebError>`

## src/web/cache.rs — 4-уровневый кэш поиска, HTTP-документов, текста и доказательств, статус: done
- `pub const SEARCH_CACHE_PARSER_VERSION: u32 = 1; pub const HTTP_DOC_CACHE_VERSION: u32 = 1; pub const EXTRACTOR_PARSER_VERSION: u32 = 1; pub const EVIDENCE_SELECTOR_VERSION: u32 = 1;`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum CacheFreshnessClass { Volatile, Standard, ImmutableOrReference }`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub enum CacheLookupState<T> { Fresh(T), Stale { value: T, validators: ConditionalValidators, fetched_at: Timestamp }, Miss }`
- `pub struct WebCacheStore`
  - `pub fn new(config: WebCacheConfig) -> Self`
  - `pub fn config(&self) -> &WebCacheConfig`
  - `pub fn get_search_hits(&self, query: &str, language: &str, freshness: FreshnessRequirement, now: Timestamp) -> Option<Vec<RawSearchHit>>`
  - `pub fn put_search_hits(&self, query: &str, language: &str, freshness: FreshnessRequirement, hits: Vec<RawSearchHit>, now: Timestamp)`
  - `pub fn get_http_document(&self, raw_url: &str, freshness_req: FreshnessRequirement, now: Timestamp) -> CacheLookupState<FetchedWebDocument>`
  - `pub fn put_http_document(&self, doc: FetchedWebDocument, freshness_class: CacheFreshnessClass, now: Timestamp)`
  - `pub fn refresh_http_document_timestamp(&self, raw_url: &str, refreshed_at: Timestamp, new_max_age_secs: Option<u64>) -> Option<FetchedWebDocument>`
  - `pub fn get_extracted_page(&self, content_hash: &str) -> Option<ExtractedWebPage>`
  - `pub fn put_extracted_page(&self, page: ExtractedWebPage)`
  - `pub fn get_selected_evidence(&self, content_hash: &str, aspect: &str) -> Option<Vec<EvidenceItem>>`
  - `pub fn put_selected_evidence(&self, content_hash: &str, aspect: &str, items: Vec<EvidenceItem>)`
- `pub fn canonicalize_cache_url(raw_url: &str) -> String`

## src/web/extractor.rs — детерминированный HTML-экстрактор и отбор пассажей, статус: done
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ExtractedPassage { pub heading_path: Vec<String>, pub paragraph_index: usize, pub char_range: (usize, usize), pub text: String, pub normalized_hash: String, pub contains_suspicious_injection: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct ExtractedWebPage { pub final_url: String, pub content_hash: String, pub parser_version: u32, pub title: Option<String>, pub headings: Vec<String>, pub passages: Vec<ExtractedPassage>, pub clean_full_text: String, pub suspicious_injection_detected: bool }`
- `#[derive(Clone)] pub struct HtmlExtractor`
  - `pub fn new(max_html_bytes: usize, max_passages_per_page: usize) -> Self`
  - `pub fn extract_deterministic(&self, final_url: &str, content_hash: &str, raw_html_or_text: &str, content_type: &str) -> Result<ExtractedWebPage, WebError>`
  - `pub async fn extract_on_cpu_pool(&self, cpu_pool: &CpuPool, final_url: String, content_hash: String, raw_html_or_text: String, content_type: String) -> Result<ExtractedWebPage, WebError>`
  - `pub fn select_relevant_evidence(&self, source_id: &WebSourceId, page: &ExtractedWebPage, aspects: &[String], max_excerpts_per_source: usize) -> Vec<EvidenceItem>`
- `pub fn detect_prompt_injection_pattern(text: &str) -> bool`

## src/web/privacy.rs, src/web/profiles.rs, src/web/provider.rs — статус: done (BraveProvider — planned)

## Тесты и бенчмарки
- `tests/llm_stream_tests.rs`, `tests/stage1a_core_and_storage_tests.rs`, `tests/stage1b_control_loop_tests.rs`, `tests/stage2a_wiki_core_tests.rs`, `tests/stage2b_wiki_llm_sync_tests.rs`, `tests/stage3_retrieval_and_budget_tests.rs`, `tests/stage4a_web_lookup_snippet_tests.rs`, `tests/stage4b_web_fetcher_ssrf_cache_extractor_tests.rs` — done.
- `benches/wiki_retrieval_bench.rs` — done.

## Планируемые файлы
- Этап 5A / 5B: `src/skills/*` (реестр навыков, JSON Schema валидация, `web.lookup` как навык, полный gate/verifier и подтверждения).
- Далее: `src/voice/*`, `src/adapters/telegram.rs`, `src/adapters/web_ui.rs`, `src/jobs/*`, `src/storage/backup.rs`.
- Вне v1: почта, соцсети, другие мессенджеры.