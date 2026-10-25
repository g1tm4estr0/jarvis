<!-- docs/IMPLEMENTATION_STATUS.md -->
# Статус реализации Jarvis (IMPLEMENTATION_STATUS)

Обновлено: Этап 2B (`done-2b`).

## Готовность этапов (порядок §11 Ядра)

| Этап / Часть | Статус | Краткое содержание |
| :--- | :--- | :--- |
| **0** | `done` | Каркас Cargo, конфиг + секреты, телеметрия, протокол LLM, HTTP/SSE-клиент, `StatefulOutputParser`, `LlmPermitGate`, CLI (`config`, `ask`, `doctor`), тесты потока и `tools/dep_probe`. |
| **1A** | `done` | Пункты 1–7 этапа 1: `RequestContext`, Uuid v7 IDs, автомат `RequestState`, 5-классовая очередь `PrioritySchedulerQueue` с aging/fairness, `LlmScheduler` (вытеснение фона, slot routing, защита от рестартов без прогресса), `CpuPool` + `ResourceGovernor`, SQLite writer/readers (`StorageDb`), `0001_initial.sql`, `migrations` (`ENABLE_FTS5`), `repositories`, `outbox` и тесты. |
| **1B** | `done` | Пункты 8, 9, 9a, 10, 11 этапа 1: внутрипроцессная сериализация сущностей (`EntityLockManager`), `security` (`IdentityContext`, `Capability`, `SecurityPolicy`, `ApprovalDecision`), `CoreHandle` + шина `UiEvent`, `skills/types.rs` и демо-профиль `PassThroughGate`, `Orchestrator` tool loop, последовательный `shutdown`, перевод CLI `ask` на `CoreHandle` и интеграционные тесты этапа 1. |
| **2A** | `done` | Каноническая схема Wiki (`0002_wiki_core.sql`, 13 сущностей), происхождение (`SourceSnapshot`, `SourceFragment`, `ClaimEvidence`), раздельные оси `VerificationState`/`FreshnessStatus` (инвариант N12), закрытый `RelationType`, возобновляемый конвейер детерминированного ввода (стадии 1–3 с упрощённым поиском и 7–9 с `CompilationCheckpoint`), транзакционная инвалидация зависимых сводок (`SummaryDependency`), атомарный экспорт Markdown через `outbox` с защитой ручных правок в Obsidian и политика приватности/удаления. |
| **2B** | `done` | Стадии 4–7 конвейера Wiki с фоновой LLM через `LlmScheduler` (`Priority::Background`, плоские JSON-схемы для 9B, `jsonschema` валидация + 1 ремонт, проверка точной подстроки цитаты, инвариант N12), импорт ручных правок Markdown из `data/wiki/` (`notify` watcher + периодический сканер, сохранение `page_id` при переименовании, сохранение знаний при удалении проекции, `SyncConflict` с unified diff на `similar`), материализованные сводки проекта (`SummaryDependency`, маркировка `stale`, фоновая пересборка) и интеграционные тесты `stage2b_wiki_llm_sync_tests`. |
| **3** | `planned` | Нормализация русского текста + Snowball (`stemmer`), FTS5 + алиасы + графовый ретривер (`retriever`), `llm::token_budget` (`/tokenize`) и сборка контекста (`prompt_builder`). |
| **4A..12B** | `planned` | Веб-поиск (4A, 4B), навыки и полная верификация/подтверждения (5A, 5B), Telegram (6), Web UI / Overlay (6.5A, 6.5B), голосовой конвейер (7A, 7B, 8, 9, 10), планировщик задач (11), релизная стабилизация (12A, 12B). |

## Что реально работает после Этапа 2B
- Полный 9-стадийный возобновляемый конвейер компиляции Wiki (`run_deterministic_ingest` и `run_llm_ingest`) с чекпоинтами стадий в SQLite, историей замены утверждений (`supersedes_claim_id`, `Superseded`/`Disputed`), проверкой точных цитат и защитой от самоназначения `Supported` моделью.
- Двусторонняя синхронизация с Obsidian (`data/wiki/`): атомарный экспорт через `outbox` и импорт ручных правок с сохранением `page_id` при переименовании, защитой знаний при удалении `.md`-файла и фиксацией `SyncConflict` с unified diff при конкурентных изменениях.
- Материализованные сводки проекта с отслеживанием ревизий источников (`SummaryDependency`), мгновенной транзакционной пометкой `stale` при коммите источника, выдачей устаревших сводок с явной маркировкой и фоновой пересборкой.