<!-- docs/IMPLEMENTATION_STATUS.md -->
# Статус реализации Jarvis (IMPLEMENTATION_STATUS)

Обновлено: Этап 0 (`done-0`).

## Готовность этапов (порядок §11 Ядра)

| Этап / Часть | Статус | Краткое содержание |
| :--- | :--- | :--- |
| **0** | `done` | Каркас Cargo, конфиг + секреты, телеметрия, протокол LLM, HTTP/SSE-клиент, `StatefulOutputParser`, `LlmPermitGate`, CLI (`config`, `ask`, `doctor`), тесты потока и `tools/dep_probe`. |
| **1A** | `planned` | Ядро `core` (`RequestId` и др. Uuid v7 newtypes, `Priority`, `RequestContext`, `CoreHandle`, `UiEvent`), приоритетный планировщик `llm::scheduler::LlmScheduler`, `prompt_builder`. |
| **1B** | `planned` | `storage` (SQLite writer/readers, миграции `0001_initial.sql`), базовые `security` (`identity`, `policy`, минимальный `approvals`), временный pass-through `skills::gate`. |
| **2A** | `planned` | Каноническое хранилище Wiki, `ingest`, `provenance`, `stemmer`, `retriever` (FTS5 + алиасы + граф). |
| **3** | `planned` | `llm::token_budget` с использованием `/tokenize` (или оценки с запасом) и сборка контекста Wiki. |
| **4A** | `planned` | Веб-поиск (`SearxngProvider`, `fetcher` с SSRF-политикой, `extractor`, `evidence`, `cache`). |
| **5A** | `planned` | Каркас навыков (`skills::types`, `registry`, `executor`, безопасные встроенные навыки чтения). |
| **7A..12B** | `planned` | Голосовой конвейер (7A, 7B, 8, 9, 10), Telegram (6), Web UI / Overlay (6.5A, 6.5B), компилятор Wiki (2B), расширенный веб (4B), полная верификация и подтверждения (5B), планировщик задач (11), релизная стабилизация (12A, 12B). |

## Что реально работает после Этапа 0
- Загрузка и валидация `config/default.toml`, разделение и маскирование `SecretsConfig`.
- Команда `jarvis config`: показ эффективных несекретных настроек.
- Команда `jarvis ask`: потоковый запрос к `llama-server` с разбором `reasoning_content` / `<think>...</think>`, `ContentDelta`, `ToolCallDelta`, поддержкой `--no-think` (`chat_template_kwargs.enable_thinking = false`), отменой по `Ctrl+C` или `--cancel-after-ms` и выводом метрик.
- Команда `jarvis doctor`: проверка `/health`, `/props`, `/slots`, `/v1/models`, `/tokenize`, `/metrics`, пробные запросы API, замер VRAM через NVML, потоковый расчёт SHA-256 GGUF с кэшем и запись `docs/COMPATIBILITY.md`.