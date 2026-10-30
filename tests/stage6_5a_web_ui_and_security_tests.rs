// tests/stage6_5a_web_ui_and_security_tests.rs
use std::collections::BTreeMap;
use std::future::Future;
use std::net::TcpListener as StdTcpListener;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::{stream, Stream};
use jiff::Timestamp;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use jarvis::adapters::web_ui::{
    ApiStateResponse, PostApprovalResponse, PostCancelResponse, PostMessageResponse, WebUiAdapter,
    WebUiConfig, HEADER_UI_TOKEN,
};
use jarvis::config::{CpuPoolConfig, LimitsConfig, StorageConfig};
use jarvis::core::cpu_pool::CpuPool;
use jarvis::core::events::{UiEvent, VoiceState, WakeSource};
use jarvis::core::request::{OperationId, VoiceSessionId};
use jarvis::core::CoreHandle;
use jarvis::error::LlmError;
use jarvis::llm::protocol::{FinishReason, LlmEvent, LlmRequest};
use jarvis::llm::scheduler::{LlmScheduler, SlotProfile};
use jarvis::llm::LlmBackend;
use jarvis::security::approvals::{ApprovalPayload, ApprovalPreview, ApprovalVote};
use jarvis::security::policy::Capability;
use jarvis::skills::{ApprovalRequirement, ResolvedTarget, SideEffectClass};
use jarvis::storage::db::StorageDb;

type TestLlmStream = Pin<Box<dyn Stream<Item = Result<LlmEvent, LlmError>> + Send>>;

struct SlowMockLlmBackend {
    delay: Duration,
}

impl LlmBackend for SlowMockLlmBackend {
    fn stream<'a>(
        &'a self,
        _req: LlmRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<TestLlmStream, LlmError>> + Send + 'a>> {
        let delay = self.delay;
        Box::pin(async move {
            tokio::select! {
                _ = cancel.cancelled() => return Err(LlmError::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
            let events = vec![
                Ok(LlmEvent::ContentDelta("Ответ от ядра Jarvis.".to_string())),
                Ok(LlmEvent::Finished {
                    reason: FinishReason::Stop,
                    tool_calls: Vec::new(),
                }),
            ];
            Ok(Box::pin(stream::iter(events)) as TestLlmStream)
        })
    }
}

fn test_limits_config() -> LimitsConfig {
    LimitsConfig {
        admission_queue_capacity: 32,
        control_queue_capacity: 16,
        active_interactive_queue_capacity: 8,
        user_queue_capacity: 16,
        speculative_queue_capacity: 8,
        background_queue_capacity: 16,
        aging_promote_after_streak: 3,
        max_bg_restarts_without_progress: 2,
        max_tool_steps: 4,
        max_identical_failed_args: 2,
        max_tool_result_bytes: 16384,
        max_input_tokens: 4096,
        max_output_tokens: 2048,
        max_reasoning_tokens: 1024,
        max_tool_result_tokens: 512,
        total_budget_tokens: 8192,
        tokio_worker_threads: 2,
    }
}

fn allocate_ephemeral_loopback_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
    listener.local_addr().expect("local_addr").port()
}

fn build_test_core(temp_dir: &TempDir, llm_delay: Duration) -> CoreHandle {
    let storage_cfg = StorageConfig {
        db_path: temp_dir.path().join("test_web_ui.db"),
        writer_queue_capacity: 64,
        reader_pool_size: 2,
        busy_timeout_ms: 3000,
        enable_wal: true,
        wal_autocheckpoint_pages: 500,
        max_wal_size_bytes: 16 * 1024 * 1024,
    };
    let storage = StorageDb::open(storage_cfg).expect("open test StorageDb");
    let limits = test_limits_config();
    let backend = Arc::new(SlowMockLlmBackend { delay: llm_delay });
    let scheduler = Arc::new(LlmScheduler::new(backend, &limits, SlotProfile::ProfileA));
    let cpu_pool = CpuPool::new(CpuPoolConfig::default()).expect("create CpuPool");
    CoreHandle::new(scheduler, storage, cpu_pool, limits, Duration::from_secs(30))
}

#[tokio::test]
async fn foreign_host_origin_and_missing_token_are_rejected_and_schema_generated() {
    let temp = TempDir::new().expect("tempdir");
    let port = allocate_ephemeral_loopback_port();
    let core = build_test_core(&temp, Duration::from_millis(10));

    let ui_dir = temp.path().join("ui");
    std::fs::create_dir_all(&ui_dir).expect("create ui dir");
    std::fs::write(
        ui_dir.join("index.html"),
        r#"<!doctype html><html><head><meta name="jarvis-ui-token" content="" /></head><body>ok</body></html>"#,
    )
    .expect("write index.html");

    let token_path = temp.path().join("data").join("ui_token");
    let schema_path = temp.path().join("docs").join("ui_protocol.json");

    let cfg = WebUiConfig {
        enabled: true,
        bind_addr: format!("127.0.0.1:{port}"),
        static_dir: ui_dir,
        token_path: token_path.clone(),
        protocol_schema_path: schema_path.clone(),
        owner_user_id: "018f0000-0000-7000-8000-000000000001".to_string(),
        max_body_bytes: 32_768,
        ws_send_queue_capacity: 64,
    };

    let adapter = WebUiAdapter::new(cfg, core.clone()).expect("create WebUiAdapter");
    let expected_token = adapter.token().to_string();
    assert!(expected_token.len() >= 32);
    assert!(token_path.exists());
    assert!(schema_path.exists());

    let schema_raw = std::fs::read_to_string(&schema_path).expect("read ui_protocol.json");
    let schema_json: Value = serde_json::from_str(&schema_raw).expect("valid schema JSON");
    assert!(schema_raw.contains("voice_state"));
    assert!(schema_raw.contains("response_segment"));
    assert!(schema_json.get("properties").is_some());

    let cancel_server = CancellationToken::new();
    let cancel_clone = cancel_server.clone();
    let server_handle = tokio::spawn(async move {
        adapter.run(cancel_clone).await.expect("server run");
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let client = Client::builder().no_proxy().build().expect("http client");
    let base_url = format!("http://127.0.0.1:{port}");
    let valid_origin = format!("http://127.0.0.1:{port}");

    // 1. Чужой заголовок Host (DNS rebinding) -> 403 Forbidden
    let bad_host_res = client
        .get(format!("{base_url}/api/state"))
        .header("Host", format!("evil.attacker.example:{port}"))
        .header(HEADER_UI_TOKEN, &expected_token)
        .send()
        .await
        .expect("send bad host");
    assert_eq!(bad_host_res.status(), StatusCode::FORBIDDEN);

    // 2. Чужой заголовок Origin на POST -> 403 Forbidden
    let bad_origin_res = client
        .post(format!("{base_url}/api/message"))
        .header("Origin", "https://evil.attacker.example")
        .header(HEADER_UI_TOKEN, &expected_token)
        .json(&json!({ "text": "привет" }))
        .send()
        .await
        .expect("send bad origin");
    assert_eq!(bad_origin_res.status(), StatusCode::FORBIDDEN);

    // 3. Межсайтовая попытка прочитать index.html с токеном (Sec-Fetch-Site: cross-site) -> 403 Forbidden
    let cross_site_index = client
        .get(format!("{base_url}/"))
        .header("Sec-Fetch-Site", "cross-site")
        .send()
        .await
        .expect("send cross-site index");
    assert_eq!(cross_site_index.status(), StatusCode::FORBIDDEN);

    // 4. Запрос без токена или с неверным токеном -> 401 Unauthorized
    let no_token_res = client
        .get(format!("{base_url}/api/state"))
        .send()
        .await
        .expect("send no token");
    assert_eq!(no_token_res.status(), StatusCode::UNAUTHORIZED);

    let wrong_token_post = client
        .post(format!("{base_url}/api/cancel"))
        .header("Origin", &valid_origin)
        .header(HEADER_UI_TOKEN, "wrong-token-value")
        .json(&json!({}))
        .send()
        .await
        .expect("send wrong token");
    assert_eq!(wrong_token_post.status(), StatusCode::UNAUTHORIZED);

    // 5. Легитимная загрузка главной страницы с того же loopback-origin отдаёт токен и не ставит CORS
    let index_res = client
        .get(format!("{base_url}/"))
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .expect("send legitimate index");
    assert_eq!(index_res.status(), StatusCode::OK);
    assert!(index_res
        .headers()
        .get("access-control-allow-origin")
        .is_none());
    let index_body = index_res.text().await.expect("index text");
    assert!(index_body.contains(&expected_token));

    cancel_server.cancel();
    let _ = server_handle.await;
    let _ = core.shutdown().await;
}

#[tokio::test]
async fn approval_replay_rejected_partial_transcript_gated_by_wake_and_stop_always_works() {
    let temp = TempDir::new().expect("tempdir");
    let port = allocate_ephemeral_loopback_port();
    let core = build_test_core(&temp, Duration::from_millis(400));

    let cfg = WebUiConfig {
        enabled: true,
        bind_addr: format!("127.0.0.1:{port}"),
        static_dir: temp.path().join("ui"),
        token_path: temp.path().join("data").join("ui_token"),
        protocol_schema_path: temp.path().join("docs").join("ui_protocol.json"),
        owner_user_id: "018f0000-0000-7000-8000-000000000001".to_string(),
        max_body_bytes: 32_768,
        ws_send_queue_capacity: 16,
    };

    let adapter = WebUiAdapter::new(cfg.clone(), core.clone()).expect("create adapter");
    let token = adapter.token().to_string();
    let ui_state = adapter.state().clone();
    let owner_id = cfg.parsed_owner_user_id().expect("owner_id");

    let cancel_server = CancellationToken::new();
    let cancel_clone = cancel_server.clone();
    let server_handle = tokio::spawn(async move {
        adapter.run(cancel_clone).await.expect("server run");
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let client = Client::builder().no_proxy().build().expect("http client");
    let base_url = format!("http://127.0.0.1:{port}");
    let valid_origin = format!("http://127.0.0.1:{port}");

    // 1. PartialTranscript до wake НЕ проходит в состояние и WS (п. 4 `6.5.md`)
    let voice_session = VoiceSessionId::new_v7();
    let dropped = ui_state.ingest_ui_event(UiEvent::PartialTranscript {
        voice_session,
        revision: 1,
        text: "случайный разговор до ключевого слова".to_string(),
    });
    assert!(dropped.is_none(), "PartialTranscript before wake must be dropped");

    // 2. После WakeDetected + CapturingQuery PartialTranscript проходит с монотонным seq
    let mut ws_rx = ui_state.subscribe_ws();
    let wake_env = ui_state
        .ingest_ui_event(UiEvent::WakeDetected {
            voice_session,
            source: WakeSource::Oww,
        })
        .expect("wake event emitted");
    let state_env = ui_state
        .ingest_ui_event(UiEvent::VoiceState {
            state: VoiceState::CapturingQuery,
            at: Timestamp::now(),
        })
        .expect("voice state emitted");
    let partial_env = ui_state
        .ingest_ui_event(UiEvent::PartialTranscript {
            voice_session,
            revision: 2,
            text: "Джарвис покажи статус".to_string(),
        })
        .expect("partial transcript after wake must be emitted");

    assert!(wake_env.seq < state_env.seq && state_env.seq < partial_env.seq);
    let first_ws = ws_rx.recv().await.expect("recv ws");
    assert_eq!(first_ws.v, 1);
    assert_eq!(first_ws.seq, wake_env.seq);

    // 3. Регистрация ApprovalPayload и проверка защиты от повтора (replay) из UI
    let op_id = OperationId::new_v7();
    let nonce = Uuid::now_v7();
    let args_val = json!({"message": "Тест"});
    let payload = ApprovalPayload::new(
        owner_id,
        op_id,
        "telegram.notify_owner".to_string(),
        "1.0.0".to_string(),
        Capability::ReadLocalState,
        SideEffectClass::ExternalCommunication,
        ApprovalRequirement::AlwaysHighImpact,
        false,
        vec![ResolvedTarget {
            kind: "telegram_chat".to_string(),
            identifier: "12345".to_string(),
            summary: "Чат владельца".to_string(),
        }],
        &args_val,
        None,
        BTreeMap::new(),
        ApprovalPreview {
            recipient: Some("12345".to_string()),
            effect_summary: "Отправка уведомления в Telegram".to_string(),
            ..ApprovalPreview::default()
        },
        None,
        Timestamp::now().checked_add(Duration::from_secs(120)).unwrap(),
        nonce,
    );
    let mut approval_rx = core.approval_manager().register_pending(payload);
    ui_state.ingest_ui_event(UiEvent::ApprovalRequested {
        operation: op_id,
        summary: "Отправка уведомления в Telegram".to_string(),
    });

    let snap: ApiStateResponse = client
        .get(format!("{base_url}/api/state"))
        .header(HEADER_UI_TOKEN, &token)
        .send()
        .await
        .expect("get state")
        .json()
        .await
        .expect("parse state");
    assert_eq!(snap.pending_approvals.len(), 1);
    assert_eq!(snap.pending_approvals[0].nonce, nonce.to_string());
    assert_eq!(
        snap.partial_transcript.as_deref(),
        Some("Джарвис покажи статус")
    );

    // Первое нажатие «Разрешить» в UI проходит успешно
    let approve_res = client
        .post(format!("{base_url}/api/approval"))
        .header("Origin", &valid_origin)
        .header(HEADER_UI_TOKEN, &token)
        .json(&json!({
            "operation_id": op_id.to_string(),
            "vote": ApprovalVote::Approve,
            "nonce": nonce.to_string(),
        }))
        .send()
        .await
        .expect("post approval");
    assert_eq!(approve_res.status(), StatusCode::OK);
    let approve_body: PostApprovalResponse = approve_res.json().await.expect("parse approval");
    assert!(approve_body.accepted);
    let received_decision = approval_rx.try_recv().expect("decision delivered to awaiting skill");
    assert_eq!(received_decision.vote, ApprovalVote::Approve);

    // Повторная отправка того же подтверждения из UI отклоняется (409 Conflict)
    let replay_res = client
        .post(format!("{base_url}/api/approval"))
        .header("Origin", &valid_origin)
        .header(HEADER_UI_TOKEN, &token)
        .json(&json!({
            "operation_id": op_id.to_string(),
            "vote": ApprovalVote::Approve,
            "nonce": nonce.to_string(),
        }))
        .send()
        .await
        .expect("replay approval");
    assert_eq!(replay_res.status(), StatusCode::CONFLICT);

    // 4. Кнопка «Стоп» работает всегда: и без активного запроса, и во время генерации
    let idle_cancel_res = client
        .post(format!("{base_url}/api/cancel"))
        .header("Origin", &valid_origin)
        .header(HEADER_UI_TOKEN, &token)
        .json(&json!({}))
        .send()
        .await
        .expect("idle cancel");
    assert_eq!(idle_cancel_res.status(), StatusCode::OK);

    let msg_res: PostMessageResponse = client
        .post(format!("{base_url}/api/message"))
        .header("Origin", &valid_origin)
        .header(HEADER_UI_TOKEN, &token)
        .json(&json!({ "text": "долгий запрос для отмены" }))
        .send()
        .await
        .expect("post message")
        .json()
        .await
        .expect("parse message response");

    tokio::time::sleep(Duration::from_millis(50)).await;

    let active_cancel_res: PostCancelResponse = client
        .post(format!("{base_url}/api/cancel"))
        .header("Origin", &valid_origin)
        .header(HEADER_UI_TOKEN, &token)
        .json(&json!({ "request_id": msg_res.request_id }))
        .send()
        .await
        .expect("active cancel")
        .json()
        .await
        .expect("parse cancel response");
    assert!(active_cancel_res.cancelled);

    cancel_server.cancel();
    let _ = server_handle.await;
    let _ = core.shutdown().await;
}