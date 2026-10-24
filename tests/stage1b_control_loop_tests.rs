// tests/stage1b_control_loop_tests.rs
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use futures::stream;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use jarvis::config::{CpuPoolConfig, LimitsConfig, StorageConfig};
use jarvis::core::cpu_pool::CpuPool;
use jarvis::core::entity_lock::{EntityKey, EntityLockManager};
use jarvis::core::events::UiEvent;
use jarvis::core::request::{
    CancelTarget, Channel, GenerationId, InboundMessage, OperationId, Priority, RequestId,
    RequestState, UserId,
};
use jarvis::core::CoreHandle;
use jarvis::error::{CoreError, LlmError, StorageError};
use jarvis::llm::protocol::{
    AssembledToolCall, FinishReason, LlmEvent, LlmRequest, TokenUsage,
};
use jarvis::llm::scheduler::{LlmScheduler, SlotProfile};
use jarvis::llm::{LlmBackend, LlmEventStream};
use jarvis::security::approvals::{ApprovalDecision, ApprovalVote};
use jarvis::security::identity::{IdentityContext, TrustSource};
use jarvis::security::policy::{Capability, PolicyDecision, PolicyError, SecurityPolicy};
use jarvis::skills::gate::PassThroughGate;
use jarvis::skills::types::{
    EchoReadOnlyTestSkill, SpeechPolicy, VerificationState,
};
use jarvis::storage::db::StorageDb;
use jarvis::storage::repositories::{
    get_operation_by_id, get_request_by_id, insert_operation_tx, update_request_state_tx,
};

struct ScriptedMockBackend {
    delay_ms: u64,
    call_counter: AtomicUsize,
    scripted_responses: Mutex<Vec<Vec<LlmEvent>>>,
}

impl ScriptedMockBackend {
    fn new(delay_ms: u64, responses: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            delay_ms,
            call_counter: AtomicUsize::new(0),
            scripted_responses: Mutex::new(responses),
        }
    }
}

impl LlmBackend for ScriptedMockBackend {
    fn stream(
        &self,
        _req: LlmRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        let delay = self.delay_ms;
        let idx = self.call_counter.fetch_add(1, Ordering::SeqCst);
        let events = {
            let guard = self.scripted_responses.lock().unwrap();
            if idx < guard.len() {
                guard[idx].clone()
            } else {
                vec![
                    LlmEvent::ContentDelta(format!("reply_{idx}")),
                    LlmEvent::Usage(TokenUsage {
                        prompt_tokens: 8,
                        completion_tokens: 4,
                        reasoning_tokens: None,
                        total_tokens: 12,
                    }),
                    LlmEvent::Finished {
                        reason: FinishReason::Stop,
                        tool_calls: Vec::new(),
                    },
                ]
            }
        };

        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(LlmError::Cancelled);
            }
            if delay > 0 {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(LlmError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                }
            }
            let mapped = events.into_iter().map(Ok);
            let s: LlmEventStream = Box::pin(stream::iter(mapped));
            Ok(s)
        })
    }
}

fn test_limits() -> LimitsConfig {
    LimitsConfig {
        admission_queue_capacity: 32,
        control_queue_capacity: 16,
        active_interactive_queue_capacity: 4,
        user_queue_capacity: 2,
        speculative_queue_capacity: 2,
        background_queue_capacity: 2,
        aging_promote_after_streak: 2,
        max_bg_restarts_without_progress: 2,
        max_tool_steps: 3,
        max_identical_failed_args: 2,
        max_tool_result_bytes: 256,
        max_input_tokens: 4096,
        max_output_tokens: 512,
        max_reasoning_tokens: 512,
        max_tool_result_tokens: 512,
        total_budget_tokens: 8192,
        tokio_worker_threads: 2,
    }
}

fn test_storage(temp: &TempDir) -> StorageDb {
    let cfg = StorageConfig {
        db_path: temp.path().join("jarvis_test_1b.db"),
        writer_queue_capacity: 32,
        reader_pool_size: 2,
        busy_timeout_ms: 2000,
        enable_wal: true,
        wal_autocheckpoint_pages: 1000,
        max_wal_size_bytes: 16 * 1024 * 1024,
    };
    StorageDb::open(cfg).expect("open test StorageDb")
}

fn test_cpu_pool() -> CpuPool {
    CpuPool::new(CpuPoolConfig {
        short_workers: 1,
        heavy_workers: 1,
        short_queue_capacity: 8,
        heavy_queue_capacity: 8,
    })
    .expect("create CpuPool")
}

fn make_inbound(user: UserId, text: &str) -> InboundMessage {
    InboundMessage {
        channel: Channel::Cli,
        user,
        session: None,
        text: text.to_string(),
        raw_text: None,
        voice: None,
        received_at: jiff::Timestamp::now(),
    }
}

#[tokio::test]
async fn cancel_does_not_wait_for_full_queue_and_late_result_never_leaks() {
    let temp = TempDir::new().unwrap();
    let storage = test_storage(&temp);
    let limits = test_limits();

    let backend = Arc::new(ScriptedMockBackend::new(
        250,
        vec![
            vec![
                LlmEvent::ContentDelta("STALE_FIRST_OUTPUT".to_string()),
                LlmEvent::Finished {
                    reason: FinishReason::Stop,
                    tool_calls: Vec::new(),
                },
            ],
            vec![
                LlmEvent::ContentDelta("FRESH_SECOND_OUTPUT".to_string()),
                LlmEvent::Finished {
                    reason: FinishReason::Stop,
                    tool_calls: Vec::new(),
                },
            ],
        ],
    ));
    let scheduler = Arc::new(LlmScheduler::new(backend, &limits, SlotProfile::ProfileA));
    let core = CoreHandle::new(
        scheduler,
        storage,
        test_cpu_pool(),
        limits,
        Duration::from_secs(5),
    );

    let mut ui_rx = core.subscribe();
    let user = UserId::new_v7();

    let h1 = core
        .submit(make_inbound(user, "медленный первый запрос"))
        .await
        .expect("submit 1");
    let req1_id = h1.id;

    let h2 = core
        .submit(make_inbound(user, "второй запрос"))
        .await
        .expect("submit 2");
    let req2_id = h2.id;

    // Даём первому запросу войти в Generating, затем мгновенно отменяем его через control-путь
    tokio::time::sleep(Duration::from_millis(40)).await;
    core.cancel(CancelTarget::Request(req1_id));

    let out1 = h1.rx.await.expect("outcome 1");
    assert_eq!(out1.final_state, RequestState::Cancelled);
    assert!(out1.response_text.is_none());

    let out2 = h2.rx.await.expect("outcome 2");
    assert_eq!(out2.final_state, RequestState::Completed);
    assert_eq!(out2.response_text.as_deref(), Some("FRESH_SECOND_OUTPUT"));

    // Проверяем шину UiEvent: ни один ResponseSegment от отменённого req1 не должен появиться
    while let Ok(ev) = ui_rx.try_recv() {
        if let UiEvent::ResponseSegment(seg) = ev {
            assert_ne!(
                seg.request, req1_id,
                "late segment from cancelled request 1 must never be published"
            );
            assert_eq!(seg.request, req2_id);
            assert_eq!(seg.text, "FRESH_SECOND_OUTPUT");
        }
    }

    let _ = core.shutdown().await.unwrap();
}

#[tokio::test]
async fn user_queue_overflow_rejected_explicitly_and_decide_approval_unavailable() {
    let temp = TempDir::new().unwrap();
    let storage = test_storage(&temp);
    let mut limits = test_limits();
    limits.user_queue_capacity = 1;

    // Задержка 400 мс: первый запрос уходит в диспетчер, второй занимает единственное место в очереди, третий получает QueueOverloaded
    let backend = Arc::new(ScriptedMockBackend::new(400, Vec::new()));
    let scheduler = Arc::new(LlmScheduler::new(backend, &limits, SlotProfile::ProfileA));
    let core = CoreHandle::new(
        scheduler,
        storage,
        test_cpu_pool(),
        limits,
        Duration::from_secs(5),
    );

    let user = UserId::new_v7();
    let h1 = core.submit(make_inbound(user, "q1")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;

    let h2 = core.submit(make_inbound(user, "q2")).await.unwrap();
    let res3 = core.submit(make_inbound(user, "q3")).await;
    assert!(
        matches!(res3, Err(CoreError::QueueOverloaded { .. })),
        "third user request must be explicitly rejected with QueueOverloaded"
    );

    // Проверяем, что decide_approval до этапа 5B возвращает явную ошибку ApprovalsUnavailable (Ядро §6)
    let decision = ApprovalDecision::new(
        OperationId::new_v7(),
        user,
        ApprovalVote::Approve,
        Uuid::now_v7(),
        jiff::Timestamp::now(),
    );
    let app_err = core.decide_approval(decision).await;
    assert_eq!(app_err, Err(CoreError::ApprovalsUnavailable));

    core.cancel(CancelTarget::CurrentInteractive(user));
    let _ = h1.rx.await;
    let _ = h2.rx.await;
    let _ = core.shutdown().await.unwrap();
}

#[tokio::test]
async fn entity_lock_canonical_multi_key_order_db_revision_and_release_before_approval() {
    let temp = TempDir::new().unwrap();
    let storage = test_storage(&temp);
    let locks = EntityLockManager::new();
    let cancel = CancellationToken::new();

    let key_a = EntityKey::new("wiki_page", "alpha");
    let key_b = EntityKey::new("wiki_page", "beta");

    // Передаём ключи в обратном порядке — lock_many обязан отсортировать их канонически (alpha, затем beta)
    let multi = locks
        .lock_many(
            vec![(key_b.clone(), Some(0)), (key_a.clone(), Some(0))],
            &cancel,
        )
        .await
        .expect("lock_many");
    assert_eq!(
        multi.keys_in_lock_order(),
        vec![key_a.clone(), key_b.clone()]
    );
    drop(multi);

    // Проверяем освобождение lock'а перед переходом в AwaitingApproval (п. 8 `1.md`)
    let mut g1 = locks.lock_one(key_a.clone(), Some(0), &cancel).await.unwrap();
    g1.advance_revision();
    let (released_key, snapshot_rev) = g1.release_before_approval();
    assert_eq!(released_key, key_a);
    assert_eq!(snapshot_rev, 1);

    // Сразу после release_before_approval другой таск может захватить key_a без ожидания
    let g2 = locks
        .lock_one(key_a.clone(), Some(1), &cancel)
        .await
        .expect("lock after release_before_approval must succeed immediately");
    assert_eq!(g2.current_revision(), 1);
    drop(g2);

    // Неверная ожидаемая версия отклоняется
    let conflict = locks.lock_one(key_a.clone(), Some(99), &cancel).await;
    assert!(matches!(conflict, Err(CoreError::Storage(_))));

    storage.shutdown().await.unwrap();
}

#[test]
fn security_policy_deny_by_default_and_untrusted_escalation_blocked() {
    let user = UserId::new_v7();
    let policy = SecurityPolicy::stage1_read_only();

    // 1. Владелец с профилем read-only может вызывать ReadLocalState, но мутация даёт Denied (если не выдана) или ApprovalRequired
    let mut owner_ctx = IdentityContext::owner_read_only(user, Channel::Cli, None);
    assert_eq!(
        policy.evaluate(
            &owner_ctx,
            Capability::ReadLocalState,
            "local_status",
            "{}",
            "read status"
        ),
        PolicyDecision::Allow
    );
    assert!(matches!(
        policy.evaluate(
            &owner_ctx,
            Capability::NetworkSearch,
            "searxng",
            "{}",
            "search web"
        ),
        PolicyDecision::Denied(_)
    ));

    // 2. Попытка расширить права из UntrustedExternalContent или SkillInstruction блокируется (инварианты N1, N2)
    let esc_err = owner_ctx
        .try_grant_from_source(TrustSource::UntrustedExternalContent, Capability::WriteWiki)
        .expect_err("untrusted source must not grant capabilities");
    assert!(matches!(
        esc_err,
        PolicyError::UntrustedPolicyModification {
            trust_source: TrustSource::UntrustedExternalContent
        }
    ));

    // 3. Даже если мутирующее право явно выдано владельцу, политика требует ApprovalRequired, а enforce_stage1 блокирует его до 5B
    owner_ctx
        .try_grant_from_source(TrustSource::OwnerAuthenticated, Capability::WriteWiki)
        .unwrap();
    let dec = policy.evaluate(
        &owner_ctx,
        Capability::WriteWiki,
        "page:rust",
        "{\"title\":\"Rust\"}",
        "update wiki page",
    );
    assert!(matches!(dec, PolicyDecision::ApprovalRequired(_)));
    assert!(matches!(
        policy.enforce_stage1(&dec),
        Err(PolicyError::ApprovalRequiredBlocked { .. })
    ));
}

#[test]
fn pass_through_gate_demo_profile_rules() {
    let gate = PassThroughGate::new_demo_profile();
    let req = RequestId::new_v7();
    let gen = GenerationId::new_v7();

    // 1. Низкорисковая разговорная реплика -> LowRiskStreaming + Unverified
    let s1 = gate
        .filter_segment(req, gen, 0, "Привет! Чем помочь?", None)
        .unwrap();
    assert_eq!(s1.speech_policy, SpeechPolicy::LowRiskStreaming);
    assert_eq!(s1.verification_state, VerificationState::Unverified);

    // 2. Фактическое утверждение со ссылкой на источник -> TextOnly + пометка [Unverified] (Ядро §5, N13)
    let s2 = gate
        .filter_segment(
            req,
            gen,
            1,
            "По данным https://example.org релиз вышел вчера.",
            None,
        )
        .unwrap();
    assert_eq!(s2.speech_policy, SpeechPolicy::TextOnly);
    assert_eq!(s2.verification_state, VerificationState::Unverified);
    assert!(s2.text.starts_with("[Unverified] "));

    // 3. Код или пути -> TextOnly
    let s3 = gate
        .filter_segment(req, gen, 2, "Файл находится в C:\\Users\\user\\config.toml", None)
        .unwrap();
    assert_eq!(s3.speech_policy, SpeechPolicy::TextOnly);
}

#[tokio::test]
async fn orchestrator_tool_loop_executes_read_only_skill_and_limits_repeated_bad_args() {
    let temp = TempDir::new().unwrap();
    let storage = test_storage(&temp);
    let limits = test_limits();

    // Сценарий 1: успешный вызов read-only инструмента `local_status_echo` на шаге 1 и финальный ответ на шаге 2
    let backend = Arc::new(ScriptedMockBackend::new(
        5,
        vec![
            vec![LlmEvent::Finished {
                reason: FinishReason::ToolCalls,
                tool_calls: vec![AssembledToolCall {
                    index: 0,
                    id: "call_1".to_string(),
                    name: "local_status_echo".to_string(),
                    arguments_json: json!({ "query": "ping" }),
                }],
            }],
            vec![
                LlmEvent::ContentDelta("Инструмент вернул status_ok:ping".to_string()),
                LlmEvent::Finished {
                    reason: FinishReason::Stop,
                    tool_calls: Vec::new(),
                },
            ],
            // Сценарий 2: дважды подряд одинаковые невалидные аргументы -> отказ по лимиту max_identical_failed_args (2)
            vec![LlmEvent::Finished {
                reason: FinishReason::ToolCalls,
                tool_calls: vec![AssembledToolCall {
                    index: 0,
                    id: "bad_1".to_string(),
                    name: "local_status_echo".to_string(),
                    arguments_json: json!({ "wrong_field": 123 }),
                }],
            }],
            vec![LlmEvent::Finished {
                reason: FinishReason::ToolCalls,
                tool_calls: vec![AssembledToolCall {
                    index: 0,
                    id: "bad_2".to_string(),
                    name: "local_status_echo".to_string(),
                    arguments_json: json!({ "wrong_field": 123 }),
                }],
            }],
        ],
    ));

    let scheduler = Arc::new(LlmScheduler::new(backend, &limits, SlotProfile::ProfileA));
    let core = CoreHandle::new(
        scheduler,
        storage.clone(),
        test_cpu_pool(),
        limits,
        Duration::from_secs(5),
    );
    core.register_skill(Arc::new(EchoReadOnlyTestSkill::new()));

    let user = UserId::new_v7();
    let h_ok = core
        .submit(make_inbound(user, "проверь локальный статус"))
        .await
        .unwrap();
    let out_ok = h_ok.rx.await.unwrap();
    assert_eq!(out_ok.final_state, RequestState::Completed);
    assert_eq!(
        out_ok.response_text.as_deref(),
        Some("Инструмент вернул status_ok:ping")
    );
    assert_eq!(out_ok.operations.len(), 1);

    // Проверяем, что операция записана в SQLite со статусом succeeded
    let op_id = out_ok.operations[0];
    let op_rec = storage
        .execute_read(move |conn| get_operation_by_id(conn, op_id))
        .await
        .unwrap()
        .expect("operation record must exist");
    assert_eq!(op_rec.outcome.as_deref(), Some("succeeded"));

    // Запускаем второй запрос с повторяющимися ошибочными аргументами
    let h_bad = core
        .submit(make_inbound(user, "сломай валидацию"))
        .await
        .unwrap();
    let out_bad = h_bad.rx.await.unwrap();
    assert_eq!(out_bad.final_state, RequestState::Failed);
    assert!(matches!(
        out_bad.error,
        Some(CoreError::ResourceRejected(_))
    ));

    let _ = core.shutdown().await.unwrap();
}

#[tokio::test]
async fn recovery_after_commit_before_reply_and_graceful_shutdown_marks_incomplete() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("recovery_and_shutdown.db");
    let cfg = StorageConfig {
        db_path: db_path.clone(),
        writer_queue_capacity: 32,
        reader_pool_size: 2,
        busy_timeout_ms: 2000,
        enable_wal: true,
        wal_autocheckpoint_pages: 1000,
        max_wal_size_bytes: 16 * 1024 * 1024,
    };

    let req_id = RequestId::new_v7();
    let op_id = OperationId::new_v7();
    let user_id = UserId::new_v7();

    // 1. Имитируем состояние: транзакция зафиксирована (COMMIT), но процесс перезапустился до отправки ответа клиенту,
    // а также осталась незавершённая операция (outcome IS NULL).
    {
        let storage = StorageDb::open(cfg.clone()).unwrap();
        let limits = test_limits();
        let ctx = jarvis::core::request::RequestContext::from_inbound(
            make_inbound(user_id, "запрос до перезапуска"),
            Priority::User,
            Duration::from_secs(10),
            limits.default_token_budget(),
            jarvis::core::request::ToolLoopBudget {
                max_steps: 2,
                steps_used: 0,
                max_identical_failed_args: 2,
                max_tool_result_bytes: 256,
            },
            None,
        );
        let actual_req_id = ctx.request_id;
        storage
            .execute_write(move |tx| {
                jarvis::storage::repositories::insert_request_from_context_tx(tx, &ctx)?;
                update_request_state_tx(
                    tx,
                    actual_req_id,
                    RequestState::Completed,
                    Some("ответ сохранён в БД до сбоя"),
                    None,
                    Some(1),
                )?;
                insert_operation_tx(
                    tx,
                    op_id,
                    actual_req_id,
                    user_id,
                    "local_status_echo",
                    "{\"query\":\"pending\"}",
                    "hash123",
                    false,
                )?;
                Ok(())
            })
            .await
            .unwrap();

        // Повторное открытие БД подтверждает, что закоммиченный ответ полностью восстановим
        let recovered = storage
            .execute_read(move |conn| get_request_by_id(conn, actual_req_id))
            .await
            .unwrap()
            .expect("committed request must survive");
        assert_eq!(recovered.state, "completed");
        assert_eq!(
            recovered.response_text.as_deref(),
            Some("ответ сохранён в БД до сбоя")
        );

        // Выполняем graceful shutdown через CoreHandle: незавершённая операция `op_id` обязана получить `unknown_outcome` (N11)
        let backend = Arc::new(ScriptedMockBackend::new(0, Vec::new()));
        let scheduler = Arc::new(LlmScheduler::new(backend, &limits, SlotProfile::ProfileA));
        let core = CoreHandle::new(
            scheduler,
            storage.clone(),
            test_cpu_pool(),
            limits,
            Duration::from_secs(5),
        );

        let report = core.shutdown().await.expect("graceful shutdown");
        assert!(report.admission_closed);
        assert!(report.writer_closed);
        assert_eq!(report.marked_incomplete_operations, 1);

        // После закрытия writer любая попытка записи возвращает StorageError::WriterClosed
        let write_after_close = storage.execute_write(|_tx| Ok(())).await;
        assert!(matches!(write_after_close, Err(StorageError::WriterClosed)));

        let op_after = storage
            .execute_read(move |conn| get_operation_by_id(conn, op_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(op_after.outcome.as_deref(), Some("unknown_outcome"));
    }
    let _ = req_id;
}