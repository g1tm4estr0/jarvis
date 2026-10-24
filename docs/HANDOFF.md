<!-- docs/HANDOFF.md -->
# HANDOFF после части 1B (Этап 1 завершён)
Сделано:
- `src/core/entity_lock.rs`: `EntityKey`, `EntityLockManager` (стабильный порядок мульти-блокировки, сверка ревизии с SQLite, освобождение до подтверждения).
- `src/security/*`: `IdentityContext`, `TrustSource`, `Capability`, `PolicyDecision`, `SecurityPolicy` (deny-by-default, запрет эскалации из недоверенного текста, блокировка мутаций до 5B) и `ApprovalDecision`.
- `src/skills/types.rs` и `src/skills/gate.rs`: `VerificationState`, `SpeechPolicy`, `ResponseSegment`, трейт `Skill`, `EchoReadOnlyTestSkill` и демо-профиль `PassThroughGate`.
- `src/core/orchestrator.rs`: явный цикл `Preparing -> WaitingForLlm -> Generating -> WaitingForTool/AwaitingApproval -> Verifying -> Responding -> Completed` с лимитами шагов, повторов ошибочных аргументов и размера результата.
- `src/core/shutdown.rs` и `CoreHandle` в `src/core/mod.rs`: bounded `submit`, неблокирующий `cancel` через control-путь, `decide_approval` (`ApprovalsUnavailable`), `subscribe` (`broadcast::Receiver<UiEvent>`), `shutdown`.
- `src/adapters/cli.rs` (`ask` переведён на `CoreHandle`) и `tests/stage1b_control_loop_tests.rs`.
Не сделано (предмет этапа 2A):
- Каноническая схема Wiki в SQLite (`0002_wiki_core.sql`), `ingest` снимков сырья с хешем, `provenance`, русская нормализация/Snowball (`stemmer`) и поиск (`retriever`: точные ID/алиасы -> FTS5 -> граф).
Ветка/тег: `stage-1b` → `main` / `done-1b`.
Принятые ADR:
- `ADR-0001` (`docs/adr/0001-sqlite-migrations.md`): собственный runner миграций SQLite с таблицей `schema_metadata` и проверкой SHA-256.
Ловушки:
- Не держать `EntityLockGuard` и LLM permit во время ожидания инструмента или подтверждения (инварианты N8, N9).
- `jiff::Timestamp` сериализуется через `crate::core::request::jiff_timestamp_serde`.
Первый шаг следующей части (2A):
- Прочитать `docs/FILE_MAP.md` и спецификацию этапа 2 (`2.md`), спроектировать миграцию `0002_wiki_core.sql` и каркас `src/wiki/*`.
Файлы, которые нужно прислать целиком в следующей части (2A):
- `2.md`, `src/storage/migrations.rs`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`.