<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 6 (Telegram Adapter & Autonomous Jobs Scheduler)
Сделано в Этапе 6:
- `migrations/0004_jobs_and_telegram.sql`: таблицы `adapter_checkpoints`, `jobs`, `job_runs`, `job_deliveries` и `telegram_approval_callbacks`.
- `src/adapters/telegram/*`: авторизация строго по числовым `allowed_user_ids` и `allowed_chat_ids` в `Private`-чатах (`@username` никогда не используется для авторизации); дедупликация `update_id` через устойчивый checkpoint в `adapter_checkpoints`; sliding rate limiter; команды `/stop` (`CancelTarget::CurrentInteractive`), `/status`, `/jobs`; явный `/resume` между каналами; HTML-экранирование и chunking (`<= 4096` символов); непрозрачные одноразовые server-side inline-кнопки подтверждения `cb_a:<uuid>` / `cb_r:<uuid>` с TTL и защитой от двойного клика; исполнение `telegram.notify_owner`.
- `src/jobs/*`: автономный планировщик `JobScheduler` без участия Qwen (`ADR-0003`); детерминированный `RecurrenceSpec` (`Once`, `EveryInterval`, `Daily`, `Weekly`) на `jiff`; разрешение DST gap и DST fold; `ClockJumpDetector` при выходе ПК из сна/гибернации; `MisfirePolicy` со схлопыванием пачки пропущенных слотов; транзакционный захват lease без удержания writer-транзакции при доставке (инвариант N8); перевод прерванных внешних действий в `UnknownOutcome` без слепого повтора (инвариант N11); дедупликация доставок в `job_deliveries` по `(job_id, scheduled_for_utc, channel)`.
- `tests/stage6_telegram_and_jobs_tests.rs`: все обязательные тестовые сценарии этапа 6 зелёные.
Не сделано (предмет следующих частей):
- Голосовой конвейер (Части 7A, 7B, 8, 9, 10), Web UI и Tauri-оверлей (6.5A, 6.5B), планировщик фоновых задач обслуживания (11), стабилизация (12A, 12B).
Ветка/тег: `stage-6` → `main` / `done-6`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
- `ADR-0003`: базовый формат повторов `RecurrenceSpec`, семантика времени (DST, clock jump, misfire) и границы гарантий `jobs/`.
Ловушки:
- Напоминания исполняются строго автономно в `src/jobs/scheduler.rs` без обращения к `llama-server` (Qwen).
- Если `JobRun` с внешним side effect оборвался в состоянии `executing` и его lease истёк, он переводится в `UnknownOutcome`, а задача ставится на паузу без слепого автоматического повтора.
Первый шаг следующей части (по графу зависимостей §11 Ядра — 6.5A, 7A или 11):
- Прочитать `Ядро.md`, задание выбранного этапа, `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план без кода.