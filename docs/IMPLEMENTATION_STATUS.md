<!-- docs/IMPLEMENTATION_STATUS.md -->
# Статус реализации Jarvis (IMPLEMENTATION_STATUS)

Обновлено: Этап 1B (`done-1b`).

## Готовность этапов (порядок §11 Ядра)

| Этап / Часть | Статус | Краткое содержание |
| :--- | :--- | :--- |
| **0** | `done` | Каркас Cargo, конфиг + секреты, телеметрия, протокол LLM, HTTP/SSE-клиент, `StatefulOutputParser`, `LlmPermitGate`, CLI (`config`, `ask`, `doctor`), тесты потока и `tools/dep_probe`. |
| **1A** | `done` | Пункты 1–7 этапа 1: `RequestContext`, Uuid v7 IDs, автомат `RequestState`, 5-классовая очередь `PrioritySchedulerQueue` с aging/fairness, `LlmScheduler` (вытеснение фона, slot routing, защита от рестартов без прогресса), `CpuPool` + `ResourceGovernor`, SQLite writer/readers (`StorageDb`), `0001_initial.sql`, `migrations` (`ENABLE_FTS5`), `repositories`, `outbox` и тесты. |
| **1B** | `done` | Пункты 8, 9, 9a, 10, 11 этапа 1: внутрипроцессная сериализация сущностей (`EntityLockManager`), `security` (`IdentityContext`, `Capability`, `SecurityPolicy`, `ApprovalDecision`), `CoreHandle` + шина `UiEvent`, `skills/types.rs` и демо-профиль `PassThroughGate`, `Orchestrator` tool loop, последовательный `shutdown`, перевод CLI `ask` на `CoreHandle` и интеграционные тесты этапа 1. |
| **2A** | `planned` | Каноническое хранилище Wiki, `ingest`, `provenance`, `stemmer`, `retriever` (FTS5 + алиасы + граф). |
| **3** | `planned` | `llm::token_budget` с использованием `/tokenize` (или оценки с запасом) и сборка контекста Wiki (`prompt_builder`). |
| **4A** | `planned` | Веб-поиск (`SearxngProvider`, `fetcher` с SSRF-политикой, `extractor`, `evidence`, `cache`). |
| **5A** | `planned` | Каркас навыков (`skills::types`, `registry`, `executor`, безопасные встроенные навыки чтения). |
| **7A..12B** | `planned` | Голосовой конвейер (7A, 7B, 8, 9, 10), Telegram (6), Web UI / Overlay (6.5A, 6.5B), компилятор Wiki (2B), расширенный веб (4B), полная верификация и подтверждения (5B), планировщик задач (11), релизная стабилизация (12A, 12B). |

## Что реально работает после Этапа 1B
- Полностью завершён Этап 1: типизированный управляющий контур `CoreHandle` с bounded-очередями, мгновенной отменой по control-пути без ожидания очереди, защитой от утечки запоздалых результатов в другие запросы и устойчивым журналом состояния в SQLite.
- Внутрипроцессная сериализация сущностей (`EntityLockManager`) с каноническим порядком блокировки нескольких ключей, проверкой ревизии в БД и освобождением блокировки до подтверждения.
- Политика безопасности deny-by-default (`SecurityPolicy`, `IdentityContext`) с защитой от эскалации прав из недоверенного текста и блокировкой `ApprovalRequired` до этапа 5B.
- Явный цикл инструментов (`Orchestrator`) с лимитами шагов, повторов ошибочных аргументов и размера результата, а также публикацией ответов через `PassThroughGate`.
- Координированный `CoreHandle::shutdown()` с пометкой незавершённых операций (`unknown_outcome`) и закрытием writer без убийства внешнего `llama-server.exe`.