// src/adapters/web_ui/handlers.rs
use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use jiff::Timestamp;
use serde_json::json;
use tokio::sync::broadcast;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::services::ServeDir;
use uuid::Uuid;

use crate::adapters::web_ui::protocol::{
    PostApprovalRequest, PostApprovalResponse, PostCancelRequest, PostCancelResponse,
    PostMessageRequest, PostMessageResponse, PostTrainingModeRequest,
};
use crate::adapters::web_ui::security::{
    inject_bootstrap_token_into_html, is_tauri_overlay_origin, verify_host_header,
    verify_origin_header, verify_same_origin_navigation, verify_ui_token,
};
use crate::adapters::web_ui::state::WebUiRuntimeState;
use crate::adapters::web_ui::WebUiError;
use crate::core::events::{SystemLevel, UiEvent};
use crate::core::request::{
    CancelTarget, Channel, InboundMessage, OperationId, RequestId, SessionId,
};
use crate::error::CoreError;
use crate::security::approvals::{ApprovalChannelSource, ApprovalDecision};

const FALLBACK_INDEX_HTML: &str = r#"<!doctype html>
<html lang="ru">
  <head>
    <meta charset="UTF-8" />
    <meta name="jarvis-ui-token" content="" />
    <title>JARVIS — Голосовой интерфейс</title>
  </head>
  <body>
    <div id="app"></div>
    <script type="module" src="/src/main.js"></script>
  </body>
</html>"#;

/// Собирает маршрутизатор `axum` со всеми проверками Host/Origin/Token и раздачей статики `ui/`.
pub fn build_web_ui_router(state: Arc<WebUiRuntimeState>) -> Router {
    let max_body = state.max_body_bytes();
    let static_dir = state.static_dir().clone();

    Router::new()
        .route("/", get(handle_index_html))
        .route("/index.html", get(handle_index_html))
        .route("/api/state", get(handle_get_state))
        .route("/api/message", post(handle_post_message))
        .route("/api/cancel", post(handle_post_cancel))
        .route("/api/approval", post(handle_post_approval))
        .route("/api/training", post(handle_post_training))
        .route("/ws", get(handle_ws_upgrade))
        .fallback_service(ServeDir::new(static_dir))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            enforce_host_and_security_headers,
        ))
        .layer(RequestBodyLimitLayer::new(max_body))
        .with_state(state)
}

async fn enforce_host_and_security_headers(
    State(state): State<Arc<WebUiRuntimeState>>,
    req: Request,
    next: Next,
) -> Response {
    if let Err(err) = verify_host_header(req.headers(), state.security().port) {
        return map_security_error(err);
    }

    let maybe_tauri_origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|o| is_tauri_overlay_origin(o))
        .map(str::to_string);

    // Обработка preflight OPTIONS строго для локального окна Tauri v2 (`tauri.localhost`),
    // чтобы чужие сайты в браузере по-прежнему не получали никаких CORS-заголовков (п. 3 `6.5.md`).
    if req.method() == Method::OPTIONS {
        if let Some(ref origin) = maybe_tauri_origin {
            let mut resp = StatusCode::NO_CONTENT.into_response();
            attach_tauri_overlay_headers(resp.headers_mut(), origin);
            return resp;
        }
        return map_security_error(WebUiError::ForbiddenOrigin);
    }

    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Some(ref origin) = maybe_tauri_origin {
        attach_tauri_overlay_headers(headers, origin);
    }
    response
}

fn attach_tauri_overlay_headers(headers: &mut HeaderMap, tauri_origin: &str) {
    if let Ok(val) = HeaderValue::from_str(tauri_origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type, x-ui-token, authorization"),
    );
}

async fn handle_index_html(
    State(state): State<Arc<WebUiRuntimeState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = verify_same_origin_navigation(&headers, state.security().port) {
        return map_security_error(err);
    }

    let index_path = state.static_dir().join("index.html");
    let raw_html = fs::read_to_string(&index_path)
        .unwrap_or_else(|_| FALLBACK_INDEX_HTML.to_string());
    let html_with_token =
        inject_bootstrap_token_into_html(&raw_html, &state.security().expected_token);

    let mut resp = (StatusCode::OK, html_with_token).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate"),
    );
    resp
}

async fn handle_get_state(
    State(state): State<Arc<WebUiRuntimeState>>,
    headers: HeaderMap,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        if let Err(err) = verify_origin_header(&headers, state.security().port) {
            return map_security_error(err);
        }
    }
    if let Err(err) = verify_ui_token(&headers, None, &state.security().expected_token) {
        return map_security_error(err);
    }

    (StatusCode::OK, Json(state.snapshot_state())).into_response()
}

async fn handle_post_message(
    State(state): State<Arc<WebUiRuntimeState>>,
    headers: HeaderMap,
    Json(payload): Json<PostMessageRequest>,
) -> Response {
    if let Err(err) = verify_post_request(&headers, &state) {
        return map_security_error(err);
    }

    let trimmed = payload.text.trim();
    if trimmed.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "message text must not be empty");
    }

    let session = match payload.session_id.as_deref() {
        Some(raw) if !raw.trim().is_empty() => match Uuid::parse_str(raw.trim()) {
            Ok(id) => Some(SessionId::from_uuid(id)),
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid session_id UUID"),
        },
        _ => None,
    };

    let inbound = InboundMessage {
        channel: Channel::WebUi,
        user: state.owner_user_id(),
        session,
        text: trimmed.to_string(),
        raw_text: None,
        voice: None,
        received_at: Timestamp::now(),
    };

    match state.core().submit(inbound).await {
        Ok(handle) => {
            state.record_outbound_user_message(handle.id, trimmed.to_string());
            (
                StatusCode::OK,
                Json(PostMessageResponse {
                    request_id: handle.id.to_string(),
                    state: "queued".to_string(),
                }),
            )
                .into_response()
        }
        Err(CoreError::QueueOverloaded { .. }) | Err(CoreError::ResourceRejected(_)) => {
            json_error(StatusCode::TOO_MANY_REQUESTS, "core queue is overloaded")
        }
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

async fn handle_post_cancel(
    State(state): State<Arc<WebUiRuntimeState>>,
    headers: HeaderMap,
    body: Option<Json<PostCancelRequest>>,
) -> Response {
    if let Err(err) = verify_post_request(&headers, &state) {
        return map_security_error(err);
    }

    let req = body.map(|Json(v)| v).unwrap_or_default();
    let (target, label) = if let Some(req_str) = req.request_id.as_deref() {
        match Uuid::parse_str(req_str.trim()) {
            Ok(uuid) => {
                let id = RequestId::from_uuid(uuid);
                (CancelTarget::Request(id), format!("request:{id}"))
            }
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid request_id UUID"),
        }
    } else if let Some(op_str) = req.operation_id.as_deref() {
        match Uuid::parse_str(op_str.trim()) {
            Ok(uuid) => {
                let id = OperationId::from_uuid(uuid);
                (CancelTarget::Operation(id), format!("operation:{id}"))
            }
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid operation_id UUID"),
        }
    } else {
        let user_id = state.owner_user_id();
        (
            CancelTarget::CurrentInteractive(user_id),
            format!("current_interactive:{user_id}"),
        )
    };

    state.core().cancel(target);

    (
        StatusCode::OK,
        Json(PostCancelResponse {
            cancelled: true,
            target: label,
        }),
    )
        .into_response()
}

async fn handle_post_approval(
    State(state): State<Arc<WebUiRuntimeState>>,
    headers: HeaderMap,
    Json(payload): Json<PostApprovalRequest>,
) -> Response {
    if let Err(err) = verify_post_request(&headers, &state) {
        return map_security_error(err);
    }

    let op_uuid = match Uuid::parse_str(payload.operation_id.trim()) {
        Ok(id) => id,
        Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid operation_id UUID"),
    };
    let nonce_uuid = match Uuid::parse_str(payload.nonce.trim()) {
        Ok(id) => id,
        Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid approval nonce UUID"),
    };

    let operation_id = OperationId::from_uuid(op_uuid);
    let decision = ApprovalDecision::new(
        operation_id,
        state.owner_user_id(),
        payload.vote,
        nonce_uuid,
        Timestamp::now(),
    );

    match state
        .core()
        .decide_approval_with_source(decision, ApprovalChannelSource::WebOrOverlayButton)
        .await
    {
        Ok(()) => {
            state.remove_pending_approval(operation_id);
            (
                StatusCode::OK,
                Json(PostApprovalResponse {
                    operation_id: operation_id.to_string(),
                    vote: payload.vote,
                    accepted: true,
                }),
            )
                .into_response()
        }
        Err(CoreError::ApprovalsUnavailable) => {
            json_error(StatusCode::CONFLICT, "pending approval not found or unavailable")
        }
        Err(CoreError::ResourceRejected(reason)) => {
            state.remove_pending_approval(operation_id);
            json_error(StatusCode::CONFLICT, &reason)
        }
        Err(err) => json_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

async fn handle_post_training(
    State(state): State<Arc<WebUiRuntimeState>>,
    headers: HeaderMap,
    Json(payload): Json<PostTrainingModeRequest>,
) -> Response {
    if let Err(err) = verify_post_request(&headers, &state) {
        return map_security_error(err);
    }

    let _ = state.set_training_mode(payload.active);
    (StatusCode::OK, Json(state.snapshot_state())).into_response()
}

async fn handle_ws_upgrade(
    State(state): State<Arc<WebUiRuntimeState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(err) = verify_origin_header(&headers, state.security().port) {
        return map_security_error(err);
    }
    let query_token = params.get("token").map(String::as_str);
    if let Err(err) = verify_ui_token(&headers, query_token, &state.security().expected_token) {
        return map_security_error(err);
    }

    let state_for_ws = state.clone();
    ws.on_upgrade(move |socket| run_ws_client_loop(socket, state_for_ws))
}

async fn run_ws_client_loop(mut socket: WebSocket, state: Arc<WebUiRuntimeState>) {
    let mut rx = state.subscribe_ws();
    loop {
        tokio::select! {
            recv_res = rx.recv() => {
                match recv_res {
                    Ok(envelope) => {
                        if let Ok(json_text) = serde_json::to_string(&envelope) {
                            if socket.send(Message::Text(json_text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        let _ = state.ingest_ui_event(UiEvent::System {
                            level: SystemLevel::Warn,
                            message: format!("ws_lagged:{skipped}"),
                        });
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            client_msg = socket.recv() => {
                match client_msg {
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

fn verify_post_request(
    headers: &HeaderMap,
    state: &Arc<WebUiRuntimeState>,
) -> Result<(), WebUiError> {
    verify_host_header(headers, state.security().port)?;
    verify_origin_header(headers, state.security().port)?;
    verify_ui_token(headers, None, &state.security().expected_token)?;
    Ok(())
}

fn map_security_error(err: WebUiError) -> Response {
    match err {
        WebUiError::ForbiddenHost => {
            json_error(StatusCode::FORBIDDEN, "forbidden Host header (DNS rebinding guard)")
        }
        WebUiError::ForbiddenOrigin => {
            json_error(StatusCode::FORBIDDEN, "forbidden Origin header")
        }
        WebUiError::UnauthorizedToken => {
            json_error(StatusCode::UNAUTHORIZED, "missing or invalid ui_token")
        }
        other => json_error(StatusCode::BAD_REQUEST, &other.to_string()),
    }
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}