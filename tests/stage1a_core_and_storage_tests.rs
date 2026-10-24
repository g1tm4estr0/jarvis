// tests/stage1a_core_and_storage_tests.rs
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::stream;
use jarvis::config::{CpuPoolConfig, LimitsConfig, StorageConfig, TokenBudget};
use jarvis::core::cpu_pool::{CpuPool, CpuTaskClass};
use jarvis::core::priority_queue::{EnqueueOutcome, PrioritySchedulerQueue, QueueCapacities};
use jarvis::core::request::{
    CancelTarget, Channel, InboundMessage, JobId, OperationOutcome, Priority, RequestContext,
    RequestId, RequestState, ToolLoopBudget, UserId,
};
use jarvis::error::{CoreError, LlmError, StorageError};
use jarvis::llm::protocol::{FinishReason, LlmEvent, LlmRequest};
use jarvis::llm::scheduler::{LlmScheduler, SlotProfile};
use jarvis::llm::{LlmBackend, LlmEventStream};
use jarvis::storage::db::StorageDb;
use jarvis::storage::migrations::{apply_migrations, check_fts5_enabled};
use jarvis::storage::outbox::{
    enqueue_outbox_tx, fetch_ready_outbox, mark_outbox_published_tx, mark_outbox_retry_tx,
};
use jarvis::storage::repositories::{
    complete_operation_tx, get_durable_job_stub, get_operation_by_id, get_request_by_id,
    insert_operation_tx, insert_request_from_context_tx, list_operation_events,
    update_request_state_tx, upsert_durable_job_stub_tx,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn sample_limits() -> LimitsConfig {
    LimitsConfig {
        admission_queue_capacity: 16,
        control_queue_capacity: 8,
        active_interactive_queue_capacity: 4,
        user_queue_capacity: 4,
        speculative_queue_capacity: 2,
        background_queue_capacity: 2,
        aging_promote_after_streak: 3,
        max_bg_restarts_without_progress: 2,
        max_tool_steps: 4,
        max_identical_failed_args: 2,
        max_tool_result_bytes: 16384,
        max_input_tokens: 4096,
        max_output_tokens: 2048,
        max_reasoning_tokens: 1536,
        max_tool_result_tokens: 512,
        total_budget_tokens: 8192,
        tokio_worker_threads: 4,
    }
}

#[test]
fn request_state_machine_and_distinct_operation_ids() {
    let limits = sample_limits();
    let msg = InboundMessage {
        channel: Channel::Cli,
        user: UserId::new_v7(),
        session: None,
        text: "Привет, Джарвис".to_string(),
        raw_text: None,
        voice: None,
        received_at: jiff::Timestamp::now(),
    };

    let mut ctx = RequestContext::from_inbound(
        msg,
        Priority::ActiveInteractive,
        Duration::from_secs(30),
        limits.default_token_budget(),
        ToolLoopBudget::from_limits(&limits),
        None,
    );

    let op_id = ctx.spawn_operation_id();
    assert_ne!(op_id.as_uuid(), ctx.request_id.as_uuid());

    assert_eq!(ctx.state, RequestState::Received);
    assert!(ctx.transition_to(RequestState::Queued).unwrap());
    assert!(ctx.transition_to(RequestState::Preparing).unwrap());
    assert!(ctx.transition_to(RequestState::WaitingForLlm).unwrap());
    assert!(ctx.transition_to(RequestState::Generating).unwrap());
    assert!(ctx.transition_to(RequestState::WaitingForTool).unwrap());
    assert!(ctx.transition_to(RequestState::WaitingForLlm).unwrap());
    assert!(ctx.transition_to(RequestState::Generating).unwrap());
    assert!(ctx.transition_to(RequestState::Verifying).unwrap());
    assert!(ctx.transition_to(RequestState::Responding).unwrap());
    assert!(ctx.transition_to(RequestState::Completed).unwrap());

    // Повторный терминальный переход безопасен и сохраняет первое терминальное состояние:
    let changed = ctx.transition_to(RequestState::Cancelled).unwrap();
    assert!(!changed);
    assert_eq!(ctx.state, RequestState::Completed);

    // Переход из терминального в нетерминальное запрещён:
    assert!(matches!(
        ctx.transition_to(RequestState::Generating),
        Err(CoreError::InvalidStateTransition { .. })
    ));
}

#[test]
fn priority_queue_overflow_coalescing_cancel_and_aging_fairness() {
    let caps = QueueCapacities {
        control: 2,
        active_interactive: 2,
        user: 4,
        speculative: 2,
        background: 2,
    };
    let mut q = PrioritySchedulerQueue::<&'static str>::new(caps, 2);
    let user = UserId::new_v7();

    // 1. User overflow -> явная ошибка без потери
    for _ in 0..4 {
        assert_eq!(
            q.enqueue(
                RequestId::new_v7(),
                user,
                None,
                Priority::User,
                None,
                CancellationToken::new(),
                "u"
            )
            .unwrap(),
            EnqueueOutcome::Enqueued
        );
    }
    assert!(matches!(
        q.enqueue(
            RequestId::new_v7(),
            user,
            None,
            Priority::User,
            None,
            CancellationToken::new(),
            "u_overflow"
        ),
        Err(CoreError::QueueOverloaded { .. })
    ));

    // Очистим очередь для проверки Speculative coalescing и Background deferred retry:
    q.cancel(CancelTarget::CurrentInteractive(user));
    assert_eq!(q.total_len(), 0);

    // 2. Speculative coalescing по ключу
    let out1 = q
        .enqueue(
            RequestId::new_v7(),
            user,
            None,
            Priority::Speculative,
            Some("wake_prefetch".to_string()),
            CancellationToken::new(),
            "spec_v1",
        )
        .unwrap();
    assert_eq!(out1, EnqueueOutcome::Enqueued);

    let out2 = q
        .enqueue(
            RequestId::new_v7(),
            user,
            None,
            Priority::Speculative,
            Some("wake_prefetch".to_string()),
            CancellationToken::new(),
            "spec_v2",
        )
        .unwrap();
    assert_eq!(out2, EnqueueOutcome::Coalesced { replaced: "spec_v1" });
    assert_eq!(q.pop_next().unwrap().payload, "spec_v2");

    // 3. Background overflow -> DeferredRetry
    q.enqueue(
        RequestId::new_v7(),
        user,
        None,
        Priority::Background,
        None,
        CancellationToken::new(),
        "bg1",
    )
    .unwrap();
    q.enqueue(
        RequestId::new_v7(),
        user,
        None,
        Priority::Background,
        None,
        CancellationToken::new(),
        "bg2",
    )
    .unwrap();
    let bg_over = q
        .enqueue(
            RequestId::new_v7(),
            user,
            None,
            Priority::Background,
            None,
            CancellationToken::new(),
            "bg3",
        )
        .unwrap();
    assert!(matches!(bg_over, EnqueueOutcome::DeferredRetry { .. }));

    // 4. Fairness / Aging: при серии обычных User-запросов (streak = 2) Background не голодает,
    // но ActiveInteractive всегда идёт первым без задержки.
    for label in ["u1", "u2", "u3"] {
        q.enqueue(
            RequestId::new_v7(),
            user,
            None,
            Priority::User,
            None,
            CancellationToken::new(),
            label,
        )
        .unwrap();
    }
    q.enqueue(
        RequestId::new_v7(),
        user,
        None,
        Priority::ActiveInteractive,
        None,
        CancellationToken::new(),
        "active1",
    )
    .unwrap();

    // Сначала ActiveInteractive (streak=1), затем u1 (streak=2), затем по aging продвигается bg1!
    assert_eq!(q.pop_next().unwrap().payload, "active1");
    assert_eq!(q.pop_next().unwrap().payload, "u1");
    assert_eq!(q.pop_next().unwrap().payload, "bg1");
    assert_eq!(q.pop_next().unwrap().payload, "u2");
}

struct ActiveStreamGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for ActiveStreamGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

struct MockControlledBackend {
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
    step_delay: Duration,
}

impl LlmBackend for MockControlledBackend {
    fn stream(
        &self,
        _req: LlmRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        let active = Arc::clone(&self.active);
        let max_active = Arc::clone(&self.max_active);
        let delay = self.step_delay;

        Box::pin(async move {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_active.fetch_max(cur, Ordering::SeqCst);
            let guard = ActiveStreamGuard { active };

            let s = stream::unfold(
                (0u32, guard, cancel),
                move |(step, guard, cancel)| async move {
                    if step == 0 {
                        tokio::select! {
                            _ = cancel.cancelled() => {
                                Some((Err(LlmError::Cancelled), (2, guard, cancel)))
                            }
                            _ = tokio::time::sleep(delay) => {
                                Some((
                                    Ok(LlmEvent::ContentDelta("ответ".to_string())),
                                    (1, guard, cancel),
                                ))
                            }
                        }
                    } else if step == 1 {
                        Some((
                            Ok(LlmEvent::Finished {
                                reason: FinishReason::Stop,
                                tool_calls: Vec::new(),
                            }),
                            (2, guard, cancel),
                        ))
                    } else {
                        None
                    }
                },
            );

            Ok(Box::pin(s) as LlmEventStream)
        })
    }
}

#[tokio::test]
async fn llm_scheduler_single_active_preemption_and_restart_guard() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(MockControlledBackend {
        active: Arc::clone(&active),
        max_active: Arc::clone(&max_active),
        step_delay: Duration::from_millis(120),
    });

    let limits = sample_limits();
    let scheduler = Arc::new(LlmScheduler::new(backend, &limits, SlotProfile::ProfileB));
    assert_eq!(scheduler.select_slot_for(Priority::ActiveInteractive), 0);
    assert_eq!(scheduler.select_slot_for(Priority::Background), 1);

    let user = UserId::new_v7();

    // Запускаем фоновый шаг Wiki (120 мс), а через 20 мс отправляем ActiveInteractive запрос.
    // Фоновый шаг должен быть вытеснен (Cancelled), а параллелизм никогда не превысит 1.
    let sched_bg = Arc::clone(&scheduler);
    let bg_handle = tokio::spawn(async move {
        sched_bg
            .execute_scheduled(
                RequestId::new_v7(),
                user,
                Priority::Background,
                None,
                0,
                LlmRequest::new_simple_user("wiki step", Some(false)),
                CancellationToken::new(),
                |_| {},
            )
            .await
    });

    tokio::time::sleep(Duration::from_millis(20)).await;

    let fg_res = scheduler
        .execute_scheduled(
            RequestId::new_v7(),
            user,
            Priority::ActiveInteractive,
            None,
            0,
            LlmRequest::new_simple_user("срочный вопрос", Some(false)),
            CancellationToken::new(),
            |_| {},
        )
        .await;

    assert!(fg_res.is_ok());
    let bg_res = bg_handle.await.unwrap();
    assert_eq!(bg_res, Err(CoreError::Cancelled));
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    assert!(scheduler.stats().preempted_background_steps >= 1);

    // Проверка защиты от бесконечного cancel/restart без прогресса (max_bg_restarts = 2):
    let err_no_progress = scheduler
        .execute_scheduled(
            RequestId::new_v7(),
            user,
            Priority::Background,
            None,
            2,
            LlmRequest::new_simple_user("wiki retry", Some(false)),
            CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(
        err_no_progress,
        Err(CoreError::MaxRestartsExceeded { max_restarts: 2 })
    );
}

#[tokio::test]
async fn cpu_pool_cooperative_and_uninterruptible_cancellation() {
    let pool = CpuPool::new(CpuPoolConfig {
        short_workers: 1,
        heavy_workers: 1,
        short_queue_capacity: 4,
        heavy_queue_capacity: 4,
    })
    .unwrap();

    // 1. Кооперативная отмена
    let cancel_coop = CancellationToken::new();
    let cancel_trigger = cancel_coop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(15)).await;
        cancel_trigger.cancel();
    });

    let coop_res = pool
        .run_cooperative(CpuTaskClass::Short, cancel_coop, |tok| {
            for _ in 0..20 {
                if tok.is_cancelled() {
                    return Err(CoreError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(42)
        })
        .await;
    assert_eq!(coop_res, Err(CoreError::Cancelled));

    // 2. Непрерываемый native inference: вызывающий получает Cancelled сразу,
    // но worker остаётся занятым до возврата нативного кода и не публикует запоздалый результат.
    let cancel_native = CancellationToken::new();
    let cancel_native_trigger = cancel_native.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(15)).await;
        cancel_native_trigger.cancel();
    });

    let native_res = pool
        .run_uninterruptible_native(CpuTaskClass::Heavy, cancel_native, || {
            std::thread::sleep(Duration::from_millis(80));
            Ok("late_result")
        })
        .await;
    assert_eq!(native_res, Err(CoreError::Cancelled));
    assert_eq!(pool.active_workers(CpuTaskClass::Heavy), 1);

    tokio::time::sleep(Duration::from_millis(90)).await;
    assert_eq!(pool.active_workers(CpuTaskClass::Heavy), 0);
}

#[tokio::test]
async fn sqlite_writer_readers_migrations_fts5_and_outbox() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("jarvis_test.db");

    let cfg = StorageConfig {
        db_path: db_path.clone(),
        writer_queue_capacity: 16,
        reader_pool_size: 2,
        busy_timeout_ms: 3000,
        enable_wal: true,
        wal_autocheckpoint_pages: 100,
        max_wal_size_bytes: 1024 * 1024,
    };

    let db = StorageDb::open(cfg.clone()).unwrap();
    assert!(db.migration_report().fts5_enabled);

    let expected = std::fs::read_dir("migrations").unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map_or(false, |x| x == "sql"))
        .count();
    assert_eq!(db.migration_report().current_version, expected as u32);

    let limits = sample_limits();
    let user = UserId::new_v7();
    let inbound = InboundMessage {
        channel: Channel::Cli,
        user,
        session: None,
        text: "проверка записи в SQLite".to_string(),
        raw_text: None,
        voice: None,
        received_at: jiff::Timestamp::now(),
    };
    let mut req_ctx = RequestContext::from_inbound(
        inbound,
        Priority::User,
        Duration::from_secs(30),
        TokenBudget {
            input: 1000,
            output: 500,
            reasoning: 0,
            tool_result: 0,
            total: 1500,
        },
        ToolLoopBudget::from_limits(&limits),
        None,
    );
    let req_id = req_ctx.request_id;
    let op_id = req_ctx.spawn_operation_id();
    let job_id = JobId::new_v7();

    // 1. Атомарная транзакция записи (request + operation + durable_job + outbox):
    let ctx_clone = req_ctx.clone();
    let outbox_id = db
        .execute_write(move |tx| {
            insert_request_from_context_tx(tx, &ctx_clone)?;
            insert_operation_tx(
                tx,
                op_id,
                req_id,
                user,
                "fs.read_file",
                r#"{"path":"README.md"}"#,
                "sha256:abc",
                false,
            )?;
            upsert_durable_job_stub_tx(
                tx,
                job_id,
                "owner",
                "2026-10-24T00:00:00Z",
                "scheduled",
                r#"{"task":"digest"}"#,
            )?;
            enqueue_outbox_tx(tx, "wiki.export", &req_id.to_string(), r#"{"page":"index"}"#)
        })
        .await
        .unwrap();

    // 2. Проверка чтения через reader pool:
    let (req_rec, op_rec, events, job_rec, ready_outbox) = db
        .execute_read(move |conn| {
            assert!(check_fts5_enabled(conn)?);
            let r = get_request_by_id(conn, req_id)?.expect("request saved");
            let o = get_operation_by_id(conn, op_id)?.expect("operation saved");
            let ev = list_operation_events(conn, op_id)?;
            let j = get_durable_job_stub(conn, job_id)?.expect("job stub saved");
            let ob = fetch_ready_outbox(conn, "9999-12-31T23:59:59Z", 10)?;
            Ok((r, o, ev, j, ob))
        })
        .await
        .unwrap();

    assert_eq!(req_rec.state, "received");
    assert_eq!(req_rec.revision, 1);
    assert_eq!(op_rec.skill_name, "fs.read_file");
    assert_eq!(events.len(), 1);
    assert_eq!(job_rec.status, "scheduled");
    assert_eq!(ready_outbox.len(), 1);
    assert_eq!(ready_outbox[0].outbox_id, outbox_id);

    // 3. Обновление с проверкой expected_revision и откат при ошибке:
    let new_rev = db
        .execute_write(move |tx| {
            update_request_state_tx(
                tx,
                req_id,
                RequestState::Completed,
                Some("Готово"),
                None,
                Some(1),
            )?;
            complete_operation_tx(
                tx,
                op_id,
                OperationOutcome::Succeeded,
                r#"{"bytes":128}"#,
                Some(1),
            )?;
            mark_outbox_retry_tx(tx, &outbox_id, "2026-10-24T01:00:00Z", "temp error")?;
            mark_outbox_published_tx(tx, &outbox_id)
        })
        .await
        .unwrap();
    let _ = new_rev;

    // Неверная ревизия должна вернуть StorageError::Conflict и откатить транзакцию:
    let bad_rev = db
        .execute_write(move |tx| {
            update_request_state_tx(
                tx,
                req_id,
                RequestState::Failed,
                None,
                Some("boom"),
                Some(999),
            )
        })
        .await;
    assert!(matches!(bad_rev, Err(StorageError::Conflict(_))));

    db.shutdown().await.unwrap();

    // 4. Повторное открытие БД после перезапуска: состояние сохранено, повторная миграция идемпотентна
    let mut raw_conn = rusqlite::Connection::open(&db_path).unwrap();
    let rep2 = apply_migrations(&mut raw_conn).unwrap();
    assert!(rep2.applied_versions.is_empty());
    let persisted = get_request_by_id(&raw_conn, req_id).unwrap().unwrap();
    assert_eq!(persisted.state, "completed");
    assert_eq!(persisted.response_text.as_deref(), Some("Готово"));
}