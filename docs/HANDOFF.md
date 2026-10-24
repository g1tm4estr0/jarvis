<!-- docs/HANDOFF.md -->
# HANDOFF после части 1A
Сделано:
- `src/core/request.rs` и `src/core/events.rs`: Uuid v7 IDs, `Channel`, `Priority`, `InboundMessage`, `CancelTarget`, `RequestState` (проверка переходов + идемпотентный терминал), `RequestContext`, `UiEvent`, `VoiceState`.
- `src/core/priority_queue.rs`: 5 классов приоритетов, bounded capacity, coalescing (`Speculative`), `DeferredRetry` (`Background`), отмена по `CancelTarget`, aging/fairness без ущерба для `ActiveInteractive`.
- `src/core/cpu_pool.rs` и `src/core/resources.rs`: раздельные пулы `Short`/`Heavy`, кооперативная и непрерываемая отмена (подавление запоздалого результата с сохранением занятости worker), `ResourceGovernor`.
- `src/llm/scheduler.rs`: `LlmScheduler` поверх `Semaphore(1)`, вытеснение короткого фонового шага при приходе пользовательского запроса, `SlotProfile` (A/B), лимит рестартов без прогресса.
- `migrations/0001_initial.sql` и `src/storage/*`: выделенный поток writer (`StorageDb`), ответ после `COMMIT`, пул readers, проверка `ENABLE_FTS5`, репозитории и `outbox`.
- Тесты `tests/stage1a_core_and_storage_tests.rs`.
Не сделано (предмет части 1B):
- Пункты 8, 9, 9a, 10, 11 этапа 1: внутрипроцессная сериализация сущностей по ключу и версии, `security::identity` / `policy` / минимальный `ApprovalDecision`, `CoreHandle` + broadcast `UiEvent`, минимальные `skills/types.rs` и временный pass-through `skills/gate.rs`, `orchestrator` tool loop, `shutdown` и перевод CLI `ask` на `CoreHandle`.
Ветка/тег: `stage-1a` → `main` / `done-1a`.
Принятые ADR:
- `ADR-0001` (`docs/adr/0001-sqlite-migrations.md`): собственный runner миграций SQLite с таблицей `schema_metadata` и проверкой SHA-256.
Ловушки:
- `jiff::Timestamp` сериализуется через `crate::core::request::jiff_timestamp_serde` (RFC 3339).
- В `rusqlite` для включения WAL используй `conn.pragma_update(None, "journal_mode", "WAL")?;`.
Первый шаг следующей части (1B):
- Прочитать `docs/FILE_MAP.md`, сверить pub-интерфейсы 1A с Ядром §6 и создать `src/security/*`, `src/skills/types.rs`, `src/skills/gate.rs`, `src/core/orchestrator.rs`, `src/core/shutdown.rs` и `CoreHandle` в `src/core/mod.rs`.
Файлы, которые нужно прислать целиком в следующей части (1B):
- `src/core/mod.rs`, `src/adapters/cli.rs`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`.