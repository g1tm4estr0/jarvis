<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 3 (Поиск по Wiki, нормализация и бюджет контекста)
Сделано в Этапе 3:
- `migrations/0003_wiki_fts5.sql` и `src/storage/migrations.rs`: индекс разделов `wiki_sections_fts` (BM25), хранение разделов `wiki_indexed_sections`, контроль ревизий `wiki_fts_index_state` и таблицы семантического индекса.
- `src/wiki/stemmer.rs`: версионированный `RussianNormalizer` (Unicode NFC, нижний регистр, `ё -> е`, Snowball `rust-stemmers`), защита путей Windows `C:\...`, URL, IP, UUID, версий, `.gguf`-моделей, флагов и inline-кода от стемминга; безопасный генератор `FTS5 MATCH`.
- `src/wiki/semantic.rs`: канонический трейт `wiki::SemanticIndex`, кэш `QueryEmbeddingCache` (`model/version/normalized_query`), exact cosine search по SQLite BLOB и блокировка несовместимого индекса при смене модели/размерности.
- `src/wiki/retriever.rs` и `src/wiki/pipeline.rs`: синхронная индексация разделов при принятии ревизии в Стадии 8, разрешение сущностей/алиасов (`strsim`), BM25-ранжирование разделов, граф (1 переход по умолчанию, 2-й при пробеле), фильтрация `Superseded`, сбор `ContextItem` и read-only `retrieve_candidates_readonly`.
- `src/llm/token_budget.rs` и `src/llm/prompt_builder.rs`: `/tokenize` с SHA-256 кэшем и эвристикой с safety margin, резерв `output` (1024 текст / 256 голос с `enable_thinking = false`), сборка 7 слоёв промпта и приоритетное вытеснение без повреждения системных запретов, запроса, одобренных аргументов и пар `AtomicToolTurn`.
- `tests/stage3_retrieval_and_budget_tests.rs` и `benches/wiki_retrieval_bench.rs`: корпус из 9 категорий (`Recall@3 = 1.0`), тесты графа, отставания индекса, `/tokenize` и обрезки бюджета.
Не сделано (предмет следующих этапов):
- Подключение реальной модели эмбеддингов оставлено `planned` (ADR `semantic-search-model` не принимался; основной поиск — `FTS5 + aliases`).
- Веб-поиск (`SearXNG`), SSRF-защита и сборка `EvidencePacket` — предмет Этапа 4A.
Ветка/тег: `stage-3` → `main` / `done-3`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
Ловушки:
- Никогда не передавать сырой пользовательский ввод в `FTS5 MATCH` в обход `RussianNormalizer::build_safe_fts5_match_from_normalized`.
- Для partial-транскрипта голоса (Этап 8) вызывать только `retrieve_candidates_readonly` (без захвата SQLite writer).
Первый шаг следующей части (Этап 4A):
- Прочитать `Ядро.md`, `4A.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план без кода.