<!-- docs/adr/0005-windows-sandbox-and-coding-execution.md -->
# ADR-0005: Файловые права, защита путей Windows NTFS, двухфазный патч и режимы песочницы для кода

- **Статус**: Принято (Этап 11)
- **Дата**: 2026-11-02

## Контекст
В Этапе 11 подключаются реальные навыки с побочными эффектами для локальных файлов и разработки кода на целевой машине Windows 10 x64 (`x86_64-pc-windows-msvc`, 16 ГБ RAM, NTFS).
Необходимо:
1. Разделить файловые права (`FsRead`, `FsList`, `FsCreate`, `FsModify`, `FsDelete`, `CodeExecute`) по явно сконфигурированным рабочим корням (`AllowedRootSpec`).
2. Защитить файловые операции от `../`, абсолютных путей вне корня, симлинков, NTFS junctions / reparse points, коротких 8.3-имён (`~`), ADS (`:`), регистронезависимых коллизий и гонок TOCTOU между проверкой и открытием.
3. Гарантировать, что применяется исключительно одобренный владельцем патч к неизменившейся базовой версии файла (`base_sha256` + `diff_sha256`, инвариант N10).
4. Обеспечить честную модель изоляции запуска тест-профилей (`code.run_test_profile`) без произвольного shell для LLM и без маскировки ослабленного запуска под песочницу.

## Решение
1. **Раздельные Capabilities и защита от утечки чтения**:
   - В `Capability` вводятся `FsRead`, `FsList`, `FsCreate`, `FsModify`, `FsDelete`, `CodeExecute`.
   - Каждый `AllowedRootSpec` задаёт явный набор разрешённых операций и флаг `sensitive_read`. При `sensitive_read = true` даже чтение (`FsRead`) требует подтверждения владельца.
   - Результаты файловых и кодовых навыков помечаются флагом запрета автоматической пересылки во внешние каналы.
2. **Handle-relative доступ и анти-TOCTOU на Windows NTFS**:
   - Рабочий корень открывается дескриптором `cap_std::fs::Dir`.
   - Каждый компонент относительного пути проверяется без следования по ссылкам (`symlink_metadata` + проверка атрибута `FILE_ATTRIBUTE_REPARSE_POINT`, запрет `~` 8.3-алиасов, ADS `:` и зарезервированных имён устройств DOS).
   - При открытии целевого файла сверяется аппаратный идентификатор файла (`volume_serial_number`, `file_index_high`, `file_index_low` через `GetFileInformationByHandle` на Windows) до и после чтения/записи.
3. **Двухфазное применение патчей и карантин удаления**:
   - Подготовка (`fs.propose_patch` / `code.patch_propose`) фиксирует `base_sha256`, размер, unified diff (`similar`) и `diff_sha256`.
   - Применение (`fs.apply_patch` / `code.patch_apply`) требует подтверждения владельца с привязкой к `expected_resource_revision = base_sha256` и `content_attachment_hashes["diff_sha256"] = diff_sha256`. Перед записью базовый файл повторно читается и хешируется; при расхождении возвращается `SkillError::ApprovalStateChanged`.
   - Запись одиночного файла выполняется через временный файл в том же `cap_std::fs::Dir` с обязательным бэкапом (`BackupPolicy`). Для многофайловых патчей ведётся журнал применённых шагов с автоматическим откатом из бэкапа при ошибке на промежуточном файле (либо явным `OperationOutcome::Partial`, если откат не удался).
   - Удаление (`fs.delete`) по умолчанию перемещает файл в карантин `data/quarantine/` с манифестом и сроком хранения `retention_days`.
4. **Честные режимы исполнения тест-профилей (`SandboxExecutionMode`)**:
   - Произвольные команды из текста LLM запрещены; допускается только ссылка на `profile_id` из `WorkspaceSkillsConfig::test_profiles`.
   - Поддерживаются три явно различимых режима:
     - `StrictWindowsJobAndRestrictedToken` — процесс запускается в Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `JOB_OBJECT_LIMIT_ACTIVE_PROCESS`, `JOB_OBJECT_LIMIT_PROCESS_MEMORY`, `JOB_OBJECT_LIMIT_JOB_MEMORY`, `JOB_OBJECT_LIMIT_JOB_TIME`, `JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP`, `JOBOBJECT_BASIC_UI_RESTRICTIONS`) с ограниченным токеном (`CreateRestrictedToken`: `DISABLE_MAX_PRIVILEGE`), изолированным пустым окружением без секретов, блокировкой сетевых/прокси переменных и выделенным временным каталогом `TEMP`/`TMP`.
     - `ResourceBoundedUnsandboxedWithExplicitOwnerGrant` — если сборка/линковка MSVC (`cargo test`, `build.rs`, `mspdbsrv.exe`) несовместима с ограниченным токеном, запуск **не называется песочницей** (`is_sandboxed = false`) и разрешается только при `allow_unsandboxed_test_execution = true` в конфиге и после отдельного подтверждения владельца с предупреждением в карточке.
     - `Disabled` — любое исполнение тест-профилей отклоняется.

## Последствия
- Соблюдаются инварианты N1, N3, N10, N11.
- Исключена подмена файла между показом diff владельцу и записью на диск.
- Исключена ложная маркировка неизолированного запуска `cargo test` как безопасной песочницы.