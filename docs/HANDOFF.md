<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 6.5B (Tauri v2 Overlay, Click-Through, WebView2 & DWM Diagnostics)
Сделано в Этапе 6.5B:
- `overlay/src-tauri/src/{lib,diagnostics,commands,main}.rs`: отдельный тонкий клиент `jarvis-overlay.exe` на Tauri v2 (`tauri 2.11.6`) без второй бизнес-логики.
- Pre-flight диагностика Windows 10 до создания WebView: проверка Microsoft Edge WebView2 Runtime в реестре/окружении с русскоязычной инструкцией по установке и проверка DWM/прозрачности (`DwmIsCompositionEnabled`, `EnableTransparency`) с автоматическим переключением в непрозрачный fallback-режим.
- Управление `click-through` (`set_ignore_cursor_events`): в состоянии `Standby` оверлей пропускает клики мыши сквозь окно, а при `ApprovalRequested`, активном запросе (кнопка «Стоп»), голосовом захвате/ответе, `DeviceError` или потере связи с `jarvis.exe` становится интерактивным.
- `overlay/ui/{index.html,overlay.css,overlay.js}`: компактный HUD без WebGL (только CSS), подключающийся к `ws://127.0.0.1:8765/ws` и `/api/{state,cancel,approval}` с локальным токеном из `data/ui_token` и переподключением с экспоненциальным backoff при перезапуске `jarvis.exe`.
- `src/adapters/web_ui/security.rs`: разрешение виртуального Origin Tauri v2 (`http://tauri.localhost`, `https://tauri.localhost`, `tauri://localhost`) при обязательной проверке `Host: 127.0.0.1:8765` и `ui_token`.
- `overlay/src-tauri/tests/overlay_preflight_and_state_tests.rs` и `tests/stage6_5b_overlay_integration_tests.rs`: все тесты зелёные.
Не сделано (предмет следующих частей):
- Голосовой конвейер (Части 7A, 7B, 8, 9, 10), файловые/системные навыки с diff-предпросмотром (Этап 11), финальная стабилизация (12A, 12B).
Ветка/тег: `stage-6.5b` → `main` / `done-6.5b`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
- `ADR-0003`: автономный планировщик `JobScheduler` на `jiff` с leases и идемпотентной доставкой.
Ловушки:
- `data/ui_token` — локальный секрет, не коммитить в Git.
- Оверлей не должен использовать тяжёлые WebGL-эффекты, чтобы не отнимать ресурсы GPU у `llama-server`.
Первый шаг следующей части (7A или 11 по выбору владельца):
- Прочитать `Ядро.md`, задание выбранного этапа, `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план без кода.