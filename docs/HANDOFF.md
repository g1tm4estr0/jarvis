<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 4B (PublicWebFetcher, SSRF, 4-уровневый кэш и HTML-экстрактор)
Сделано в Этапе 4B:
- `src/web/ssrf.rs`: `SsrfPolicy`, `SsrfGuard` (на базе `hickory-resolver`) и `SsrfSafeReqwestResolver` — блокировка приватных/loopback/link-local/ULA/IPv4-mapped IPv6 адресов, учётных данных в URL, сервисных портов (`8080`, `8888`), DNS rebinding и редиректов во внутреннюю сеть.
- `src/web/fetcher.rs`: `PublicWebFetcher` (`no_proxy()`, строгий TLS, ручной контроль каждого hop редиректа, общий и per-domain семафоры + `TokenBucketLimiter`, потоковый лимит тела, фильтр `Content-Type`, условные заголовки `ETag`/`Last-Modified`).
- `src/web/cache.rs`: 4 отдельных кэша (`Search result`, `HTTP document`, `Extracted text`, `Selected evidence`) с версиями парсера и запретом выдачи `Stale` кэша как свежего подтверждения для актуальных запросов.
- `src/web/extractor.rs` и `src/web/mod.rs`: детерминированный `HtmlExtractor` (`scraper`, очистка boilerplate, локатор `DocumentSection`, маркировка prompt injection), интеграция в `WebLookupEngine`, проверка ID цитат (`verify_citation_id`) и экспорт `WebSourceSnapshotCandidate` для Wiki.
- `tests/stage4b_web_fetcher_ssrf_cache_extractor_tests.rs`: 6 интеграционных тестов всех сценариев п. 10 (все зелёные).
Не сделано (предмет следующих частей):
- Оформление `web.lookup` и локальных инструментов как навыков `Skill` в реестре `skills` с JSON Schema валидацией — предмет Этапа 5A.
- Полный `ResponseGate` / `ClaimVerifier` и подсистема пользовательских подтверждений `ApprovalManager` — предмет Этапа 5B.
Ветка/тег: `stage-4b` → `main` / `done-4b`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
Ловушки:
- `PublicWebFetcher` никогда не должен использоваться для обращения к локальным `llama-server` (`:8080`) или `SearXNG` (`:8888`) — для них существуют отдельные доверенные клиенты.
- Полнотекстовые выдержки из `HtmlExtractor` остаются `VerificationState::Unverified` (с меткой `untrusted_external_web_content`) до прохождения верификатора Этапа 5B.
Первый шаг следующей части (Этап 5A по §11 Ядра):
- Прочитать `Ядро.md`, задание Этапа 5 (`5.md`), `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план Части 5A без кода.