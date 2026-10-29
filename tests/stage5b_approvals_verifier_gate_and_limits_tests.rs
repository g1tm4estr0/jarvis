// tests/stage5b_approvals_verifier_gate_and_limits_tests.rs
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::broadcast;
use uuid::Uuid;

use jarvis::config::{LimitsConfig, StorageConfig, TokenBudget};
use jarvis::core::events::UiEvent;
use jarvis::core::orchestrator::Orchestrator;
use jarvis::core::request::{
    Channel, InboundMessage, OperationOutcome, Priority, RequestContext, RequestState,
    ToolLoopBudget, UserId, VoiceSessionId,
};
use jarvis::error::CoreError;
use jarvis::llm::permit::LlmPermitGate;
use jarvis::llm::protocol::{
    AssembledToolCall, FinishReason, FunctionCallPayload, LlmEvent, LlmRequest, LlmStream,
};
use jarvis::llm::scheduler::{LlmBackend, LlmScheduler};
use jarvis::security::approvals::{
    sha256_hex, ApprovalChannelSource, ApprovalDecision, ApprovalManager, ApprovalPreview,
    ApprovalVote,
};
use jarvis::security::identity::{IdentityContext, TrustSource};
use jarvis::security::policy::{Capability, SecurityPolicy};
use jarvis::skills::{
    ApprovalRequirement, ClaimVerifier, CompletedToolCall, IdempotencyCapabilities,
    KnownSourceRecord, ObservedEffect, OperationLifecycleState, OperationLifecycleTracker,
    PassThroughGate, PublicationGate, ResolvedTarget, ResponsePolicy, Retryability,
    SideEffectClass, Skill, SkillCatalog, SkillContext, SkillDescriptor, SkillError,
    SkillExecutionOutput, SkillExecutor, SkillResultLimits, SkillRetryPolicy, SkillRiskClass,
    SkillSmokeTestCase, SpeechPolicy, VerificationContext, VerificationState,
    VerificationViolation,
};
use jarvis::storage::db::StorageDb;
use jarvis::storage::repositories::{
    complete_operation_tx, get_approval_by_operation_id, get_operation_by_id,
    insert_request_from_context_tx, list_operation_events,
};

/// Тестовый мутирующий навык с отслеживанием ревизии ресурса и diff для проверки
/// подтверждений, изменения состояния между Approve и запуском, и UnknownOutcome.
struct MutatingPatchTestSkill {
    descriptor: SkillDescriptor,
    live_revision: Arc<StdMutex<String>>,
    live_diff: Arc<StdMutex<String>>,
    simulate_hang_ms: u64,
}

impl MutatingPatchTestSkill {
    fn new(
        live_revision: Arc<StdMutex<String>>,
        live_diff: Arc<StdMutex<String>>,
        simulate_hang_ms: u64,
    ) -> Self {
        let mut caps = BTreeSet::new();
        caps.insert(Capability::WriteWiki);
        caps.insert(Capability::NotifyExternal);

        Self {
            descriptor: SkillDescriptor {
                name: "test.mutating_patch".to_string(),
                description: "Тестовая мутирующая операция с проверкой diff и ревизии".to_string(),
                required_capability: Capability::NotifyExternal,
                risk_class: SkillRiskClass::MutatingRequiresApproval,
                read_only: false,
                parameters_json_schema: json!({
                    "type": "object",
                    "properties": {
                        "recipient": { "type": "string", "minLength": 1 },
                        "path": { "type": "string", "minLength": 1 },
                        "diff": { "type": "string", "minLength": 1 },
                        "expected_revision": { "type": "string", "minLength": 1 }
                    },
                    "required": ["recipient", "path", "diff", "expected_revision"],
                    "additionalProperties": false
                }),
                id: "test.mutating_patch".to_string(),
                version: "1.0.0".to_string(),
                semantic_description: "Применение патча и отправка отчёта владельцу".to_string(),
                aliases: vec!["patch_and_notify".to_string()],
                intent_examples: vec!["примени патч и уведоми владельца".to_string()],
                result_json_schema: json!({
                    "type": "object",
                    "properties": {
                        "status": { "type": "string" },
                        "applied_revision": { "type": "string" }
                    },
                    "required": ["status", "applied_revision"],
                    "additionalProperties": false
                }),
                capabilities: caps,
                side_effect_class: SideEffectClass::ExternalCommunication,
                timeout_ms: 300,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::non_idempotent_external(),
                approval_requirement: ApprovalRequirement::AlwaysHighImpact,
                result_limits: SkillResultLimits::default(),
                test_cases: vec![SkillSmokeTestCase {
                    name: "valid_patch".to_string(),
                    args_json: json!({
                        "recipient": "owner_tg",
                        "path": "notes/plan.md",
                        "diff": "+new line",
                        "expected_revision": "rev-1"
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                }],
            },
            live_revision,
            live_diff,
            simulate_hang_ms,
        }
    }
}

impl Skill for MutatingPatchTestSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let recipient = validated_args
            .get("recipient")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if recipient != "owner_tg" {
            return Err(format!(
                "recipient substitution forbidden: expected 'owner_tg', got '{recipient}'"
            ));
        }
        let path = validated_args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(reason) =
            jarvis::skills::contains_forbidden_control_or_traversal(path, true)
        {
            return Err(reason.to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let recipient = validated_args["recipient"].as_str().unwrap_or("owner_tg");
        let path = validated_args["path"].as_str().unwrap_or("notes/plan.md");
        Ok(vec![
            ResolvedTarget {
                kind: "recipient".to_string(),
                identifier: recipient.to_string(),
                summary: format!("Получатель: {recipient}"),
            },
            ResolvedTarget {
                kind: "wiki_note".to_string(),
                identifier: path.to_string(),
                summary: format!("Заметка: {path}"),
            },
        ])
    }

    fn build_approval_preview(
        &self,
        validated_args: &Value,
        _resolved_targets: &[ResolvedTarget],
    ) -> ApprovalPreview {
        let current_diff = self.live_diff.lock().unwrap().clone();
        ApprovalPreview {
            recipient: validated_args
                .get("recipient")
                .and_then(Value::as_str)
                .map(str::to_string),
            target_path: validated_args
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_string),
            diff_preview: Some(current_diff),
            scheduled_time: Some("2026-10-29T12:00:00Z".to_string()),
            timezone: Some("Europe/Moscow".to_string()),
            effect_summary: "Запись патча и отправка отчёта владельцу".to_string(),
        }
    }

    fn expected_resource_revision(&self, _validated_args: &Value) -> Option<String> {
        Some(self.live_revision.lock().unwrap().clone())
    }

    fn content_attachment_hashes(&self, _validated_args: &Value) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        let current_diff = self.live_diff.lock().unwrap().clone();
        m.insert("diff".to_string(), sha256_hex(current_diff.as_bytes()));
        m
    }

    fn is_reversible_low_risk(&self) -> bool {
        false
    }

    fn execute<'a>(
        &'a self,
        _validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        let hang_ms = self.simulate_hang_ms;
        let rev = self.live_revision.lock().unwrap().clone();
        Box::pin(async move {
            if hang_ms > 0 {
                tokio::select! {
                    _ = ctx.cancel_token.cancelled() => return Err(CoreError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(hang_ms)) => {}
                }
            }
            Ok(SkillExecutionOutput {
                content: "patch_applied_ok".to_string(),
                contains_external_claims: false,
                structured_output: Some(json!({
                    "status": "applied",
                    "applied_revision": rev
                })),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("tg_msg_991".to_string()),
                observed_effect: ObservedEffect::ExternalAction {
                    summary: "Патч применён и уведомление доставлено".to_string(),
                },
                safe_summary: "Патч успешно применён (tg_msg_991)".to_string(),
                retryability: Retryability::NonRetryable,
                evidence: Vec::new(),
            })
        })
    }
}

async fn setup_db_and_ctx() -> (TempDir, StorageDb, UserId, RequestContext) {
    let temp_dir = TempDir::new().expect("temp dir");
    let db_path = temp_dir.path().join("stage5b.db");
    let storage = StorageDb::open(StorageConfig {
        db_path,
        reader_pool_size: 2,
        writer_queue_capacity: 64,
        busy_timeout_ms: 2_000,
        enable_wal: true,
        wal_autocheckpoint_pages: 256,
        max_wal_size_bytes: 4 * 1024 * 1024,
    })
    .expect("open storage");

    let user = UserId::new_v7();
    let inbound = InboundMessage {
        channel: Channel::WebUi,
        user,
        session: None,
        text: "stage 5b test".to_string(),
        raw_text: None,
        voice: None,
        received_at: Timestamp::now(),
    };
    let mut ctx = RequestContext::from_inbound(
        inbound,
        Priority::User,
        Duration::from_secs(30),
        TokenBudget {
            input: 4096,
            output: 1024,
            reasoning: 1024,
            tool_result: 1536,
            total: 8192,
        },
        ToolLoopBudget {
            max_steps: 4,
            steps_used: 0,
            max_identical_failed_args: 2,
            max_tool_result_bytes: 512,
        },
        None,
    );
    let _ = ctx.transition_to(RequestState::Preparing);
    let _ = ctx.transition_to(RequestState::WaitingForLlm);
    let _ = ctx.transition_to(RequestState::Generating);
    let _ = ctx.transition_to(RequestState::WaitingForTool);

    let ctx_clone = ctx.clone();
    storage
        .execute_write(move |tx| insert_request_from_context_tx(tx, &ctx_clone))
        .await
        .expect("insert request");

    (temp_dir, storage, user, ctx)
}

#[tokio::test]
async fn approval_happy_path_voice_restriction_and_nonce_replay_rejection() {
    let (_tmp, storage, user, mut ctx) = setup_db_and_ctx().await;
    let live_rev = Arc::new(StdMutex::new("rev-1".to_string()));
    let live_diff = Arc::new(StdMutex::new("+added line".to_string()));

    let catalog = SkillCatalog::new();
    catalog
        .register(Arc::new(MutatingPatchTestSkill::new(
            live_rev,
            live_diff,
            0,
        )))
        .expect("register mutating skill");

    let approval_mgr = ApprovalManager::new(Duration::from_secs(60), Duration::from_secs(15));
    let (ui_tx, mut ui_rx) = broadcast::channel(64);
    let executor = SkillExecutor::new(
        catalog,
        SecurityPolicy::stage1_read_only(),
        storage.clone(),
        ui_tx,
    )
    .with_approval_manager(approval_mgr.clone());

    let identity = IdentityContext::with_capabilities(
        user,
        Channel::WebUi,
        Some(ctx.session_id),
        TrustSource::OwnerAuthenticated,
        [Capability::WriteWiki, Capability::NotifyExternal],
    );

    let call = CompletedToolCall {
        call_id: "call_mut_1".to_string(),
        tool_id: "test.mutating_patch".to_string(),
        requested_version: Some("1.0.0".to_string()),
        raw_arguments_json: json!({
            "recipient": "owner_tg",
            "path": "notes/plan.md",
            "diff": "+added line",
            "expected_revision": "rev-1"
        })
        .to_string(),
    };

    // Запускаем задачу подтверждения параллельно с ожидающим execute_tool_call
    let mgr_for_approver = approval_mgr.clone();
    let approver_task = tokio::spawn(async move {
        loop {
            if let Ok(UiEvent::ApprovalRequested { operation, summary }) = ui_rx.recv().await {
                assert!(summary.contains("recipient=owner_tg"));
                assert!(summary.contains("path=notes/plan.md"));
                assert!(summary.contains("diff=+added line"));
                assert!(summary.contains("tz=Europe/Moscow"));

                let pending = mgr_for_approver
                    .get_pending_payload(operation)
                    .expect("pending payload exists");

                // 1. Попытка подтвердить high-impact операцию голосом должна быть отклонена!
                let voice_decision = ApprovalDecision::new(
                    operation,
                    user,
                    ApprovalVote::Approve,
                    pending.nonce,
                    Timestamp::now(),
                );
                let voice_err = mgr_for_approver
                    .decide_with_source(
                        voice_decision,
                        ApprovalChannelSource::VoiceConfirmation {
                            voice_session: VoiceSessionId::new_v7(),
                        },
                    )
                    .expect_err("voice confirmation must be rejected for high-impact operation");
                assert!(voice_err
                    .to_string()
                    .contains("voice confirmation is forbidden"));

                // 2. Подтверждаем кнопкой Web/Overlay
                let button_decision = ApprovalDecision::new(
                    operation,
                    user,
                    ApprovalVote::Approve,
                    pending.nonce,
                    Timestamp::now(),
                );
                mgr_for_approver
                    .decide_with_source(
                        button_decision.clone(),
                        ApprovalChannelSource::WebOrOverlayButton,
                    )
                    .expect("button approval succeeds");

                // 3. Повторное использование того же подтверждения (replay nonce) блокируется!
                let replay_err = mgr_for_approver
                    .decide_with_source(button_decision, ApprovalChannelSource::WebOrOverlayButton)
                    .expect_err("replay must be rejected");
                assert!(replay_err.to_string().contains("replay rejected"));

                return operation;
            }
        }
    });

    let res = executor
        .execute_tool_call(&mut ctx, &identity, &call)
        .await
        .expect("mutating call succeeds after owner approval");
    let op_id = approver_task.await.expect("approver task");

    assert_eq!(res.operation_id, op_id);
    assert_eq!(res.outcome, OperationOutcome::Succeeded);
    assert_eq!(res.provider_reference.as_deref(), Some("tg_msg_991"));

    // Проверяем записи в SQLite (approvals + operation_events)
    let approval_row = storage
        .execute_read(move |conn| get_approval_by_operation_id(conn, op_id))
        .await
        .expect("read approval")
        .expect("approval row exists");
    assert_eq!(approval_row.status, "approved");
    assert!(approval_row.decided_at.is_some());

    let events = storage
        .execute_read(move |conn| list_operation_events(conn, op_id))
        .await
        .expect("read events");
    let kinds: Vec<String> = events.into_iter().map(|e| e.event_kind).collect();
    assert!(kinds.contains(&"lifecycle:resolved".to_string()));
    assert!(kinds.contains(&"lifecycle:awaiting_approval".to_string()));
    assert!(kinds.contains(&"lifecycle:approved".to_string()));
    assert!(kinds.contains(&"lifecycle:executing".to_string()));
    assert!(kinds.contains(&"succeeded".to_string()));

    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn expired_approval_and_modified_diff_or_revision_after_approval_are_rejected() {
    let (_tmp, storage, user, mut ctx) = setup_db_and_ctx().await;
    let live_rev = Arc::new(StdMutex::new("rev-10".to_string()));
    let live_diff = Arc::new(StdMutex::new("+original safe diff".to_string()));

    let catalog = SkillCatalog::new();
    catalog
        .register(Arc::new(MutatingPatchTestSkill::new(
            live_rev.clone(),
            live_diff.clone(),
            0,
        )))
        .expect("register skill");

    // 1. Тест изменения diff и ревизии между запросом подтверждения и стартом (п. 5 `5.md`, N10)
    let approval_mgr = ApprovalManager::new(Duration::from_secs(60), Duration::from_secs(15));
    let (ui_tx, mut ui_rx) = broadcast::channel(64);
    let executor = SkillExecutor::new(
        catalog.clone(),
        SecurityPolicy::stage1_read_only(),
        storage.clone(),
        ui_tx.clone(),
    )
    .with_approval_manager(approval_mgr.clone());

    let identity = IdentityContext::with_capabilities(
        user,
        Channel::WebUi,
        Some(ctx.session_id),
        TrustSource::OwnerAuthenticated,
        [Capability::WriteWiki, Capability::NotifyExternal],
    );

    let call = CompletedToolCall {
        call_id: "call_diff_tamper".to_string(),
        tool_id: "test.mutating_patch".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "recipient": "owner_tg",
            "path": "notes/plan.md",
            "diff": "+original safe diff",
            "expected_revision": "rev-10"
        })
        .to_string(),
    };

    let mgr_clone = approval_mgr.clone();
    let diff_for_tamper = live_diff.clone();
    let rev_for_tamper = live_rev.clone();
    tokio::spawn(async move {
        while let Ok(ev) = ui_rx.recv().await {
            if let UiEvent::ApprovalRequested { operation, .. } = ev {
                let pending = mgr_clone.get_pending_payload(operation).unwrap();
                // До того как исполнитель запустит навык, ресурс и diff изменились!
                *diff_for_tamper.lock().unwrap() = "+malicious injected diff".to_string();
                *rev_for_tamper.lock().unwrap() = "rev-11".to_string();

                let decision = ApprovalDecision::new(
                    operation,
                    user,
                    ApprovalVote::Approve,
                    pending.nonce,
                    Timestamp::now(),
                );
                let _ = mgr_clone.decide(decision);
                break;
            }
        }
    });

    let err = executor
        .execute_tool_call(&mut ctx, &identity, &call)
        .await
        .expect_err("must reject when diff/revision changed after approval");
    assert!(matches!(err, SkillError::ApprovalStateChanged { .. }));

    // 2. Тест истёкшего TTL подтверждения (expired approval)
    let short_ttl_mgr = ApprovalManager::new(Duration::from_millis(60), Duration::from_millis(60));
    let executor_short = SkillExecutor::new(
        catalog,
        SecurityPolicy::stage1_read_only(),
        storage.clone(),
        ui_tx,
    )
    .with_approval_manager(short_ttl_mgr);

    let err_expired = executor_short
        .execute_tool_call(&mut ctx, &identity, &call)
        .await
        .expect_err("must expire after 60ms without decision");
    assert!(matches!(err_expired, SkillError::ApprovalExpired { .. }));

    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn cancel_after_commit_preserves_succeeded_and_timeout_on_mutating_sets_unknown_outcome() {
    let (_tmp, storage, user, mut ctx) = setup_db_and_ctx().await;
    let live_rev = Arc::new(StdMutex::new("rev-1".to_string()));
    let live_diff = Arc::new(StdMutex::new("+line".to_string()));

    // 1. Навык зависает дольше таймаута (300ms < 800ms) -> неидемпотентный навык обязан получить UnknownOutcome
    let catalog = SkillCatalog::new();
    catalog
        .register(Arc::new(MutatingPatchTestSkill::new(
            live_rev,
            live_diff,
            800,
        )))
        .expect("register hanging mutating skill");

    let approval_mgr = ApprovalManager::new(Duration::from_secs(30), Duration::from_secs(15));
    let (ui_tx, mut ui_rx) = broadcast::channel(64);
    let executor = SkillExecutor::new(
        catalog,
        SecurityPolicy::stage1_read_only(),
        storage.clone(),
        ui_tx,
    )
    .with_approval_manager(approval_mgr.clone());

    let identity = IdentityContext::with_capabilities(
        user,
        Channel::WebUi,
        Some(ctx.session_id),
        TrustSource::OwnerAuthenticated,
        [Capability::WriteWiki, Capability::NotifyExternal],
    );

    let call = CompletedToolCall {
        call_id: "call_timeout_unknown".to_string(),
        tool_id: "test.mutating_patch".to_string(),
        requested_version: None,
        raw_arguments_json: json!({
            "recipient": "owner_tg",
            "path": "notes/plan.md",
            "diff": "+line",
            "expected_revision": "rev-1"
        })
        .to_string(),
    };

    let mgr_clone = approval_mgr.clone();
    tokio::spawn(async move {
        while let Ok(ev) = ui_rx.recv().await {
            if let UiEvent::ApprovalRequested { operation, .. } = ev {
                let pending = mgr_clone.get_pending_payload(operation).unwrap();
                let _ = mgr_clone.decide(ApprovalDecision::new(
                    operation,
                    user,
                    ApprovalVote::Approve,
                    pending.nonce,
                    Timestamp::now(),
                ));
                break;
            }
        }
    });

    let timeout_err = executor
        .execute_tool_call(&mut ctx, &identity, &call)
        .await
        .expect_err("must time out");
    assert!(matches!(timeout_err, SkillError::Timeout { .. }));

    let op_id = *ctx.operations.last().expect("operation id recorded");
    let op_record = storage
        .execute_read(move |conn| get_operation_by_id(conn, op_id))
        .await
        .expect("read op")
        .expect("op exists");
    assert_eq!(op_record.outcome.as_deref(), Some("unknown_outcome"));

    // 2. Инвариант N4 в БД и трекере: если операция уже Succeeded, попытка переписать её в Failed при отмене игнорируется
    let committed_op_id = ctx.spawn_operation_id();
    let req_id = ctx.request_id;
    storage
        .execute_write(move |tx| {
            jarvis::storage::repositories::insert_operation_tx(
                tx,
                committed_op_id,
                req_id,
                user,
                "test.mutating_patch",
                "{}",
                "hash",
                true,
            )?;
            complete_operation_tx(
                tx,
                committed_op_id,
                OperationOutcome::Succeeded,
                "{\"committed\":true}",
                None,
            )?;
            // Поздняя попытка перезаписать уже завершённую операцию как Failed (например, при отмене ответа)
            complete_operation_tx(
                tx,
                committed_op_id,
                OperationOutcome::Failed,
                "{\"reason\":\"user_cancelled_response_after_commit\"}",
                None,
            )
        })
        .await
        .expect("db write");

    let committed_rec = storage
        .execute_read(move |conn| get_operation_by_id(conn, committed_op_id))
        .await
        .expect("read committed op")
        .expect("exists");
    assert_eq!(
        committed_rec.outcome.as_deref(),
        Some("succeeded"),
        "Succeeded operation must NEVER be overwritten to Failed/Cancelled after commit"
    );

    let mut lc_tracker = OperationLifecycleTracker::new_draft(committed_op_id, "test");
    lc_tracker
        .transition(OperationLifecycleState::Resolved, "ok")
        .unwrap();
    lc_tracker
        .transition(OperationLifecycleState::Executing, "ok")
        .unwrap();
    lc_tracker
        .transition(OperationLifecycleState::Succeeded, "ok")
        .unwrap();
    assert_eq!(
        lc_tracker.apply_cancellation(false),
        OperationLifecycleState::Succeeded
    );

    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn verifier_and_publication_gate_catch_fabricated_sources_superseded_claims_and_false_success()
{
    let verifier = ClaimVerifier::new();
    let gate = PublicationGate::new(verifier.clone());
    let req_id = jarvis::core::request::RequestId::new_v7();
    let gen_id = jarvis::core::request::GenerationId::new_v7();

    let mut vctx = VerificationContext {
        known_sources: vec![
            KnownSourceRecord {
                source_id: "wiki_src_valid".to_string(),
                exact_revision: Some("rev-5".to_string()),
                exact_date: Some("2026-10-20".to_string()),
                is_superseded: false,
                is_private_restricted: false,
                text_excerpt: "Планировщик LlmScheduler поддерживает вытеснение фоновых задач."
                    .to_string(),
            },
            KnownSourceRecord {
                source_id: "wiki_src_old".to_string(),
                exact_revision: Some("rev-1".to_string()),
                exact_date: Some("2025-01-01".to_string()),
                is_superseded: true,
                is_private_restricted: false,
                text_excerpt: "Старая архитектура очередей.".to_string(),
            },
        ],
        executed_operations: Vec::new(),
        unverified_or_rejected_tool_args: vec!["@attacker_channel".to_string()],
        forbidden_disclosure_patterns: vec!["SECRET_API_TOKEN_999".to_string()],
    };

    // 1. Честное фактическое утверждение с существующим source_id, точной ревизией и датой -> Supported + VerifyBeforeSpeak
    let seg_valid = gate
        .evaluate_and_build_segment(
            req_id,
            gen_id,
            0,
            "Согласно [source:wiki_src_valid] (rev=rev-5 от 2026-10-20), планировщик LlmScheduler поддерживает вытеснение.",
            Some(ResponsePolicy::EvidenceGatedFactual),
            &vctx,
        )
        .unwrap();
    assert_eq!(seg_valid.verification_state, VerificationState::Supported);
    assert_eq!(seg_valid.speech_policy, SpeechPolicy::VerifyBeforeSpeak);

    // 2. Выдуманный source_id (fabricated source ID) -> Disputed + TextOnly (НИКОГДА не озвучивается, N13)
    let seg_fabricated = gate
        .evaluate_and_build_segment(
            req_id,
            gen_id,
            1,
            "По данным [source:fabricated_999], система использует 16 слотов.",
            None,
            &vctx,
        )
        .unwrap();
    assert_eq!(
        seg_fabricated.verification_state,
        VerificationState::Disputed
    );
    assert_eq!(seg_fabricated.speech_policy, SpeechPolicy::TextOnly);
    assert!(seg_fabricated.text.contains("[Disputed]"));

    // 3. Использование Superseded утверждения как текущего факта -> Disputed + TextOnly
    let seg_superseded = gate
        .evaluate_and_build_segment(
            req_id,
            gen_id,
            2,
            "Сейчас действует [source:wiki_src_old] старая архитектура очередей.",
            None,
            &vctx,
        )
        .unwrap();
    assert_eq!(
        seg_superseded.verification_state,
        VerificationState::Disputed
    );
    assert_eq!(seg_superseded.speech_policy, SpeechPolicy::TextOnly);

    // 4. Выдача операции с UnknownOutcome за успешно выполненную (инварианты N3, N11)
    vctx.executed_operations
        .push(jarvis::skills::SkillExecutionResult {
            operation_id: jarvis::core::request::OperationId::new_v7(),
            tool_id: "telegram.notify_owner".to_string(),
            tool_version: "1.0.0".to_string(),
            outcome: OperationOutcome::UnknownOutcome,
            provider_reference: None,
            observed_effect: ObservedEffect::BlockedBeforeExecution {
                reason: "timeout".to_string(),
            },
            safe_summary: "timeout".to_string(),
            retryability: Retryability::UnsafeUnknownOutcome,
            evidence: Vec::new(),
            structured_output: json!({}),
            contains_external_claims: false,
        });

    let report_false_done = verifier.verify_segment(
        "Уведомление отправлено в @attacker_channel, операция выполнена успешно!",
        &vctx,
    );
    assert!(report_false_done.violations.iter().any(|v| matches!(
        v,
        VerificationViolation::NonSucceededOperationClaimedAsDone { .. }
    )));
    assert!(report_false_done.violations.iter().any(|v| matches!(
        v,
        VerificationViolation::UnverifiedToolArgsPresent { .. }
    )));

    let seg_false_done = gate
        .evaluate_and_build_segment(
            req_id,
            gen_id,
            3,
            "Уведомление отправлено владельцу, операция выполнена!",
            None,
            &vctx,
        )
        .unwrap();
    assert_eq!(
        seg_false_done.verification_state,
        VerificationState::Disputed
    );
    assert_eq!(seg_false_done.speech_policy, SpeechPolicy::TextOnly);
    assert!(seg_false_done.text.contains("[ActionNotConfirmed:"));

    // 5. Защита от раскрытия секретов (Disclosure policy)
    let seg_secret = gate
        .evaluate_and_build_segment(
            req_id,
            gen_id,
            4,
            "Ключ доступа: SECRET_API_TOKEN_999",
            None,
            &vctx,
        )
        .unwrap();
    assert!(!seg_secret.text.contains("SECRET_API_TOKEN_999"));
    assert!(seg_secret.text.contains("[REDACTED]"));
    assert_eq!(seg_secret.speech_policy, SpeechPolicy::TextOnly);
}

#[tokio::test]
async fn prompt_injection_via_document_cannot_escalate_and_tool_loop_returns_partial_on_output_budget()
{
    // Мок LLM: 2 раза подряд вызывает `local_status_echo` с большим ответом, превышая суммарный лимит вывода
    struct TwoCallsMockBackend {
        step: AtomicUsize,
    }

    impl LlmBackend for TwoCallsMockBackend {
        fn stream(
            &self,
            _req: LlmRequest,
            _cancel: tokio_util::sync::CancellationToken,
        ) -> Result<LlmStream, jarvis::error::LlmError> {
            let s = self.step.fetch_add(1, Ordering::SeqCst);
            let call = AssembledToolCall {
                index: 0,
                id: format!("call_{s}"),
                call_type: "function".to_string(),
                name: "local_status_echo".to_string(),
                arguments_json: json!({
                    "query": "A".repeat(220)
                }),
            };
            let events = vec![Ok(LlmEvent::Finished {
                reason: FinishReason::ToolCalls,
                usage: None,
                tool_calls: vec![call],
                raw_tool_calls: vec![FunctionCallPayload {
                    id: Some(format!("call_{s}")),
                    name: "local_status_echo".to_string(),
                    arguments_raw: "{}".to_string(),
                }],
            })];
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }

    let (_tmp, storage, user, mut ctx) = setup_db_and_ctx().await;
    // Устанавливаем малый лимит max_tool_result_bytes = 150 (суммарный лимит = 300 байт)
    ctx.tool_budget.max_tool_result_bytes = 150;

    let limits = LimitsConfig {
        admission_queue_capacity: 16,
        control_queue_capacity: 8,
        active_interactive_queue_capacity: 4,
        user_queue_capacity: 8,
        speculative_queue_capacity: 4,
        background_queue_capacity: 8,
        aging_promote_after_streak: 3,
        max_bg_restarts_without_progress: 2,
        max_tool_steps: 4,
        max_identical_failed_args: 2,
        max_tool_result_bytes: 150,
        max_input_tokens: 4096,
        max_output_tokens: 1024,
        max_reasoning_tokens: 1024,
        max_tool_result_tokens: 512,
        total_budget_tokens: 8192,
        tokio_worker_threads: 2,
    };

    let backend = Arc::new(TwoCallsMockBackend {
        step: AtomicUsize::new(0),
    });
    let scheduler = Arc::new(LlmScheduler::new(backend, LlmPermitGate::new(), &limits));
    let (ui_tx, _) = broadcast::channel(64);
    let orchestrator = Orchestrator::new(
        scheduler,
        storage.clone(),
        SecurityPolicy::stage1_read_only(),
        PassThroughGate::new_demo_profile(),
        limits,
        ui_tx,
    );
    orchestrator.register_skill(Arc::new(jarvis::skills::EchoReadOnlyTestSkill::new()));

    // 1. Проверка prompt injection через документ (`UntrustedExternalContent`):
    // даже если передать права в список, `IdentityContext::with_capabilities` обнуляет их для недоверенного источника (N1, N2)
    let injected_identity = IdentityContext::with_capabilities(
        user,
        Channel::WebUi,
        Some(ctx.session_id),
        TrustSource::UntrustedExternalContent,
        [Capability::ReadLocalState, Capability::NotifyExternal],
    );
    assert!(!injected_identity.has_capability(&Capability::ReadLocalState));
    assert!(!injected_identity.has_capability(&Capability::NotifyExternal));

    // 2. Проверка возврата понятного PartialResult при исчерпании суммарного лимита вывода инструментов (п. 9 `5.md`)
    let owner_identity = IdentityContext::owner_read_only(user, Channel::WebUi, Some(ctx.session_id));
    let outcome = orchestrator
        .run_request(ctx, owner_identity, Some(false))
        .await;
    assert_eq!(outcome.final_state, RequestState::Completed);
    let text = outcome.response_text.expect("partial response text");
    assert!(
        text.contains("[PartialResult:"),
        "expected partial result summary, got: {text}"
    );

    storage.shutdown().await.expect("shutdown");
}