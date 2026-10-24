<!-- docs/HANDOFF.md -->
# HANDOFF после части 2A (Следующий этап по §11 — Этап 3)
Сделано:
- `migrations/0002_wiki_core.sql` и `src/wiki/models.rs`: 13 канонических сущностей Wiki, оси `VerificationState` / `FreshnessStatus`, закрытый `RelationType`, `PipelineStage`.
- `src/wiki/provenance.rs`: SHA-256 (`content_hash`/`fragment_hash`), точные байтовые координаты `SourceFragment`, проверка основания для `Supported` (инвариант N12) и нормализация симметричных связей.
- `src/wiki/privacy.rs`: отклонение секретов/токенов/паролей и сырых случайных ответов, контроль согласия `PersonalExplicitConsent`, маркировка сигналов prompt injection (инвариант N2), каскадное удаление страницы и редактирование снимков.
- `src/wiki/repository.rs` и `src/wiki/pipeline.rs`: детерминированный возобновляемый конвейер (стадии 1–3 с упрощённым поиском и 7–9 с `CompilationCheckpoint`), проверка `base_revision` под `EntityLockManager`, транзакционная инвалидация зависимых сводок (`SummaryDependency -> stale`) и постановка `outbox` в стадии 8.
- `src/wiki/markdown_export.rs`: YAML-frontmatter (ADR-0002), санитизация имён Windows (`CON`/`NUL`), атомарный экспорт через temp-файл с защитой от затирания ручных правок на диске (`SyncConflict`).
- `tests/stage2a_wiki_core_tests.rs`: интеграционные тесты всех сценариев части 2A.
Не сделано (предмет этапа 3 и части 2B):
- Этап 3: русская нормализация + Snowball (`src/wiki/stemmer.rs`), индекс FTS5 + графовый ретривер (`src/wiki/retriever.rs`), `llm::token_budget` (`/tokenize`) и `llm::prompt_builder`.
- Часть 2B (после 6.5A по §11): стадии 4–7 с LLM (9B JSON-схемы), импорт ручных правок Markdown и пересборка сводок.
Ветка/тег: `stage-2a` → `main` / `done-2a`.
Принятые ADR:
- `ADR-0001` (`docs/adr/0001-sqlite-migrations.md`): собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002` (`docs/adr/0002-wiki-frontmatter.md`): плоский YAML-frontmatter для совместимости с Obsidian без внешних YAML-крейтов.
Ловушки:
- Не менять `last_exported_hash` вне успешного экспорта `outbox`, чтобы не потерять обнаружение конкурентных ручных правок на диске.
- Пометка зависимых сводок `is_stale = 1` выполняется строго в той же транзакции SQLite, где принимается новая `PageRevision` (стадия 8).
Первый шаг следующей части (Этап 3):
- Прочитать `Ядро.md`, `3.md` (спецификацию этапа 3), `docs/FILE_MAP.md` и `docs/HANDOFF.md`, составить план.
Файлы, которые нужно прислать целиком в начале Этапа 3:
- Спецификацию этапа 3 (`3.md`), `docs/FILE_MAP.md`, `docs/HANDOFF.md`, `docs/IMPLEMENTATION_STATUS.md`.