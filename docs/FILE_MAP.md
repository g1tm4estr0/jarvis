<!-- docs/FILE_MAP.md -->
# FILE_MAP (обновлено: этап 0 / done-0)

## Cargo.toml — workspace с основным пакетом `jarvis` в корне. Статус: done
- Features: `telegram`, `web-ui`, `voice`, `oww`, `semantic`, `tts-sidecar`
- Workspace exclude: `tools/dep_probe`, `overlay/src-tauri`

## rust-toolchain.toml — проверенная версия Rust (`stable`, `x86_64-pc-windows-msvc`). Статус: done
## .gitignore — исключает секреты, данные, модели, записи, кэши. Статус: done
## README.md — запуск и границы возможностей этапа 0. Статус: done
## config/default.toml — несекретные настройки и лимиты по умолчанию. Статус: done

## src/lib.rs — экспорт модулей библиотеки `jarvis`. Статус: done
- `pub mod adapters;`
- `pub mod config;`
- `pub mod error;`
- `pub mod llm;`
- `pub mod telemetry;`

## src/main.rs — точка входа бинарника `jarvis` и инициализация Tokio runtime. Статус: done
- `fn main() -> anyhow::Result<()>`

## src/error.rs — общие категории ошибок конфигурации, LLM и приложения. Статус: done
- `#[derive(Debug, Error)] pub enum ConfigError { Io { path: String, source: std::io::Error }, Parse { path: String, source: toml::de::Error }, Validation { field: &'static str, reason: String }, Contradiction(String) }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)] pub enum LlmError { Transport(String), Protocol(String), Timeout { phase: String, elapsed_ms: u64 }, Cancelled, BackendUnavailable(String), ContextOverflow { requested_tokens: Option<u32>, limit_tokens: Option<u32>, details: String }, UnsupportedCapability(String) }`
- `#[derive(Debug, Error)] pub enum AppError { Config(ConfigError), Llm(LlmError), Io(std::io::Error) }`

## src/config.rs — чтение и валидация конфигурации, разделение секретов. Статус: done
- `pub const DEFAULT_CONFIG_PATH: &str`
- `pub const DEFAULT_SECRETS_PATH: &str`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct AppConfig { pub llm: LlmConfig, pub limits: LimitsConfig, pub telemetry: TelemetryConfig, pub paths: PathsConfig }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct LlmConfig { pub base_url: String, pub declared_ctx: u32, pub profile: String, pub model_gguf_path: Option<PathBuf>, pub llama_server_exe: Option<PathBuf>, pub connect_timeout_ms: u64, pub read_timeout_ms: u64, pub overall_timeout_ms: u64, pub cancel_grace_timeout_ms: u64, pub max_sse_event_bytes: usize, pub max_response_bytes: usize }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct LimitsConfig { pub admission_queue_capacity: usize, pub control_queue_capacity: usize, pub max_input_tokens: u32, pub max_output_tokens: u32, pub max_reasoning_tokens: u32, pub max_tool_result_tokens: u32, pub total_budget_tokens: u32, pub tokio_worker_threads: usize }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct TelemetryConfig { pub log_level: String, pub log_dir: PathBuf, pub log_prompts: bool }`
- `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] pub struct PathsConfig { pub cache_dir: PathBuf, pub compatibility_doc_path: PathBuf }`
- `#[derive(Clone, Default, Deserialize, PartialEq, Eq)] pub struct SecretsConfig { pub llm_api_key: Option<String>, pub telegram_bot_token: Option<String> }` (custom `fmt::Debug` с маскированием)
- `#[derive(Debug, Clone)] pub struct LoadedConfig { pub config_path: PathBuf, pub app: AppConfig, pub secrets: SecretsConfig }`
- `impl AppConfig { pub fn load(explicit_path: Option<&Path>, secrets_path: Option<&Path>) -> Result<LoadedConfig, ConfigError>; pub fn validate(&self) -> Result<(), ConfigError>; pub fn to_effective_non_secret_toml(&self) -> Result<String, toml::ser::Error>; }`
- `impl SecretsConfig { pub fn validate(&self) -> Result<(), ConfigError>; }`

## src/telemetry/mod.rs — инициализация `tracing` и ротации логов. Статус: done
- `pub struct TelemetryGuard { pub _file_guard: Option<WorkerGuard> }`
- `pub fn init_telemetry(cfg: &TelemetryConfig) -> Result<TelemetryGuard, AppError>`

## src/telemetry/metrics.rs — задержки, токены и ресурсные метрики LLM-вызова. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum WarmupState { ColdFirstRequest, Warm }`
- `impl WarmupState { pub fn next_for_process() -> Self; }`
- `#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] pub struct CancellationTimings { pub cancel_to_stream_closed_ms: Option<u64>, pub stream_closed_to_backend_stopped_ms: Option<u64>, pub backend_stopped_to_resource_available_ms: Option<u64>, pub total_cancel_duration_ms: Option<u64>, pub backend_stop_verified: bool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct LlmCallMetrics { pub warmup_state: WarmupState, pub admission_wait_ms: u64, pub backend_wait_ms: Option<u64>, pub ttft_ms: Option<u64>, pub time_to_first_final_text_ms: Option<u64>, pub time_to_first_sentence_ms: Option<u64>, pub total_duration_ms: u64, pub cancellation: Option<CancellationTimings>, pub prompt_tokens: Option<u32>, pub completion_tokens: Option<u32>, pub reasoning_tokens: Option<u32>, pub process_rss_bytes: Option<u64>, pub backend_vram_used_bytes: Option<u64> }`
- `pub struct CallMetricsCollector { /* private */ }`
- `impl CallMetricsCollector { pub fn start_admission() -> Self; pub fn mark_permit_acquired(&mut self); pub fn mark_request_sent(&mut self); pub fn mark_response_headers(&mut self); pub fn observe_reasoning_delta(&mut self, delta: &str); pub fn observe_tool_delta(&mut self); pub fn observe_content_delta(&mut self, delta: &str); pub fn observe_usage(&mut self, prompt_tokens: u32, completion_tokens: u32, reasoning_tokens: Option<u32>); pub fn finalize(self, cancellation: Option<CancellationTimings>) -> LlmCallMetrics; }`
- `pub fn has_completed_utterance(text: &str) -> bool`
- `pub fn sample_current_process_rss_bytes() -> Option<u64>`
- `pub fn sample_gpu_vram_used_bytes() -> Option<(u64, u64)>`

## src/telemetry/trace.rs — корреляция событий и отслеживание 4 фаз отмены. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum CancelPhase { CancellationRequested, ClientStreamClosed, BackendStoppedObserved, ResourceAvailable }`
- `#[derive(Debug, Clone)] pub struct CancelTracker { pub generation_id: Uuid, pub requested_at: Option<Instant>, pub stream_closed_at: Option<Instant>, pub backend_stopped_at: Option<Instant>, pub resource_available_at: Option<Instant>, pub backend_stop_verified: bool }`
- `impl CancelTracker { pub fn new(generation_id: Uuid) -> Self; pub fn mark(&mut self, phase: CancelPhase, verified: bool); pub fn into_timings(self) -> Option<CancellationTimings>; }`
- `pub fn log_call_metrics(generation_id: Uuid, metrics: &LlmCallMetrics)`

## src/llm/mod.rs — точка входа модуля `llm` и трейт `LlmBackend`. Статус: done
- `pub type LlmEventStream = Pin<Box<dyn Stream<Item = Result<LlmEvent, LlmError>> + Send>>;`
- `pub trait LlmBackend: Send + Sync { fn stream(&self, req: LlmRequest, cancel: CancellationToken) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>; }`

## src/llm/capabilities.rs — проверенные возможности backend. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum CapabilityState { Supported, Unsupported, Unknown }`
- `impl CapabilityState { pub fn as_str(self) -> &'static str; }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct LlmCapabilities { pub server_version: Option<String>, pub model_id: Option<String>, pub n_parallel: Option<u32>, pub n_ctx_total: Option<u32>, pub n_ctx_per_slot: Option<u32>, pub kv_unified: Option<bool>, pub tokenize: CapabilityState, pub tool_calls: CapabilityState, pub reasoning_content: CapabilityState, pub chat_json_schema: CapabilityState, pub completion_json_schema: CapabilityState, pub enable_thinking_param: CapabilityState, pub slots_endpoint: CapabilityState, pub metrics_endpoint: CapabilityState }`
- `impl LlmCapabilities { pub fn ensure_request_supported(&self, req: &LlmRequest) -> Result<(), LlmError>; }`

## src/llm/protocol.rs — `LlmRequest`, `LlmEvent` и сборка фрагментированных `ToolCallDelta`. Статус: done
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum MessageRole { System, User, Assistant, Tool }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct LlmMessage { pub role: MessageRole, pub content: String, pub name: Option<String>, pub tool_call_id: Option<String> }`
- `impl LlmMessage { pub fn system(content: impl Into<String>) -> Self; pub fn user(content: impl Into<String>) -> Self; pub fn assistant(content: impl Into<String>) -> Self; }`
- `#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)] pub struct GenerationOptions { pub max_tokens: Option<u32>, pub temperature: Option<f32>, pub top_p: Option<f32>, pub enable_thinking: Option<bool>, pub json_schema: Option<Value>, pub tools: Option<Vec<Value>> }`
- `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct LlmRequest { pub generation_id: Uuid, pub messages: Vec<LlmMessage>, pub options: GenerationOptions }`
- `impl LlmRequest { pub fn new_simple_user(prompt: impl Into<String>, enable_thinking: Option<bool>) -> Self; }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TokenUsage { pub prompt_tokens: u32, pub completion_tokens: u32, pub reasoning_tokens: Option<u32>, pub total_tokens: u32 }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum FinishReason { Stop, Length, ToolCalls, Unknown(String) }`
- `impl FinishReason { pub fn from_wire(raw: &str) -> Self; }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct AssembledToolCall { pub index: usize, pub id: String, pub name: String, pub arguments_json: Value }`
- `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub enum LlmEvent { ContentDelta(String), ReasoningDelta(String), ToolCallDelta { index: usize, id: Option<String>, name: Option<String>, arguments_fragment: String }, Usage(TokenUsage), Finished { reason: FinishReason, tool_calls: Vec<AssembledToolCall> }, Failed(LlmError) }`
- `#[derive(Debug, Default, Clone)] pub struct ToolCallAccumulator { /* private */ }`
- `impl ToolCallAccumulator { pub fn new() -> Self; pub fn push_delta(&mut self, index: Option<usize>, id: Option<&str>, name: Option<&str>, arguments_fragment: &str) -> LlmEvent; pub fn is_empty(&self) -> bool; pub fn finalize(self) -> Result<Vec<AssembledToolCall>, LlmError>; }`

## src/llm/output_parser.rs — разделение `content`/`reasoning_content` и удержание тегов `<think>`. Статус: done
- `#[derive(Debug, Default, Clone)] pub struct StatefulOutputParser { /* private */ }`
- `impl StatefulOutputParser { pub fn new() -> Self; pub fn with_open_think_block(open: bool) -> Self; pub fn is_in_think_block(&self) -> bool; pub fn push_structured(&mut self, content: Option<&str>, reasoning_content: Option<&str>) -> Vec<LlmEvent>; pub fn finish(&mut self) -> Result<Vec<LlmEvent>, LlmError>; }`

## src/llm/client.rs — долгоживущий HTTP/SSE-клиент, дедлайны, отмена, проверка `/slots`. Статус: done
- `#[derive(Clone)] pub struct LlamaHttpClient { /* private */ }`
- `impl LlamaHttpClient { pub fn new(cfg: LlmConfig) -> Result<Self, LlmError>; pub fn with_api_key(cfg: LlmConfig, api_key: Option<String>) -> Result<Self, LlmError>; pub fn config(&self) -> &LlmConfig; pub fn http(&self) -> &Client; pub fn endpoint_url(&self, path: &str) -> String; pub async fn check_slots_idle(&self) -> Result<Option<bool>, LlmError>; pub async fn wait_until_backend_stopped(&self) -> bool; pub fn build_chat_completions_body(req: &LlmRequest) -> Value; }`
- `impl LlmBackend for LlamaHttpClient`
- `pub struct SseByteStreamDecoder { /* private */ }`
- `impl SseByteStreamDecoder { pub fn new(max_sse_event_bytes: usize, max_response_bytes: usize) -> Self; pub fn is_finished(&self) -> bool; pub fn push_bytes(&mut self, chunk: &[u8]) -> Result<Vec<LlmEvent>, LlmError>; pub fn finish_eof(&mut self) -> Result<Vec<LlmEvent>, LlmError>; }`

## src/llm/scheduler.rs — единственный владелец LLM permit (на этапе 0 — `LlmPermitGate`, на этапе 1A расширяется до `LlmScheduler`). Статус: partial
- `pub struct LlmPermitGate { /* private: Semaphore(1) */ }`
- `impl LlmPermitGate { pub fn new(backend: Arc<dyn LlmBackend>) -> Self; pub fn with_llama_client(client: LlamaHttpClient) -> Self; pub fn available_permits(&self) -> usize; pub async fn execute_exclusive<F>(&self, req: LlmRequest, cancel: CancellationToken, on_event: F) -> Result<LlmCallMetrics, LlmError> where F: FnMut(&LlmEvent); }`
- Ресурсы: `tokio::sync::Semaphore(1)`

## src/adapters/mod.rs — точка входа модуля `adapters`. Статус: done
- `pub mod cli;`

## src/adapters/cli.rs — CLI (`config`, `doctor`, `ask`). Статус: done
- `#[derive(Debug, Parser)] pub struct CliArgs { pub config: Option<PathBuf>, pub secrets: Option<PathBuf>, pub command: CliCommand }`
- `#[derive(Debug, Subcommand)] pub enum CliCommand { Config, Doctor, Ask { prompt: String, no_think: bool, cancel_after_ms: Option<u64> } }`
- `pub async fn run_cli(args: CliArgs) -> Result<(), AppError>`

## tests/llm_stream_tests.rs — интеграционные и proptest-тесты SSE-потока, UTF-8, tool args, ошибок и отмены. Статус: done
## tools/dep_probe/Cargo.toml и tools/dep_probe/src/main.rs — проверка совместной сборки тяжёлых зависимостей. Статус: done

---

## Планируемые файлы следующих этапов (статус: `planned` / `runtime`)

## config/permissions.toml — capabilities и разрешённые области. Статус: planned
## config/phonetics_ru.toml — словарь произношения/ударений TTS. Статус: planned
## config/wake_ru.toml — варианты «Джарвис», пороги, окна. Статус: planned

## docs/MASTER_SPEC.md — принятая спецификация. Статус: planned
## docs/IMPLEMENTATION_STATUS.md — реальная готовность этапов. Статус: done
## docs/FILE_MAP.md — карта существующих файлов. Статус: done
## docs/COMPATIBILITY.md — проверенные серверы, модели, API. Статус: done
## docs/SECURITY.md — угрозы, границы доверия, ограничения. Статус: planned
## docs/RUNBOOK.md — запуск, сбои, backup/restore. Статус: planned
## docs/HANDOFF.md — передача контекста между чатами. Статус: done
## docs/api_notes/ — выписки реальных API crates (`reqwest.md`, `tokio-util.md`, `sysinfo.md`, `nvml-wrapper.md`, `wiremock.md` — done; `sherpa-onnx.md`, `tract-onnx.md`, `windows-job-objects.md` — planned). Статус: partial
## docs/adr/ — решения и причины их принятия. Статус: planned

## migrations/0001_initial.sql — версионируемые миграции SQLite. Статус: planned
## models/manifest.example.toml — пути и SHA-256 моделей (ASR/VAD/TTS/OWW), без весов в Git. Статус: planned
## ui/ — прототипы сайта владельца (статика или dist). Статус: planned
## overlay/src-tauri/ — jarvis-overlay.exe, Tauri v2 (этап 6.5B). Статус: planned

## data/sqlite/ — БД и служебные файлы SQLite (вне Git). Статус: runtime
## data/sources/ — snapshot исходников (вне Git). Статус: runtime
## data/wiki/ — Markdown-проекция (вне Git). Статус: runtime
## data/conflicts/ — конфликты ручных правок (вне Git). Статус: runtime
## data/kws_samples/ — записи режима Training + манифест (вне Git). Статус: runtime
## data/ui_token — локальный токен сайта/оверлея (вне Git). Статус: runtime
## data/cache/ — раздельные сетевые/вычислительные кэши (вне Git). Статус: runtime
## data/audio_cache/ — реплики с манифестом формата (вне Git). Статус: runtime

## tests/fixtures/ — искусственные данные без секретов. Статус: planned
## tests/integration/ — межмодульные сценарии. Статус: planned
## tests/acceptance/ — сквозные критерии готовности. Статус: planned

## tools/kws/ — обучение/экспорт openWakeWord, отдельное Python-окружение. Статус: planned
## tools/tts_sidecar/ — planned: Python-TTS, если выбран на этапе 9. Статус: planned

## src/core/mod.rs — точка входа модуля core (`CoreHandle`). Статус: planned
## src/core/request.rs — `RequestContext`, IDs, `Priority`, бюджеты. Статус: planned
## src/core/events.rs — типизированные события конвейера (`UiEvent`, `VoiceState`). Статус: planned
## src/core/orchestrator.rs — состояния запроса и tool loop. Статус: planned
## src/core/priority_queue.rs — admission, fairness, bounded queues. Статус: planned
## src/core/cpu_pool.rs — ограниченная CPU-работа. Статус: planned
## src/core/resources.rs — admission по RAM/CPU и общей нагрузке. Статус: planned
## src/core/shutdown.rs — упорядоченная остановка. Статус: planned

## src/llm/prompt_builder.rs — сообщения, инструменты, контекст. Статус: planned
## src/llm/token_budget.rs — подсчёт и распределение токенов. Статус: planned

## src/storage/mod.rs — точка входа модуля storage. Статус: planned
## src/storage/db.rs — writer, readers, настройки SQLite. Статус: planned
## src/storage/migrations.rs — применение и проверка схемы. Статус: planned
## src/storage/repositories.rs — типизированные операции хранения. Статус: planned
## src/storage/outbox.rs — надёжная отложенная публикация. Статус: planned
## src/storage/backup.rs — согласованные backup/restore. Статус: planned

## src/wiki/mod.rs — точка входа модуля wiki. Статус: planned
## src/wiki/models.rs — страницы, утверждения, источники. Статус: planned
## src/wiki/ingest.rs — приём snapshot и дедупликация. Статус: planned
## src/wiki/compiler.rs — возобновляемая компиляция. Статус: planned
## src/wiki/provenance.rs — привязка утверждений к фрагментам. Статус: planned
## src/wiki/markdown_sync.rs — импорт, экспорт, конфликты. Статус: planned
## src/wiki/stemmer.rs — нормализованные поля. Статус: planned
## src/wiki/retriever.rs — FTS5, алиасы, граф. Статус: planned
## src/wiki/semantic.rs — опциональный embedding-адаптер. Статус: planned
## src/wiki/summaries.rs — зависимости и stale-сводки. Статус: planned

## src/security/mod.rs — точка входа модуля security. Статус: planned
## src/security/identity.rs — пользователь, канал, сессия. Статус: planned
## src/security/policy.rs — capabilities и приватность. Статус: planned
## src/security/approvals.rs — одноразовые точные подтверждения. Статус: planned
## src/security/paths.rs — безопасные файловые области. Статус: planned
## src/security/network.rs — SSRF и outbound policy. Статус: planned
## src/security/secrets.rs — секреты и маскирование. Статус: planned

## src/web/mod.rs — точка входа модуля web. Статус: planned
## src/web/provider.rs — трейт поискового провайдера. Статус: planned
## src/web/searxng_adapter.rs — локальный SearXNG (основной, без ключа). Статус: planned
## src/web/ddg_html_adapter.rs — experimental, выключен по умолчанию. Статус: planned
## src/web/brave_adapter.rs — planned: только при появлении ключа (кода нет). Статус: planned
## src/web/lookup.rs — общий конвейер поиска. Статус: planned
## src/web/fetcher.rs — загрузка с сетевой политикой. Статус: planned
## src/web/extractor.rs — текст и релевантные фрагменты. Статус: planned
## src/web/evidence.rs — `EvidencePacket` и источник цитаты. Статус: planned
## src/web/cache.rs — freshness, TTL, validators. Статус: planned

## src/skills/mod.rs — точка входа модуля skills. Статус: planned
## src/skills/types.rs — контракты навыков и результатов (`ResponseSegment`, `VerificationState`, `SpeechPolicy`). Статус: planned
## src/skills/registry.rs — каталог и загрузка схем. Статус: planned
## src/skills/executor.rs — валидация, policy, исполнение. Статус: planned
## src/skills/verifier.rs — проверки перед публикацией. Статус: planned
## src/skills/gate.rs — publication gate: допуск к экрану/озвучке (ядро §5, этап 5B). Статус: planned
## src/skills/builtins/mod.rs — точка входа встроенных навыков. Статус: planned
## src/skills/builtins/fs_ops.rs — файлы и точные патчи. Статус: planned
## src/skills/builtins/coding.rs — поиск по коду и тесты. Статус: planned
## src/skills/builtins/telegram_notify.rs — v1: сообщения только владельцу. Статус: planned

## src/jobs/mod.rs — точка входа модуля jobs. Статус: planned
## src/jobs/models.rs — задания и отдельные запуски. Статус: planned
## src/jobs/scheduler.rs — устойчивое расписание. Статус: planned
## src/jobs/recurrence.rs — повторы, timezone, DST. Статус: planned
## src/jobs/recovery.rs — leases, misfires, сверка. Статус: planned

## src/adapters/telegram.rs — авторизация, update dedup, callbacks. Статус: planned
## src/adapters/web_ui.rs — axum: сайт, `/api/*`, WebSocket `UiEvent`. Статус: planned

## src/voice/mod.rs — точка входа модуля voice. Статус: planned
## src/voice/types.rs — форматы, timestamps, audio events. Статус: planned
## src/voice/audio_io.rs — устройства и bounded ring buffers. Статус: planned
## src/voice/resampler.rs — stateful downmix/resample. Статус: planned
## src/voice/pipeline.rs — always-on автомат голосовой сессии. Статус: planned
## src/voice/wake.rs — `WakeDetector`: `OwwWake` (tract), `AsrTextWake`. Статус: planned
## src/voice/wake_text.rs — `WakeMatcher`: нормализация и нечёткое совпадение. Статус: planned
## src/voice/training.rs — режим Training: запись примеров. Статус: planned
## src/voice/vad_session.rs — VAD-события и границы речи (вход для `pipeline.rs`). Статус: planned
## src/voice/stt.rs — streaming/offline контракты. Статус: planned
## src/voice/query_norm.rs — осторожная нормализация транскрипта. Статус: planned
## src/voice/tts_norm.rs — произношение и сегментация. Статус: planned
## src/voice/tts_engine.rs — TTS runtime, очередь, кэш. Статус: planned
## src/voice/acoustics.rs — AEC, barge-in, duplex profiles. Статус: planned

## planned (вне v1, кода нет)
- почта, соцсети, другие мессенджеры — следующая версия, кода нет.