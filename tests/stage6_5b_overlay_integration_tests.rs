// tests/stage6_5b_overlay_integration_tests.rs
use std::collections::BTreeMap;
use std::future::Future;
use std::net::TcpListener as StdTcpListener;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::{stream, Stream};
use jiff::Timestamp;
use reqwest::{Client, StatusCode};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use jarvis::adapters::web_ui::{
    ApiStateResponse, PostApprovalResponse, PostCancelResponse, WebUiAdapter, WebUiConfig,
    HEADER_UI_TOKEN,
};
use jarvis::config::{CpuPoolConfig, LimitsConfig, StorageConfig};
use jarvis::core::cpu_pool::CpuPool;
use jarvis::core::events::{UiEvent, VoiceState};
use jarvis::core::request::{Channel, OperationId, RequestId, RequestState};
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
                Ok(LlmEvent::ContentDelta("Ответ от ядра Jarvis оверлею.".to_string())),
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

fn build_test_core(temp_dir: &TempDir, db_name: &str, llm_delay: Duration) -> CoreHandle {
    let storage_cfg = StorageConfig {
        db_path: temp_dir.path().join(db_name),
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
async fn tauri_overlay_origin_allowed_with_token_and_rejected_without_token() {
    let temp = TempDir::new().expect("tempdir");
    let port = allocate_ephemeral_loopback_port();
    let core = build_test_core(&temp, "test_overlay_origin.db", Duration::from_millis(20));

    let ui_dir = temp.path().join("ui");
    std::fs::create_dir_all(&ui_dir).expect("create ui dir");
    std::fs::write(
        ui_dir.join("index.html"),
        r#"<!doctype html><html><head><meta name="jarvis-ui-token" content="" /></head><body>ok</body></html>"#,
    )
    .expect("write index.html");

    let cfg = WebUiConfig {
        enabled: true,
        bind_addr: format!("127.0.0.1:{port}"),
        static_dir: ui_dir,
        token_path: temp.path().join("data").join("ui_token"),
        protocol_schema_path: temp.path().join("docs").join("ui_protocol.json"),
        owner_user_id: "018f0000-0000-7000-8000-000000000001".to_string(),
        max_body_bytes: 32_768,
        ws_send_queue_capacity: 64,
    };

    let adapter = WebUiAdapter::new(cfg, core.clone()).expect("create WebUiAdapter");
    let token = adapter.token().to_string();

    let cancel_server = CancellationToken::new();
    let cancel_clone = cancel_server.clone();
    let server_handle = tokio::spawn(async move {
        adapter.run(cancel_clone).await.expect("server run");
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let client = Client::builder().no_proxy().build().expect("http client");
    let base_url = format!("http://127.0.0.1:{port}");

    // 1. Запрос от Tauri v2 оверлея (`Origin: http://tauri.localhost`) с валидным токеном к GET /api/state -> 200 OK
    let state_res = client
        .get(format!("{base_url}/api/state"))
        .header("Origin", "http://tauri.localhost")
        .header(HEADER_UI_TOKEN, &token)
        .send()
        .await
        .expect("overlay get state");
    assert_eq!(state_res.status(), StatusCode::OK);

    // 2. Запрос от Tauri v2 оверлея (`Origin: https://tauri.localhost`) к POST /api/cancel с валидным токеном -> 200 OK
    let cancel_res = client
        .post(format!("{base_url}/api/cancel"))
        .header("Origin", "https://tauri.localhost")
        .header(HEADER_UI_TOKEN, &token)
        .json(&json!({}))
        .send()
        .await
        .expect("overlay post cancel");
    assert_eq!(cancel_res.status(), StatusCode::OK);

    // 3. Запрос от `http://tauri.localhost` БЕЗ токена -> 401 Unauthorized
    let no_token_res = client
        .post(format!("{base_url}/api/cancel"))
        .header("Origin", "http://tauri.localhost")
        .json(&json!({}))
        .send()
        .await
        .expect("overlay no token");
    assert_eq!(no_token_res.status(), StatusCode::UNAUTHORIZED);

    // 4. Чужой внешний сайт (`Origin: https://evil.example`) даже с токеном -> 403 Forbidden
    let evil_origin_res = client
        .post(format!("{base_url}/api/cancel"))
        .header("Origin", "https://evil.example")
        .header(HEADER_UI_TOKEN, &token)
        .json(&json!({}))
        .send()
        .await
        .expect("evil origin");
    assert_eq!(evil_origin_res.status(), StatusCode::FORBIDDEN);

    cancel_server.cancel();
    let _ = server_handle.await;
    let _ = core.shutdown().await;
}

#[tokio::test]
async fn overlay_stop_button_approval_and_restart_resync_work_with_same_core() {
    let temp = TempDir::new().expect("tempdir");
    let port1 = allocate_ephemeral_loopback_port();
    let core1 = build_test_core(&temp, "test_overlay_flow_1.db", Duration::from_millis(300));

    let cfg1 = WebUiConfig {
        enabled: true,
        bind_addr: format!("127.0.0.1:{port1}"),
        static_dir: temp.path().join("ui"),
        token_path: temp.path().join("data").join("ui_token"),
        protocol_schema_path: temp.path().join("docs").join("ui_protocol.json"),
        owner_user_id: "018f0000-0000-7000-8000-000000000001".to_string(),
        max_body_bytes: 32_768,
        ws_send_queue_capacity: 32,
    };

    let owner_id = cfg1.parsed_owner_user_id().expect("owner_id");
    let adapter1 = WebUiAdapter::new(cfg1.clone(), core1.clone()).expect("create adapter1");
    let token1 = adapter1.token().to_string();
    let ui_state1 = adapter1.state().clone();

    let cancel_server1 = CancellationToken::new();
    let cancel_clone1 = cancel_server1.clone();
    let server_handle1 = tokio::spawn(async move {
        adapter1.run(cancel_clone1).await.expect("server1 run");
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let client = Client::builder().no_proxy().build().expect("http client");
    let base_url1 = format!("http://127.0.0.1:{port1}");

    // 1. Активный запрос и кнопка «Стоп» из оверлея (`Origin: http://tauri.localhost`)
    let req_id = RequestId::new_v7();
    ui_state1.ingest_ui_event(UiEvent::RequestAccepted {
        request: req_id,
        channel: Channel::Voice,
    });
    ui_state1.ingest_ui_event(UiEvent::RequestState {
        request: req_id,
        state: RequestState::Generating,
    });

    let stop_res: PostCancelResponse = client
        .post(format!("{base_url1}/api/cancel"))
        .header("Origin", "http://tauri.localhost")
        .header(HEADER_UI_TOKEN, &token1)
        .json(&json!({ "request_id": req_id.to_string() }))
        .send()
        .await
        .expect("overlay stop")
        .json()
        .await
        .expect("parse stop response");
    assert!(stop_res.cancelled);

    // 2. Карточка подтверждения и одноразовое одобрение из оверлея
    let op_id = OperationId::new_v7();
    let nonce = Uuid::now_v7();
    let args_val = json!({"message": "Тест подтверждения из оверлея"});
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
            effect_summary: "Отправка уведомления из оверлея".to_string(),
            ..ApprovalPreview::default()
        },
        None,
        Timestamp::now().checked_add(Duration::from_secs(120)).unwrap(),
        nonce,
    );
    let mut approval_rx = core1.approval_manager().register_pending(payload);
    ui_state1.ingest_ui_event(UiEvent::ApprovalRequested {
        operation: op_id,
        summary: "Отправка уведомления из оверлея".to_string(),
    });

    let approve_res = client
        .post(format!("{base_url1}/api/approval"))
        .header("Origin", "http://tauri.localhost")
        .header(HEADER_UI_TOKEN, &token1)
        .json(&json!({
            "operation_id": op_id.to_string(),
            "vote": ApprovalVote::Approve,
            "nonce": nonce.to_string(),
        }))
        .send()
        .await
        .expect("overlay approve");
    assert_eq!(approve_res.status(), StatusCode::OK);
    let approve_dto: PostApprovalResponse = approve_res.json().await.expect("parse approve");
    assert!(approve_dto.accepted);

    let decision = approval_rx.try_recv().expect("approval delivered");
    assert_eq!(decision.vote, ApprovalVote::Approve);

    // Повторное нажатие с тем же nonce из оверлея -> 409 Conflict
    let replay_res = client
        .post(format!("{base_url1}/api/approval"))
        .header("Origin", "http://tauri.localhost")
        .header(HEADER_UI_TOKEN, &token1)
        .json(&json!({
            "operation_id": op_id.to_string(),
            "vote": ApprovalVote::Approve,
            "nonce": nonce.to_string(),
        }))
        .send()
        .await
        .expect("overlay replay");
    assert_eq!(replay_res.status(), StatusCode::CONFLICT);

    // Останавливаем первый экземпляр сервера (имитация перезапуска jarvis.exe)
    ui_state1.ingest_ui_event(UiEvent::VoiceState {
        state: VoiceState::Speaking,
        at: Timestamp::now(),
    });
    cancel_server1.cancel();
    let _ = server_handle1.await;
    let _ = core1.shutdown().await;

    // 3. Запуск второго экземпляра `jarvis.exe` (переиспользует тот же `data/ui_token`)
    let port2 = allocate_ephemeral_loopback_port();
    let core2 = build_test_core(&temp, "test_overlay_flow_2.db", Duration::from_millis(50));
    let mut cfg2 = cfg1.clone();
    cfg2.bind_addr = format!("127.0.0.1:{port2}");

    let adapter2 = WebUiAdapter::new(cfg2, core2.clone()).expect("create adapter2");
    assert_eq!(adapter2.token(), token1);

    let cancel_server2 = CancellationToken::new();
    let cancel_clone2 = cancel_server2.clone();
    let server_handle2 = tokio::spawn(async move {
        adapter2.run(cancel_clone2).await.expect("server2 run");
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Оверлей переподключается и запрашивает GET /api/state с тем же токеном
    let base_url2 = format!("http://127.0.0.1:{port2}");
    let state_after_restart: ApiStateResponse = client
        .get(format!("{base_url2}/api/state"))
        .header("Origin", "http://tauri.localhost")
        .header(HEADER_UI_TOKEN, &token1)
        .send()
        .await
        .expect("get state after restart")
        .json()
        .await
        .expect("parse state after restart");
    assert_eq!(state_after_restart.v, 1);
    assert_eq!(state_after_restart.voice_state, "Standby");

    cancel_server2.cancel();
    let _ = server_handle2.await;
    let _ = core2.shutdown().await;
}