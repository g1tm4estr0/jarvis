<!-- docs/IMPLEMENTATION_STATUS.md -->
# Статус реализации Jarvis (IMPLEMENTATION_STATUS)

Обновлено: Этап 1A (`done-1a`).

## Готовность этапов (порядок §11 Ядра)

| Этап / Часть | Статус | Краткое содержание |
| :--- | :--- | :--- |
| **0** | `done` | Каркас Cargo, конфиг + секреты, телеметрия, протокол LLM, HTTP/SSE-клиент, `StatefulOutputParser`, `LlmPermitGate`, CLI (`config`, `ask`, `doctor`), тесты потока и `tools/dep_probe`. |
| **1A** | `done` | Пункты 1–7 этапа 1: `RequestContext`, Uuid v7 IDs, автомат `RequestState`, 5-классовая очередь `PrioritySchedulerQueue` с aging/fairness, `LlmScheduler` (вытеснение фона, slot routing, защита от рестартов без прогресса), `CpuPool` + `ResourceGovernor`, SQLite writer/readers (`StorageDb`), `0001_initial.sql`, `migrations` (`ENABLE_FTS5`), `repositories`, `outbox` и тесты. |
| **1B** | `planned` | Пункты 8, 9, 9a, 10, 11 этапа 1: сериализация сущностей, `security` (`identity`, `policy`, минимальный `approvals`), `CoreHandle` + шина `UiEvent`, минимальные `skills/types.rs` и pass-through `skills/gate.rs`, `orchestrator` tool loop, `shutdown`, перевод CLI на `CoreHandle`. |
| **2A** | `planned` | Каноническое хранилище Wiki, `ingest`, `provenance`, `stemmer`, `retriever` (FTS5 + алиасы + граф). |
| **3** | `planned` | `llm::token_budget` с использованием `/tokenize` (или оценки с запасом) и сборка контекста Wiki (`prompt_builder`). |
| **4A** | `planned` | Веб-поиск (`SearxngProvider`, `fetcher` с SSRF-политикой, `extractor`, `evidence`, `cache`). |
| **5A** | `planned` | Каркас навыков (`skills::types`, `registry`, `executor`, безопасные встроенные навыки чтения). |
| **7A..12B** | `planned` | Голосовой конвейер (7A, 7B, 8, 9, 10), Telegram (6), Web UI / Overlay (6.5A, 6.5B), компилятор Wiki (2B), расширенный веб (4B), полная верификация и подтверждения (5B), планировщик задач (11), релизная стабилизация (12A, 12B). |

## Что реально работает после Этапа 1A
- Всё из Этапа 0 (`jarvis config`, `jarvis doctor`, `jarvis ask`).
- Типизированный `RequestContext` и проверенный автомат переходов `RequestState`.
- Пятиклассовая bounded-очередь `PrioritySchedulerQueue` с поддержкой отмены, coalescing спекулятивных задач, deferred retry фоновых задач и защитой от голодания Wiki.
- Приоритетный `LlmScheduler` с одним активным LLM-запросом, вытеснением короткого фонового шага при приходе пользовательского запроса и защитой от бесконечных перезапусков.
- Выделенный `CpuPool` (`Short` / `Heavy`) с кооперативной отменой и подавлением запоздалого результата для непрерываемых вызовов.
- `StorageDb` (выделенный поток writer с ответом после `COMMIT`, WAL + checkpoint control, пул readers), миграция `0001_initial.sql`, проверка `ENABLE_FTS5`, репозитории и `outbox`.