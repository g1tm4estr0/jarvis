<!-- docs/IMPLEMENTATION_STATUS.md -->
# Статус реализации Jarvis (IMPLEMENTATION_STATUS)

Обновлено: Этап 2A (`done-2a`).

## Готовность этапов (порядок §11 Ядра)

| Этап / Часть | Статус | Краткое содержание |
| :--- | :--- | :--- |
| **0** | `done` | Каркас Cargo, конфиг + секреты, телеметрия, протокол LLM, HTTP/SSE-клиент, `StatefulOutputParser`, `LlmPermitGate`, CLI (`config`, `ask`, `doctor`), тесты потока и `tools/dep_probe`. |
| **1A** | `done` | Пункты 1–7 этапа 1: `RequestContext`, Uuid v7 IDs, автомат `RequestState`, 5-классовая очередь `PrioritySchedulerQueue` с aging/fairness, `LlmScheduler` (вытеснение фона, slot routing, защита от рестартов без прогресса), `CpuPool` + `ResourceGovernor`, SQLite writer/readers (`StorageDb`), `0001_initial.sql`, `migrations` (`ENABLE_FTS5`), `repositories`, `outbox` и тесты. |
| **1B** | `done` | Пункты 8, 9, 9a, 10, 11 этапа 1: внутрипроцессная сериализация сущностей (`EntityLockManager`), `security` (`IdentityContext`, `Capability`, `SecurityPolicy`, `ApprovalDecision`), `CoreHandle` + шина `UiEvent`, `skills/types.rs` и демо-профиль `PassThroughGate`, `Orchestrator` tool loop, последовательный `shutdown`, перевод CLI `ask` на `CoreHandle` и интеграционные тесты этапа 1. |
| **2A** | `done` | Каноническая схема Wiki (`0002_wiki_core.sql`, 13 сущностей), происхождение (`SourceSnapshot`, `SourceFragment`, `ClaimEvidence`), раздельные оси `VerificationState`/`FreshnessStatus` (инвариант N12), закрытый `RelationType`, возобновляемый конвейер детерминированного ввода (стадии 1–3 с упрощённым поиском и 7–9 с `CompilationCheckpoint`), транзакционная инвалидация зависимых сводок (`SummaryDependency`), атомарный экспорт Markdown через `outbox` с защитой ручных правок в Obsidian и политика приватности/удаления. |
| **3** | `planned` | Нормализация русского текста + Snowball (`stemmer`), FTS5 + алиасы + графовый ретривер (`retriever`), `llm::token_budget` (`/tokenize`) и сборка контекста (`prompt_builder`). |
| **4A** | `planned` | Веб-поиск (`SearxngProvider`, `fetcher` с SSRF-политикой, `extractor`, `evidence`, `cache`). |
| **5A** | `planned` | Каркас навыков (`skills::types`, `registry`, `executor`, безопасные встроенные навыки чтения). |
| **7A..12B** | `planned` | Голосовой конвейер (7A, 7B, 8, 9, 10), Telegram (6), Web UI / Overlay (6.5A, 6.5B), компилятор Wiki с LLM и импортом Markdown (2B), расширенный веб (4B), полная верификация и подтверждения (5B), планировщик задач (11), релизная стабилизация (12A, 12B). |

## Что реально работает после Этапа 2A
- Каноническое хранилище Wiki в SQLite (`migrations/0002_wiki_core.sql`) со строгой проверкой типов (`STRICT`) и дедупликацией снимков/фрагментов по SHA-256.
- Детерминированный возобновляемый конвейер (`WikiEngine::run_deterministic_ingest`) с чекпоинтами стадий, проверкой `base_revision` под защитой `EntityLockManager`, транзакционной пометкой зависимых сводок `stale` и постановкой задач экспорта в `outbox` в одной транзакции с коммитом ревизии.
- Атомарный экспорт Markdown с YAML-frontmatter (ADR-0002) в `data/wiki/`, фильтрацией зарезервированных имён Windows (`CON`, `NUL` и др.), retry/backoff и защитой от перезаписи несохранённых ручных правок на диске (`SyncConflict`).
- Защита приватности: блокировка сохранения секретов/токенов/паролей и сырых случайных ответов, проверка согласия владельца, маркировка сигналов prompt injection в источниках и каскадное удаление приватных данных.