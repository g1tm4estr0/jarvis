<!-- docs/HANDOFF.md -->
# HANDOFF после части 2B (Этап 2 полностью завершён)
Сделано в 2B:
- `src/wiki/llm_extract.rs` и `src/wiki/pipeline.rs`: стадии 4–7 с фоновой LLM через `LlmScheduler` (`Priority::Background`, `enable_thinking = Some(false)`, фиксированный `seed`, плоские JSON-схемы для 9B, `jsonschema` валидация + 1 ремонт, проверка точного подстрочного вхождения `exact_quote`, защита инварианта N12, сбор `LlmStepMetrics`).
- `src/wiki/markdown_import.rs`: сигнальный `MarkdownWatcherHandle` (`notify`) с debounce и учётом `save-through-rename`, периодический сканер `scan_and_import_wiki_dir`, сохранение `page_id` при переименовании `.md`-файла, сохранение знаний в SQLite при удалении проекции, кандидатные ревизии и запись `SyncConflict` с unified diff (`similar`).
- `src/wiki/summaries.rs`: материализованные страницы-сводки проекта (`create_or_update_summary_page`), хранение зависимостей на ревизии (`SummaryDependency`), выдача устаревших сводок с явной маркировкой (`read_summary_page`) и фоновая пересборка (`rebuild_stale_summaries`).
- `tests/stage2b_wiki_llm_sync_tests.rs`: интеграционные тесты ремонта JSON, проверки точных цитат, истории замены противоречащих утверждений (`Supersedes`/`Contradicts`), импорта/переименования/удаления/конфликтов Markdown и пересборки устаревших сводок.
Не сделано (предмет Этапа 3):
- Русская нормализация + Snowball (`src/wiki/stemmer.rs`), индекс FTS5 + графовый ретривер (`src/wiki/retriever.rs`), `llm::token_budget` (`/tokenize`) и `llm::prompt_builder`.
Ветка/тег: `stage-2b` → `main` / `done-2b`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
Ловушки:
- Все фоновые вызовы LLM в Wiki должны идти только через `LlmScheduler` (`Priority::Background`), вне транзакций SQLite (инварианты N7, N8).
- При удалении `.md`-файла из `data/wiki/` сканер возвращает `missing_projection_pages`, но никогда не удаляет знания из SQLite.
Первый шаг следующей части (Этап 3):
- Прочитать `Ядро.md`, `3.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план без кода.