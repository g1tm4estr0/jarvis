<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 11 (Файловые навыки, кодовые инструменты и песочница Windows)
Сделано в Этапе 11:
- `docs/api_notes/windows-job-objects.md`, `ADR-0005`, `ADR-0006`: зафиксированы сигнатуры `windows` Job Objects, `cap-std`, `dunce`, `ignore`, архитектура файловой безопасности/песочницы на Windows 10 и требования v2 для внешних сообщений (без кода/заглушек в v1).
- `src/security/policy.rs`, `src/skills/workspace_types.rs`, `src/skills/path_guard.rs`: введены раздельные права `FsRead`, `FsList`, `FsCreate`, `FsModify`, `FsDelete`, `CodeExecute`; реализован дескрипторный доступ через `cap_std::fs::Dir`, защита от `..`, путей вне корня, 8.3-имён, ADS, симлинков, NTFS junctions (`FILE_ATTRIBUTE_REPARSE_POINT`) и гонок TOCTOU (`GetFileInformationByHandle`), а также поддержка `sensitive_read`.
- `src/skills/file_ops.rs` и `src/skills/coding.rs`: реализованы двухфазные патчи (`base_sha256` + `diff_sha256` на `similar`) с бэкапом, заменой через временный файл, журналом отката для многофайловых патчей и карантином удаления (`data/quarantine/`); подключены навыки `fs.read`, `fs.list`, `fs.apply_patch`, `fs.delete`, `code.tree`, `code.read_range`, `code.search`, `code.symbols`, `code.patch_propose`, `code.patch_apply`, `code.run_test_profile`.
- `src/skills/sandbox.rs`: реализованы `WindowsJobObjectGuard` и `WindowsJobSandboxRunner` (лимиты CPU/RAM/времени/процессов, `KILL_ON_JOB_CLOSE`, очистка секретов из `env`, изолированный `TEMP`, усечение `stdout`/`stderr` и честные режимы `StrictWindowsJobAndRestrictedToken` / `ResourceBoundedUnsandboxedWithExplicitOwnerGrant` / `Disabled`).
- `src/skills/builtin.rs` и `tests/stage11_fs_coding_sandbox_and_approvals_tests.rs`: закреплён `UnknownOutcome` без blind retry для `telegram.notify_owner` и добавлены интеграционные тесты всех угроз п. 1–6 `11.md`.

Не сделано (предмет Этапов 12A и 12B):
- Этап 12A: сквозные сценарии и security/red-team проверка всех контуров (голос + память + веб + навыки + подтверждения).
- Этап 12B: нагрузочные испытания, замер бюджетов RAM/VRAM/CPU на целевой машине (16 ГБ RAM) и финальный release-профиль.

Ветка/тег: `stage-11` → `main` / `done-11`.

Принятые ADR:
- `ADR-0001`..`ADR-0004`: миграции SQLite, плоский frontmatter Obsidian, `JobScheduler` на `jiff`, `EchoCanceller` и режимы дуплекса.
- `ADR-0005`: файловая защита Windows NTFS (`cap-std`), двухфазный патч и честные режимы Windows-песочницы.
- `ADR-0006`: требования безопасности к внешним интеграциям сообщений для v2.

Первый шаг следующей части (Этап 12A):
- В новом чате прочитать `Ядро.md`, `12.md`, `docs/FILE_MAP.md`, `docs/HANDOFF.md`, `docs/IMPLEMENTATION_STATUS.md` и выдать план Части 12A без кода.