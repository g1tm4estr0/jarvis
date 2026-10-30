<!-- docs/IMPLEMENTATION_STATUS.md -->
# Статус реализации Jarvis (IMPLEMENTATION_STATUS)

Обновлено: Этап 6.5A (`done-6.5a`).

## Готовность этапов (порядок §11 Ядра)

| Этап / Часть | Статус | Краткое содержание |
| :--- | :--- | :--- |
| **0** | `done` | Каркас Cargo, конфиг + секреты, телеметрия, протокол LLM, HTTP/SSE-клиент, `StatefulOutputParser`, `LlmPermitGate`, CLI (`config`, `ask`, `doctor`), тесты потока и `tools/dep_probe`. |
| **1A** | `done` | Пункты 1–7 этапа 1: `RequestContext`, Uuid v7 IDs, автомат `RequestState`, 5-классовая очередь `PrioritySchedulerQueue` с aging/fairness, `LlmScheduler`, `CpuPool` + `ResourceGovernor`, SQLite writer/readers (`StorageDb`), `0001_initial.sql`, `migrations` (`ENABLE_FTS5`), `repositories`, `outbox` и тесты. |
| **1B** | `done` | Пункты 8, 9, 9a, 10, 11 этапа 1: `EntityLockManager`, `security` (`IdentityContext`, `Capability`, `SecurityPolicy`, `ApprovalDecision`), `CoreHandle` + шина `UiEvent`, `skills/types.rs` и `PassThroughGate`, `Orchestrator` tool loop, последовательный `shutdown`, перевод CLI `ask` на `CoreHandle` и тесты этапа 1. |
| **2A** | `done` | Каноническая схема Wiki (`0002_wiki_core.sql`, 13 сущностей), происхождение (`SourceSnapshot`, `SourceFragment`, `ClaimEvidence`), раздельные оси `VerificationState`/`FreshnessStatus` (N12), закрытый `RelationType`, конвейер детерминированного ввода (стадии 1–3 и 7–9 с `CompilationCheckpoint`), инвалидация сводок, экспорт Markdown через `outbox` и политика приватности. |
| **2B** | `done` | Стадии 4–7 конвейера Wiki с фоновой LLM через `LlmScheduler` (`Priority::Background`, плоские JSON-схемы, `jsonschema` + 1 ремонт, проверка подстроки цитаты), импорт ручных правок Markdown из `data/wiki/` (`notify` + сканер, `SyncConflict` с unified diff на `similar`), материализованные сводки и тесты `stage2b_wiki_llm_sync_tests`. |
| **3** | `done` | Миграция `0003_wiki_fts5.sql`, единая русская нормализация + Snowball (`src/wiki/stemmer.rs`), трейт `SemanticIndex` (`src/wiki/semantic.rs`), ретривер FTS5 + алиасы + граф с отсевом `Superseded` (`src/wiki/retriever.rs`), подсчёт токенов через `/tokenize` (`src/llm/token_budget.rs`), сборщик 7 слоёв контекста (`src/llm/prompt_builder.rs`), тесты и бенчмарк. |
| **4A** | `done` | Контракт `LookupRequest`, `SearchProvider`, `SearxngProvider`, `DuckDuckGoHtmlProvider` (`experimental`), `OutboundPrivacyGuard`, планировщик `Fast`/`Standard`/`Research`, `EvidencePacket` в сниппет-режиме и тесты `stage4a_web_lookup_snippet_tests`. |
| **4B** | `done` | `SsrfPolicy` + `SsrfGuard` + `SsrfSafeReqwestResolver`, `PublicWebFetcher`, 4-уровневый кэш `WebCacheStore`, `HtmlExtractor` на `scraper`, проверка ID цитат (`verify_citation_id`), экспорт `WebSourceSnapshotCandidate` и тесты `stage4b_web_fetcher_ssrf_cache_extractor_tests`. |
| **5A** | `done` | Полный паспорт `SkillDescriptor` с `schemars`/`jsonschema`, статический реестр `SkillCatalog` с двухфазным поиском, базовый каталог v1 (`web.lookup`, `wiki.search`, `wiki.read`, `skills.search`, `jobs.list`, `telegram.notify_owner`), 10-шаговый `SkillExecutor`, `SkillExecutionResult` и тесты `stage5a_skills_catalog_and_executor_tests`. |
| **5B** | `done` | Конечный автомат `OperationLifecycleState` (защита N4), `ApprovalPayload` + `ApprovalPreview` + `ApprovalManager` (одноразовый `nonce`, TTL, запрет голосового подтверждения для high-impact, `verify_post_approval_integrity`, N10), `ClaimVerifier`, `PublicationGate` (N11, N12, N13), лимиты `tool loop` и тесты `stage5b_approvals_verifier_gate_and_limits_tests`. |
| **6** | `done` | Адаптер Telegram (`src/adapters/telegram/*`): long polling, `TelegramIdentityGuard`, `TelegramApprovalCallbackManager`, форматирование и чанкинг HTML, исполнение `telegram.notify_owner`. |
| **6.5A** | `done` | Пункты 1–4 и 6 этапа 6.5: сервер `axum` на `127.0.0.1:8765` (`src/adapters/web_ui/*`), защита `Host`/`Origin`/`Sec-Fetch-Site`/локальный `data/ui_token`, поток WebSocket `{v:1, seq, type, data}` с ресинхронизацией через `GET /api/state`, генерация `docs/ui_protocol.json`, интеграция сайта в `ui/` (всегда доступная кнопка «Стоп», карточки подтверждений, источники, состояния голоса и режим `Training`) и тесты `stage6_5a_web_ui_and_security_tests`. |
| **7A..12B** | `planned` | Голосовой конвейер (7A, 7B, 8, 9, 10), планировщик задач (11), Tauri-оверлей (6.5B), релизная стабилизация (12A, 12B). |

## Что реально работает после Этапа 6.5A
- Локальный веб-интерфейс в браузере на `http://127.0.0.1:8765`, работающий с тем же `CoreHandle` и `ApprovalManager`, что CLI и Telegram.
- Полная защита loopback-интерфейса от DNS rebinding (`Host`), межсайтовых запросов (`Origin`, `Sec-Fetch-Site`), отсутствия/подмены `data/ui_token` (`401`) и повторного использования approval `nonce` (`409`).
- Поток событий WebSocket с монотонным `seq`, фильтрацией `PartialTranscript` строго после wake, всегда активной кнопкой «Стоп» (`/api/cancel`) и автоматически генерируемой схемой `docs/ui_protocol.json`.