<!-- docs/COMPATIBILITY.md -->
# Паспорт совместимости Jarvis (COMPATIBILITY)

Сформировано командой `jarvis doctor`: `2026-10-23T14:47:17.6874219Z`

## 1. Инструментарий и ОС

| Параметр | Значение |
| :--- | :--- |
| Версия Rust (`rustc`) | `rustc 1.99.1 (58cf8f9c3 2026-10-13)` |
| ОС и архитектура | `windows / x86_64` |
| Версия / commit `llama-server` | `b11553-62a6f74ba (from /props)` |
| Проверенный API endpoint | `http://127.0.0.1:8080` |
| Статус `GET /health` | `HTTP 200 ({"status":"ok"})` |
| Сводка `GET /props` | `total_slots=4, default_n_ctx=8192, model_path=C:\Users\user\.cache\huggingface\hub\models--jc-builds--Qwen3.5-9B-Q4_K_M-GGUF\snapshots\633bbf7e94e0cfa510b019bf18ea0bdfcb16f98a\Qwen3.5-9B-Q4_K_M.gguf` |

## 2. Модель и аппаратные ресурсы

| Параметр | Значение |
| :--- | :--- |
| Идентификатор модели (`/v1/models`) | `C:\Users\user\.cache\huggingface\hub\models--jc-builds--Qwen3.5-9B-Q4_K_M-GGUF\snapshots\633bbf7e94e0cfa510b019bf18ea0bdfcb16f98a\Qwen3.5-9B-Q4_K_M.gguf` |
| Локальный путь GGUF | `C:\Users\user\.cache\huggingface\hub\models--jc-builds--Qwen3.5-9B-Q4_K_M-GGUF\snapshots\633bbf7e94e0cfa510b019bf18ea0bdfcb16f98a\Qwen3.5-9B-Q4_K_M.gguf` |
| Размер GGUF (байт) | `5680522464` |
| SHA-256 GGUF | `03b74727a860a56338e042c4420bb3f04b2fec5734175f4cb9fa853daf52b7e8` |
| VRAM (после загрузки модели, NVML) | `total = 11264 MiB, used = 6111 MiB` |
| RAM процесса `jarvis.exe` | `35 MiB` |

## 3. Контекст и слоты (`GET /slots`)

| Параметр | Значение |
| :--- | :--- |
| Доступность `GET /slots` | `supported` |
| Число слотов (`n_parallel`) | `4` |
| Контекст на слот (`n_ctx_per_slot`) | `8192` |
| Общий контекст (`n_ctx_total`) | `32768` |
| `kv_unified` | `unknown` |
| Фактические поля элемента `/slots` | `id, is_processing, n_ctx, speculative` |
| Семантика состояния слота | `is_processing=Some(Bool(false)), state=None` |

## 4. Проверенные возможности API

| Возможность | Статус | Примечание |
| :--- | :--- | :--- |
| Tokenization (`POST /tokenize`) | `supported` | Для `token_budget` этапа 3 |
| Отдельное поле `reasoning_content` | `supported` | В `/v1/chat/completions` |
| Отключение thinking (`chat_template_kwargs.enable_thinking`) | `supported` | `chat_template_kwargs.enable_thinking=false suppressed reasoning_content and produced direct content` |
| Tool calls (`/v1/chat/completions`) | `supported` | `assembled 1 tool call(s)` |
| `response_format` `json_schema` (`/v1/chat/completions`) | `supported` | `valid JSON returned: {"ok": true}` |
| `json_schema` (`/completion`) | `supported` | `valid JSON from /completion: {"ok": true}` |
| Metrics (`GET /metrics`) | `unsupported` | Prometheus/серверные метрики |

## 5. Проверка совместной сборки тяжёлых зависимостей (tools/dep_probe)

- Статус: `pending` (заполняется после запуска `cargo build --release` в `tools/dep_probe`).

## 6. Проверка SQLite (`rusqlite 0.32.1`, `bundled`) — Этапы 1A..6

| Параметр | Значение |
| :--- | :--- |
| Источник SQLite | `rusqlite 0.32.1` (`features = ["bundled"]`) |
| Наличие `ENABLE_FTS5` в `PRAGMA compile_options` | `supported` (проверено автоматически в `storage::migrations::check_fts5_enabled` и тестах) |
| Режим журнала на локальном NTFS | `WAL` (`PRAGMA journal_mode = WAL`, `PRAGMA foreign_keys = ON`, `synchronous = NORMAL`) |
| Актуальная версия схемы БД (`schema_metadata`) | `4` (`0001_initial`, `0002_wiki_core`, `0003_wiki_fts5`, `0004_jobs_and_telegram`) |

## 7. Проверка IANA TZDB (`jiff 0.2.1`) — Этап 6

| Параметр | Значение |
| :--- | :--- |
| Источник IANA TimeZone Database на Windows | `jiff 0.2.1` (`tzdb-bundle-platform` по умолчанию) |
| Проверенные часовые пояса и переходы DST | `Europe/Moscow`, `America/New_York` (DST gap + DST fold проверены в `stage6_telegram_and_jobs_tests`) |

## 8. Аудиоустройства целевой машины (WASAPI / Windows 10) — Этап 7A

| Параметр / Устройство | Значение |
| :--- | :--- |
| Аудио-бэкенд `cpal` | `Windows WASAPI (cpal 0.15.3)` |
| Обнаруженные звуковые устройства (`win32_sounddevice`) | `High Definition Audio Device` (x2), `NVIDIA High Definition Audio` |
| Согласование формата (`negotiate_input_format`) | `Native (44.1 / 48 kHz, 1–2 ch, F32/I16) -> Downmixer -> StatefulResampler16k (rubato 0.16.2) -> 16000 Hz mono f32` |
| Кольцевой буфер `AudioHistory` | `30 с (480 000 отсчётов @ 16 кГц mono), pre-roll = 500 мс (8 000 отсчётов)` |