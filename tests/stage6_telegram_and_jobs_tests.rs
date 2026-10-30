// tests/stage6_telegram_and_jobs_tests.rs
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use jarvis::adapters::telegram::callbacks::TelegramApprovalCallbackManager;
use jarvis::adapters::telegram::formatting::{
    chunk_telegram_message, escape_html, format_response_html,
};
use jarvis::adapters::telegram::identity::{
    extract_explicit_resume_ref, AuthorizeCallbackInput, AuthorizeMessageInput, ExplicitResumeRef,
    TelegramChatType, TelegramIdentityGuard,
};
use jarvis::adapters::telegram::{
    TelegramConfig, TelegramError, ADAPTER_NAME_TELEGRAM, CHECKPOINT_KEY_LAST_UPDATE_ID,
};
use jarvis::config::StorageConfig;
use jarvis::core::request::{Channel, JobId, OperationId, UserId};
use jarvis::error::StorageError;
use jarvis::jobs::repository::{
    get_adapter_checkpoint, is_delivered, try_acquire_job_run_lease_tx,
    upsert_adapter_checkpoint_tx,
};
use jarvis::jobs::scheduler::{JobDeliveryOutcome, JobNotificationSink, JobScheduler};
use jarvis::jobs::time::{compute_initial_next_run_utc, evaluate_misfire, ClockJumpDetector};
use jarvis::jobs::types::{
    DeliveryDedupKey, Job, JobActionSpec, JobApprovalPolicy, JobRunId, JobRunState, JobStatus,
    JobsConfig, MisfirePolicy, RecurrenceSpec,
};
use jarvis::skills::types::VerificationState;
use jarvis::storage::StorageDb;
use uuid::Uuid;

fn setup_test_db(test_name: &str) -> (tempfile::TempDir, StorageDb) {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let mut cfg = StorageConfig::default();
    cfg.db_path = tmp.path().join(format!("{test_name}.db"));
    cfg.enable_wal = true;
    let db = StorageDb::open(cfg).expect("open StorageDb with migrations");
    (tmp, db)
}

fn sample_telegram_config() -> TelegramConfig {
    TelegramConfig {
        enabled: true,
        api_base_url: "https://api.telegram.org".to_string(),
        allowed_user_ids: vec![1001],
        allowed_chat_ids: vec![2001],
        allow_group_chats: false,
        owner_internal_user_id: "018f0000-0000-7000-8000-000000000001".to_string(),
        poll_timeout_secs: 10,
        request_timeout_ms: 5000,
        max_messages_per_minute: 60,
        approval_callback_ttl_secs: 120,
        keyring_service: "jarvis_test".to_string(),
        keyring_account: "bot_token".to_string(),
        proactive_notifications_enabled: true,
    }
}

struct TestNotificationSink {
    pub call_count: AtomicUsize,
}

impl JobNotificationSink for TestNotificationSink {
    fn deliver<'a>(
        &'a self,
        _job: &'a Job,
        _run_id: JobRunId,
        _scheduled_for_utc: i64,
        _channel: Channel,
        _message: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobDeliveryOutcome> + Send + 'a>> {
        Box::pin(async move {
            self.call_count.fetch_add(1, Ordering::SeqCst);
            JobDeliveryOutcome::Delivered {
                provider_ref: Some("test_msg_123".to_string()),
            }
        })
    }
}

#[tokio::test]
async fn test_telegram_identity_and_resume_extraction() {
    let cfg = sample_telegram_config();
    let guard = TelegramIdentityGuard::new(cfg).expect("valid guard");

    // 1. Чужой user_id отклоняется, @username не дает авторизацию.
    let res_alien_user = guard.authorize_message(
        &AuthorizeMessageInput {
            telegram_user_id: 9999,
            telegram_username: Some("owner_impostor".to_string()),
            telegram_chat_id: 2001,
            chat_type: TelegramChatType::Private,
        },
        None,
    );
    assert!(matches!(res_alien_user, Err(TelegramError::Unauthorized(_))));

    // 2. Чужой chat_id отклоняется.
    let res_alien_chat = guard.authorize_message(
        &AuthorizeMessageInput {
            telegram_user_id: 1001,
            telegram_username: None,
            telegram_chat_id: 9999,
            chat_type: TelegramChatType::Private,
        },
        None,
    );
    assert!(matches!(res_alien_chat, Err(TelegramError::Unauthorized(_))));

    // 3. Групповой чат отклоняется по политике по умолчанию.
    let res_group = guard.authorize_message(
        &AuthorizeMessageInput {
            telegram_user_id: 1001,
            telegram_username: None,
            telegram_chat_id: 2001,
            chat_type: TelegramChatType::Group,
        },
        None,
    );
    assert!(matches!(res_group, Err(TelegramError::Unauthorized(_))));

    // 4. Легитимный private чат авторизуется и привязывается к internal UserId.
    let auth = guard
        .authorize_message(
            &AuthorizeMessageInput {
                telegram_user_id: 1001,
                telegram_username: None,
                telegram_chat_id: 2001,
                chat_type: TelegramChatType::Private,
            },
            None,
        )
        .expect("authorized");
    assert_eq!(auth.internal_user_id, guard.owner_user_id());

    // 5. Явное продолжение задачи между каналами по ссылке (п. 2 6.md).
    let target_uuid = Uuid::now_v7();
    let (resume_ref, cleaned) =
        extract_explicit_resume_ref(&format!("/resume req:{target_uuid} сделай отчет"));
    assert_eq!(cleaned, "сделай отчет");
    assert!(matches!(resume_ref, Some(ExplicitResumeRef::Request { .. })));
}

#[tokio::test]
async fn test_telegram_approval_callbacks_security_and_single_use() {
    let (_tmp, db) = setup_test_db("tg_callbacks");
    let mgr = TelegramApprovalCallbackManager::new(db.clone(), 60);
    let cfg = sample_telegram_config();
    let guard = TelegramIdentityGuard::new(cfg).expect("guard");

    let op_id = OperationId::new_v7();
    let user_id = guard.owner_user_id();
    let nonce = Uuid::now_v7();
    let now_utc = jiff::Timestamp::now().as_second();

    let reg = mgr
        .register_approval_card(op_id, user_id, 1001, 2001, nonce, now_utc)
        .await
        .expect("registered");
    assert_eq!(reg.buttons.len(), 2);

    let (cb_id, vote) =
        TelegramApprovalCallbackManager::parse_callback_data(&reg.buttons[0].callback_data)
            .expect("parsed");
    assert_eq!(cb_id, reg.callback_id);
    assert_eq!(vote, jarvis::security::approvals::ApprovalVote::Approve);

    // Попытка подтверждения чужим аккаунтом блокируется ДО погашения кнопки.
    let alien_auth = guard.authorize_callback(&AuthorizeCallbackInput {
        telegram_user_id: 9999,
        telegram_username: None,
        telegram_chat_id: 2001,
        chat_type: TelegramChatType::Private,
        expected_telegram_user_id: 1001,
        expected_telegram_chat_id: 2001,
        expected_internal_user_id: user_id,
    });
    assert!(matches!(alien_auth, Err(TelegramError::Unauthorized(_))));

    // Атомарное погашение и защита от двойного клика (в SQLite).
    let cb_id_clone = cb_id.clone();
    let claimed = db
        .execute_write(move |tx| {
            let n = tx.execute(
                "UPDATE telegram_approval_callbacks SET used_at_utc = ?2 WHERE callback_id = ?1 AND used_at_utc IS NULL",
                rusqlite::params![cb_id_clone, now_utc],
            )?;
            Ok(n > 0)
        })
        .await
        .expect("claim tx");
    assert!(claimed);

    let cb_id_clone2 = cb_id.clone();
    let double_claimed = db
        .execute_write(move |tx| {
            let n = tx.execute(
                "UPDATE telegram_approval_callbacks SET used_at_utc = ?2 WHERE callback_id = ?1 AND used_at_utc IS NULL",
                rusqlite::params![cb_id_clone2, now_utc],
            )?;
            Ok(n > 0)
        })
        .await
        .expect("second claim tx");
    assert!(!double_claimed, "double-click must be rejected");
}

#[tokio::test]
async fn test_dst_clock_jump_and_misfire_batch_collapse() {
    // 1. Детектор скачков часов (выход из sleep / hibernate).
    let t0 = Instant::now();
    let mut detector = ClockJumpDetector::new(1_000_000, t0, 5);
    assert!(detector
        .observe(1_000_002, t0 + std::time::Duration::from_secs(2))
        .is_none());
    // Скачок на 1 час вперед при том же монотонном времени:
    let jump = detector.observe(1_003_600, t0 + std::time::Duration::from_secs(3));
    assert!(jump.is_some());
    assert!(jump.unwrap().drift_secs > 3500);

    // 2. Расписание DST: New York весенний gap (2024-03-10 02:30 не существует).
    let spec = RecurrenceSpec::Daily {
        hour: 2,
        minute: 30,
        second: 0,
    };
    let initial_run = compute_initial_next_run_utc(&spec, "America/New_York", 1710000000).unwrap();
    assert!(initial_run.is_some());

    // 3. Misfire policy: схлопывание пачки пропущенных слотов за время долгого сна ПК.
    let interval_spec = RecurrenceSpec::EveryInterval { every_seconds: 60 };
    let first_due = 1_000_000;
    let now_after_sleep = 1_060_000; // Пропущено ~1000 слотов
    let decision = evaluate_misfire(
        &interval_spec,
        "Europe/Moscow",
        first_due,
        now_after_sleep,
        &MisfirePolicy::FireOnceNow {
            max_lateness_secs: 3600,
        },
        10,
    )
    .expect("misfire evaluated");

    assert_eq!(
        decision.runs_to_fire_now.len(),
        1,
        "batch must collapse to exactly 1 run"
    );
    assert!(decision.skipped_slots_count > 500, "skipped slots counted");
    assert!(decision.next_future_run_utc.unwrap() > now_after_sleep);
}

#[tokio::test]
async fn test_lease_recovery_and_unknown_outcome_no_blind_retry() {
    let (_tmp, db) = setup_test_db("lease_recovery");
    let now_utc = 2_000_000;
    let job_id = JobId::new_v7();

    // Захватываем lease для задачи с внешним side effect.
    let run = db
        .execute_write(move |tx| {
            tx.execute(
                "INSERT INTO jobs (job_id, owner_user_id, title, action_kind, action_version, action_payload_json, timezone_iana, local_rule_text, recurrence_json, next_run_at_utc, misfire_policy_json, status, approval_policy_json, created_at_utc, updated_at_utc)
                 VALUES (?1, 'usr1', 'Test', 'reminder', 1, '{}', 'Europe/Moscow', 'daily', '{\"kind\":\"every_interval\",\"every_seconds\":60}', 2000000, '{\"policy\":\"skip\"}', 'active', '{\"mode\":\"pre_approved_low_risk\"}', 2000000, 2000000)",
                rusqlite::params![job_id.to_string()],
            )?;
            try_acquire_job_run_lease_tx(tx, job_id, now_utc, "worker_1", 10, true, now_utc)
                .map_err(|e| StorageError::Conflict(e.to_string()))
        })
        .await
        .expect("acquire lease")
        .expect("run created");

    // Переводим в `executing` и имитируем крэш процесса (lease истёк).
    let run_id = run.run_id;
    db.execute_write(move |tx| {
        tx.execute(
            "UPDATE job_runs SET execution_state = 'executing', lease_expires_at_utc = ?2 WHERE run_id = ?1",
            rusqlite::params![run_id.to_string(), now_utc - 5],
        )?;
        Ok(())
    })
    .await
    .expect("set executing");

    // Запускаем recovery в планировщике.
    let scheduler = JobScheduler::new(
        db.clone(),
        JobsConfig::default(),
        "worker_recovered",
        None,
        true,
    );
    let report = scheduler
        .recover_on_startup(now_utc)
        .await
        .expect("recovery ok");
    assert_eq!(report.unknown_outcome_runs, vec![run_id]);

    let runs = scheduler.list_job_runs(job_id).await.expect("runs list");
    assert_eq!(runs[0].execution_state, JobRunState::UnknownOutcome);
    assert!(runs[0]
        .error_message
        .as_ref()
        .unwrap()
        .contains("outcome unknown (no blind retry)"));
}

#[tokio::test]
async fn test_reminder_without_qwen_and_delivery_dedup() {
    let (_tmp, db) = setup_test_db("reminder_no_qwen");
    let sink = Arc::new(TestNotificationSink {
        call_count: AtomicUsize::new(0),
    });
    let scheduler = JobScheduler::new(
        db.clone(),
        JobsConfig::default(),
        "test_worker",
        Some(sink.clone()),
        true,
    );

    let job_id = JobId::new_v7();
    let user_id = UserId::new_v7();
    let now_utc = 3_000_000;

    // Создаем напоминание (не зависит от Qwen!).
    let job = Job {
        job_id,
        owner: user_id,
        title: "Пить воду".to_string(),
        action: JobActionSpec::Reminder {
            message: "Выпей стакан воды".to_string(),
            deliver_via_telegram: true,
            deliver_via_voice: false,
        },
        action_version: 1,
        timezone_iana: "Europe/Moscow".to_string(),
        local_rule_text: "каждые 60 секунд".to_string(),
        recurrence: RecurrenceSpec::EveryInterval { every_seconds: 60 },
        next_run_at_utc: Some(now_utc),
        misfire_policy: MisfirePolicy::Skip,
        status: JobStatus::Active,
        approval_policy: JobApprovalPolicy::PreApprovedLowRisk,
        created_at_utc: now_utc,
        updated_at_utc: now_utc,
    };
    scheduler.create_job(job).await.expect("job created");

    // 1. Первый тик: напоминание срабатывает и доставляется.
    let tick1 = scheduler
        .tick_at(now_utc, Instant::now())
        .await
        .expect("tick 1");
    assert_eq!(tick1.runs_succeeded.len(), 1);
    assert_eq!(sink.call_count.load(Ordering::SeqCst), 1);

    // Проверяем фиксацию дедупликации в таблице `job_deliveries`.
    let tg_key = DeliveryDedupKey {
        job_id,
        scheduled_for_utc: now_utc,
        channel: Channel::Telegram,
    };
    let delivered = db
        .execute_read(move |conn| {
            is_delivered(conn, &tg_key).map_err(|e| StorageError::Conflict(e.to_string()))
        })
        .await
        .expect("is_delivered");
    assert!(delivered);

    // 2. Повторный тик на том же слоте (дублированная доставка) не выполняет отправку повторно!
    let _tick2 = scheduler
        .tick_at(now_utc, Instant::now())
        .await
        .expect("tick 2");
    assert_eq!(
        sink.call_count.load(Ordering::SeqCst),
        1,
        "duplicate delivery must be blocked"
    );
}

#[tokio::test]
async fn test_adapter_checkpoints_dedup_and_formatting() {
    let (_tmp, db) = setup_test_db("adapter_checkpoints");
    let now_utc = 4_000_000;

    // 1. Checkpoint update_id сохраняется в таблице adapter_checkpoints (миграция этапа 6).
    db.execute_write(move |tx| {
        upsert_adapter_checkpoint_tx(
            tx,
            ADAPTER_NAME_TELEGRAM,
            CHECKPOINT_KEY_LAST_UPDATE_ID,
            "105",
            now_utc,
        )
    })
    .await
    .expect("save checkpoint");

    let loaded = db
        .execute_read(|conn| {
            get_adapter_checkpoint(conn, ADAPTER_NAME_TELEGRAM, CHECKPOINT_KEY_LAST_UPDATE_ID)
        })
        .await
        .expect("read checkpoint");
    assert_eq!(loaded, Some("105".to_string()));

    // 2. Форматирование текста и экранирование HTML без поломки тегов.
    let raw = "<script>alert('xss & dangerous');</script>";
    let escaped = escape_html(raw);
    assert_eq!(
        escaped,
        "&lt;script&gt;alert(&#39;xss &amp; dangerous&#39;);&lt;/script&gt;"
    );

    let formatted_unverified = format_response_html("Ответ", VerificationState::Unverified);
    assert!(formatted_unverified.contains("[Не проверено]"));

    // 3. Разбиение длинного сообщения.
    let long_text = "абвгдеёжзийклмнопрстуфхцчшщъыьэюя\n\n".repeat(200);
    let chunks = chunk_telegram_message(&long_text, 100);
    assert!(chunks.len() > 1);
    for chunk in &chunks {
        assert!(chunk.chars().count() <= 100);
    }
}