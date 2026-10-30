<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 6.5A (Web UI Server, Loopback Security, Browser UI & Voice State Visualization)
Сделано в Этапе 6.5A:
- `src/adapters/web_ui/{mod,protocol,security,state,handlers}.rs`: сервер `axum` на `127.0.0.1:8765`, раздача статики из `ui/`, маршруты `GET /api/state`, `POST /api/{message,cancel,approval,training}`, `GET /ws` и автогенерация схемы `docs/ui_protocol.json` через `schemars`.
- Локальная безопасность: строгая проверка `Host` (`127.0.0.1:<port>` / `localhost:<port>`), `Origin` на `POST` и `WS`, `Sec-Fetch-Site` на `GET /`, отсутствие CORS, 256-битный `data/ui_token` и защита от replay `ApprovalDecision` (`409 Conflict`).
- `WebUiRuntimeState`: монотонный счётчик `seq`, фильтрация `PartialTranscript` строго после `WakeDetected` / `WakeConfirmed` / `CapturingQuery`, синхронизация карточек подтверждения с `ApprovalManager`.
- Фронтенд `ui/`: интегрирован прототип владельца с боевым `HttpJarvisClient.js`, всегда видимой кнопкой «Стоп», карточками `ApprovalRequested`, источниками (`final_url`, `fetched_at` или сниппет-пометкой), бейджами `VerificationState`, индикатором `WakeDetected`, кнопкой режима `Training` и профилем WebGL `powerPreference: 'low-power'`.
- `tests/stage6_5a_web_ui_and_security_tests.rs`: все тесты безопасности, протокола, подтверждений и отмены зелёные.
Не сделано (предмет следующих частей):
- Голосовой конвейер (Части 7A, 7B, 8, 9, 10), планировщик задач (Этап 11), Tauri-оверлей (Часть 6.5B), финальная стабилизация (12A, 12B).
Ветка/тег: `stage-6.5a` → `main` / `done-6.5a`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
Ловушки:
- `data/ui_token` является локальным секретом и НЕ должен попадать в Git (каталог `data/` уже в `.gitignore`).
- При пропуске `seq` или получении `ws_lagged` клиент обязан запрашивать `GET /api/state` и продолжать с нового `seq`, не пытаясь «догнать» пропущенные события.
Первый шаг следующей части (7A, 11 или 6.5B по выбору владельца):
- Прочитать `Ядро.md`, задание выбранного этапа, `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план без кода.