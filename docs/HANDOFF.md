<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 4A (Контракт web.lookup, SearxngProvider, приватность и EvidencePacket по сниппетам)
Сделано в Этапе 4A:
- `src/web/types.rs` и `src/config.rs`: контракт `LookupRequest` (раздельные `LookupDepth` и `AnswerForm`), `WebConfig` с защитой от конфликта с портом `8080` (`llama-server`), `EvidencePacket` в сниппет-режиме (`search_result_url` и `snippet_hash` заполнены; `final_url = None`, `content_hash = None`, `fetched_at = None`, `fetch_status = NotFetched`).
- `src/web/privacy.rs`: `OutboundPrivacyGuard` блокирует отправку секретов, API-токенов, локальных путей (`C:\Users\...`, `/home/...`), URL с учётными данными и неразрешённых персональных маркеров из Wiki; ведёт маскированный аудит `OutboundSearchAuditRecord`.
- `src/web/profiles.rs`: детерминированное планирование `Fast` / `Standard` / `Research`, 2-й раунд запросов по незакрытым аспектам в `Research`, оценка покрытия `CoverageStatus::Partial` для сниппетов без маскировки под полное исследование.
- `src/web/provider.rs` и `src/web/mod.rs`: трейт `SearchProvider`, `SearxngProvider` (доверенный локальный клиент `no_proxy()`, обработка `ConnectionRefused`, `403`, `429` + `Retry-After`, `5xx`, `unresponsive_engines`), экспериментальный `DuckDuckGoHtmlProvider` (выключен по умолчанию, `≤ 1 req/s`), `WebLookupEngine` и конвертация в `EvidenceBlock` для `PromptBuilder`.
- `tests/stage4a_web_lookup_snippet_tests.rs`: 5 интеграционных тестов на `wiremock` (все зелёные).
Не сделано (предмет следующих частей):
- Загрузка страниц `public_fetcher`, SSRF-резолвер, кэш документов и HTML-экстрактор (`scraper`) — предмет Части 4B (выполняется после 2B по §11 Ядра).
- Регистрация `web.lookup` как навыка в реестре `skills` и его вызов из tool loop — предмет Этапа 5A.
Ветка/тег: `stage-4a` → `main` / `done-4a`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
Ловушки:
- До завершения 4B никогда не заполнять `final_url`, `content_hash` и `fetched_at` в `WebSource` суррогатными данными из сниппета; их отсутствие (`None` и `SourceFetchStatus::NotFetched`) — проверяемый инвариант для UI (6.5A) и верификатора (5B).
- Не смешивать локальный HTTP-клиент `SearxngProvider` с будущим `public_fetcher` (URL из выдачи SearXNG в 4B должны проходить полную SSRF-проверку).
Первый шаг следующей части (Этап 5A по порядку §11 Ядра):
- Прочитать `Ядро.md`, задание Этапа 5 (`5.md`), `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план Части 5A без кода.