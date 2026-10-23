<!-- docs/HANDOFF.md -->
# HANDOFF после части 0
Сделано:
- Каркас Cargo workspace (`jarvis`), `.gitignore`, `rust-toolchain.toml`, `config/default.toml`.
- Валидация конфигурации (`src/config.rs`), разделение и маскирование `SecretsConfig`.
- Логирование `tracing` + `tracing-appender` и метрики `LlmCallMetrics` / `CancelTracker` (`src/telemetry/*`).
- Протокол `LlmRequest` / `LlmEvent` / `ToolCallAccumulator` (`src/llm/protocol.rs`) и `LlmCapabilities` (`src/llm/capabilities.rs`).
- Stateful-разбор `reasoning_content` и тегов `<think>...</think>` без утечки незакрытого блока в `ContentDelta` (`src/llm/output_parser.rs`).
- HTTP/SSE-клиент `LlamaHttpClient` + побайтовый `SseByteStreamDecoder` с удержанием разорванного UTF-8, лимитами, дедлайнами и проверкой `/slots` (`src/llm/client.rs`).
- Эксклюзивный permit `LlmPermitGate` (`src/llm/scheduler.rs`) и CLI (`jarvis config`, `jarvis doctor`, `jarvis ask`).
- Тесты потока (`tests/llm_stream_tests.rs`) и проверка совместной сборки тяжёлых крейтов (`tools/dep_probe`).
Не сделано:
- Модуль `core` (`RequestContext`, `Priority`, `CoreHandle`, `UiEvent`), полноценный приоритетный `LlmScheduler` (admission mpsc(64), control mpsc(16)) и `prompt_builder` — это предмет части 1A.
Ветка/тег: `main` / `done-0`.
Принятые ADR: нет (все решения в рамках Ядра).
Ловушки:
- `tools/dep_probe/Cargo.toml` на Windows требует пустой секции `[workspace]`, чтобы не конфликтовать с корневым `Cargo.toml`.
- В `tracing-subscriber 0.3.19` метод называется `.with_ansi(true)` (нижний регистр).
- При отмене SSE-потока нельзя мгновенно освобождать permit без проверки `/slots` (или ожидания `cancel_grace_timeout_ms`).
Первый шаг следующей части (1A):
- Создание `src/core/request.rs`, `src/core/events.rs`, `src/core/priority_queue.rs` и расширение `src/llm/scheduler.rs` (`LlmPermitGate` → `LlmScheduler` с каналами `admission mpsc(64)` и `control mpsc(16)`).
Файлы, которые нужно прислать целиком в следующей части:
- `src/llm/scheduler.rs`, `src/lib.rs`, `docs/COMPATIBILITY.md` (с фактическим выводом `jarvis doctor`).