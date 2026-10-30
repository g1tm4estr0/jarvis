// src/adapters/web_ui/mod.rs
pub mod handlers;
pub mod protocol;
pub mod security;
pub mod state;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::info;
use uuid::Uuid;

use crate::core::request::UserId;
use crate::core::CoreHandle;
use crate::error::CoreError;

pub use handlers::build_web_ui_router;
pub use protocol::{
    generate_ui_protocol_schema_json, write_ui_protocol_schema_file, ApiStateResponse,
    PostApprovalRequest, PostApprovalResponse, PostCancelRequest, PostCancelResponse,
    PostMessageRequest, PostMessageResponse, PostTrainingModeRequest, UiActiveRequestDto,
    UiApprovalCardDto, UiJobSummaryDto, UiProtocolSchema, UiResponseSegmentDto,
    UiServiceStatusDto, UiSourceCitationDto, UiWakeIndicatorDto, WsEventEnvelope, WsEventPayload,
    UI_PROTOCOL_VERSION,
};
pub use security::{
    inject_bootstrap_token_into_html, verify_host_header, verify_origin_header, verify_ui_token,
    UiSecurityConfig, UiTokenStore, HEADER_UI_TOKEN,
};
pub use state::{ServiceHealthSnapshot, WebUiRuntimeState};

pub const ADAPTER_NAME_WEB_UI: &str = "web_ui";
pub const DEFAULT_WEB_UI_BIND_ADDR: &str = "127.0.0.1:8765";
pub const DEFAULT_WEB_UI_STATIC_DIR: &str = "ui";
pub const DEFAULT_WEB_UI_TOKEN_PATH: &str = "data/ui_token";
pub const DEFAULT_UI_PROTOCOL_SCHEMA_PATH: &str = "docs/ui_protocol.json";
pub const DEFAULT_OWNER_USER_ID: &str = "018f0000-0000-7000-8000-000000000001";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WebUiConfig {
    pub enabled: bool,
    pub bind_addr: String,
    pub static_dir: PathBuf,
    pub token_path: PathBuf,
    pub protocol_schema_path: PathBuf,
    pub owner_user_id: String,
    pub max_body_bytes: usize,
    pub ws_send_queue_capacity: usize,
}

impl Default for WebUiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: DEFAULT_WEB_UI_BIND_ADDR.to_string(),
            static_dir: PathBuf::from(DEFAULT_WEB_UI_STATIC_DIR),
            token_path: PathBuf::from(DEFAULT_WEB_UI_TOKEN_PATH),
            protocol_schema_path: PathBuf::from(DEFAULT_UI_PROTOCOL_SCHEMA_PATH),
            owner_user_id: DEFAULT_OWNER_USER_ID.to_string(),
            max_body_bytes: 65_536,
            ws_send_queue_capacity: 128,
        }
    }
}

impl WebUiConfig {
    pub fn validate(&self) -> Result<(), String> {
        let addr = self
            .parsed_socket_addr()
            .map_err(|e| e.to_string())?;
        if !addr.ip().is_loopback() {
            return Err(format!(
                "web_ui.bind_addr '{}' must resolve to a loopback IP (127.0.0.1)",
                self.bind_addr
            ));
        }
        if addr.port() == 0 {
            return Err("web_ui.bind_addr port must be > 0".to_string());
        }
        if self.static_dir.as_os_str().is_empty() {
            return Err("web_ui.static_dir must not be empty".to_string());
        }
        if self.token_path.as_os_str().is_empty() {
            return Err("web_ui.token_path must not be empty".to_string());
        }
        if self.protocol_schema_path.as_os_str().is_empty() {
            return Err("web_ui.protocol_schema_path must not be empty".to_string());
        }
        self.parsed_owner_user_id()
            .map_err(|e| e.to_string())?;
        if self.max_body_bytes == 0 {
            return Err("web_ui.max_body_bytes must be > 0".to_string());
        }
        if self.ws_send_queue_capacity == 0 {
            return Err("web_ui.ws_send_queue_capacity must be > 0".to_string());
        }
        Ok(())
    }

    pub fn parsed_socket_addr(&self) -> Result<SocketAddr, WebUiError> {
        let raw = self.bind_addr.trim();
        if let Some(port_str) = raw.strip_prefix("localhost:") {
            let port: u16 = port_str.parse().map_err(|_| {
                WebUiError::InvalidConfig(format!("invalid port in bind_addr '{raw}'"))
            })?;
            return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
        }
        let addr: SocketAddr = raw.parse().map_err(|_| {
            WebUiError::InvalidConfig(format!("invalid socket address '{raw}'"))
        })?;
        if !addr.ip().is_loopback() {
            return Err(WebUiError::NonLoopbackBind(raw.to_string()));
        }
        Ok(addr)
    }

    pub fn parsed_owner_user_id(&self) -> Result<UserId, WebUiError> {
        let uuid = Uuid::parse_str(self.owner_user_id.trim()).map_err(|e| {
            WebUiError::InvalidConfig(format!("invalid owner_user_id UUID: {e}"))
        })?;
        Ok(UserId::from_uuid(uuid))
    }
}

#[derive(Debug, Error)]
pub enum WebUiError {
    #[error("web_ui bind address '{0}' must be loopback (127.0.0.1 or localhost)")]
    NonLoopbackBind(String),
    #[error("invalid web_ui configuration: {0}")]
    InvalidConfig(String),
    #[error("failed to initialize or read ui_token at '{path}': {reason}")]
    TokenIo { path: String, reason: String },
    #[error("forbidden host header")]
    ForbiddenHost,
    #[error("forbidden origin header")]
    ForbiddenOrigin,
    #[error("missing or invalid ui_token")]
    UnauthorizedToken,
    #[error("core error: {0}")]
    Core(#[from] CoreError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub struct WebUiAdapter {
    config: WebUiConfig,
    token_store: UiTokenStore,
    state: Arc<WebUiRuntimeState>,
}

impl WebUiAdapter {
    pub fn new(config: WebUiConfig, core: CoreHandle) -> Result<Self, WebUiError> {
        config.validate().map_err(WebUiError::InvalidConfig)?;
        let socket_addr = config.parsed_socket_addr()?;
        let owner_user_id = config.parsed_owner_user_id()?;
        let token_store = UiTokenStore::load_or_create(&config.token_path)?;

        if !config.protocol_schema_path.as_os_str().is_empty() {
            let _ = write_ui_protocol_schema_file(&config.protocol_schema_path);
        }

        let security = UiSecurityConfig {
            port: socket_addr.port(),
            expected_token: token_store.token().to_string(),
        };

        let state = WebUiRuntimeState::new(
            core,
            security,
            owner_user_id,
            config.static_dir.clone(),
            config.max_body_bytes,
            config.ws_send_queue_capacity,
        );

        Ok(Self {
            config,
            token_store,
            state,
        })
    }

    pub fn token(&self) -> &str {
        self.token_store.token()
    }

    pub fn state(&self) -> &Arc<WebUiRuntimeState> {
        &self.state
    }

    pub fn router(&self) -> Router {
        build_web_ui_router(self.state.clone())
    }

    /// Запускает HTTP/WS-сервер axum строго на loopback-сокете до срабатывания `cancel_token`.
    pub async fn run(self, cancel_token: CancellationToken) -> Result<(), WebUiError> {
        let addr = self.config.parsed_socket_addr()?;
        if !addr.ip().is_loopback() {
            return Err(WebUiError::NonLoopbackBind(addr.to_string()));
        }

        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        info!(
            adapter = ADAPTER_NAME_WEB_UI,
            bind = %local_addr,
            static_dir = %self.config.static_dir.display(),
            "Web UI server listening on loopback"
        );

        let router = build_web_ui_router(self.state.clone());
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                cancel_token.cancelled().await;
            })
            .await?;

        Ok(())
    }
}