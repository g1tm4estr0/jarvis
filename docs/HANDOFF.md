<!-- docs/HANDOFF.md -->
# HANDOFF после Этапа 5B (Operation Lifecycle, Approvals, ClaimVerifier, PublicationGate, Tool Loop Limits)
Сделано в Этапе 5B:
- `src/skills/lifecycle.rs` и `src/storage/repositories.rs`: автомат `OperationLifecycleState` (`Draft → Resolved → AwaitingApproval → Approved → Executing → Succeeded/Failed/Partial/UnknownOutcome` + `Rejected`, `Expired`, `CancelledBeforeExecution`) и защита инварианта N4 (отмена ответа после `Succeeded` никогда не переписывает операцию в `Failed`/`Cancelled`).
- `src/security/approvals.rs`, `src/skills/executor.rs`, `src/core/mod.rs`: `ApprovalPayload`, `ApprovalPreview`, `ApprovalManager` и `CoreHandle::decide_approval` с каноническим JSON SHA-256, одноразовым `nonce`, TTL, запретом голосового подтверждения для high-impact/внешних отправок и повторной проверкой целей/аргументов/ревизии/diff/policy после `Approve` (инварианты N8, N9, N10).
- `src/skills/verifier.rs` и `src/skills/gate.rs`: детерминированный `ClaimVerifier` и `PublicationGate` с `ResponsePolicy` (`LowRiskConversationalStreaming`, `EvidenceGatedFactual`, `ActionResultAfterObserved`, `HighImpactAfterVerification`), блокирующие озвучку непроверенных/оспариваемых утверждений и ложных отчётов об успехе (инварианты N11, N12, N13).
- `src/core/orchestrator.rs` и `tests/stage5b_approvals_verifier_gate_and_limits_tests.rs`: лимиты `tool loop` с возвратом понятного `[PartialResult: ...]` при исчерпании бюджета вывода и все 9 обязательных тестовых сценариев Этапа 5.
Не сделано (предмет следующих частей):
- Голосовой конвейер (Части 7A, 7B, 8, 9, 10), адаптер Telegram и реальная отправка `telegram.notify_owner` (Этап 6), Web UI / Overlay (6.5A, 6.5B), планировщик задач (Этап 11).
Ветка/тег: `stage-5b` → `main` / `done-5b`.
Принятые ADR:
- `ADR-0001`: собственный runner миграций SQLite с `schema_metadata` и SHA-256.
- `ADR-0002`: плоский YAML-frontmatter для совместимости с Obsidian.
Ловушки:
- Голосовое подтверждение (`ApprovalChannelSource::VoiceConfirmation`) разрешено только для обратимых низкорисковых операций в той же `VoiceSessionId`; внешние отправки, удаление и `AlwaysHighImpact` требуют кнопки сайта/оверлея или Telegram-callback.
- Любое изменение `resolved_targets`, `canonical_args`, `expected_resource_revision` или `diff_preview` между показом карточки и стартом отклоняется в `verify_post_approval_integrity` и требует нового подтверждения.
Первый шаг следующей части (по выбору владельца по графу зависимостей §11 Ядра — 7A, 6, 6.5A или 11):
- Прочитать `Ядро.md`, задание выбранного этапа, `docs/FILE_MAP.md`, `docs/HANDOFF.md` и `docs/IMPLEMENTATION_STATUS.md`, выдать план без кода.