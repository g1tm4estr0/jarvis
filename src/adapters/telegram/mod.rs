// src/adapters/telegram/mod.rs
pub mod callbacks;
pub mod dispatcher;
pub mod formatting;
pub mod identity;

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::error::StorageError;

pub use callbacks::{
    ApprovalInlineButton, CallbackRegistration, TelegramApprovalCallbackManager,
    TelegramCallbackRecord,
};
pub use dispatcher::{TelegramAdapter, TelegramDispatchOutcome, TelegramUpdateDispatcher};
pub use formatting::{chunk_telegram_message, escape_html, format_response_html};
pub use identity::{
    extract_explicit_resume_ref, AuthorizeCallbackInput, AuthorizeMessageInput, AuthorizedTelegramContext,
    TelegramChatType, TelegramIdentityGuard,
};

pub const ADAPTER_NAME_TELEGRAM: &str = "telegram";
pub const CHECKPOINT_KEY_LAST_UPDATE_ID: &str = "last_update_id";
pub const TELEGRAM_MAX_MESSAGE_CHARS: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TelegramConfig {
    pub enabled: bool,
    pub api_base_url: String,
    pub allowed_user_ids: Vec<i64>,
    pub allowed_chat_ids: Vec<i64>,
    pub allow_group_chats: bool,
    pub owner_internal_user_id: String,
    pub poll_timeout_secs: u64,
    pub request_timeout_ms: u64,
    pub max_messages_per_minute: u32,
    pub approval_callback_ttl_secs: u64,
    pub keyring_service: String,
    pub keyring_account: String,
    pub proactive_notifications_enabled: bool,
}

impl Default for TelegramConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            api_base_url: "https://api.telegram.org".to_string(),
            allowed_user_ids: Vec::new(),
            allowed_chat_ids: Vec::new(),
            allow_group_chats: false,
            owner_internal_user_id: "018f0000-0000-7000-8000-000000000001".to_string(),
            poll_timeout_secs: 20,
            request_timeout_ms: 10_000,
            max_messages_per_minute: 30,
            approval_callback_ttl_secs: 300,
            keyring_service: "jarvis".to_string(),
            keyring_account: "telegram_bot_token".to_string(),
            proactive_notifications_enabled: true,
        }
    }
}

impl TelegramConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.api_base_url.trim().is_empty()
            || !(self.api_base_url.starts_with("https://")
                || self.api_base_url.starts_with("http://"))
        {
            return Err("telegram.api_base_url must start with http:// or https://".to_string());
        }
        if self.enabled && (self.allowed_user_ids.is_empty() || self.allowed_chat_ids.is_empty()) {
            return Err(
                "telegram.allowed_user_ids and telegram.allowed_chat_ids must not be empty when telegram.enabled = true"
                    .to_string(),
            );
        }
        if self.request_timeout_ms == 0
            || self.max_messages_per_minute == 0
            || self.approval_callback_ttl_secs == 0
        {
            return Err(
                "telegram timeouts, rate limits, and callback TTL must be > 0".to_string(),
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgIncomingMessage {
    pub message_id: i64,
    pub from_user_id: i64,
    pub from_username: Option<String>,
    pub chat_id: i64,
    pub chat_type: TelegramChatType,
    pub text: Option<String>,
    pub date_utc: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgIncomingCallbackQuery {
    pub callback_query_id: String,
    pub from_user_id: i64,
    pub from_username: Option<String>,
    pub chat_id: i64,
    pub chat_type: TelegramChatType,
    pub message_id: Option<i64>,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TgUpdateKind {
    Message(TgIncomingMessage),
    CallbackQuery(TgIncomingCallbackQuery),
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgUpdate {
    pub update_id: i64,
    pub kind: TgUpdateKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgSentMessage {
    pub chat_id: i64,
    pub message_id: i64,
}

pub trait TelegramBotTransport: Send + Sync {
    fn get_updates<'a>(
        &'a self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<TgUpdate>, TelegramError>> + Send + 'a>>;

    fn send_html_message<'a>(
        &'a self,
        chat_id: i64,
        html_text: &'a str,
        inline_buttons: &'a [ApprovalInlineButton],
    ) -> Pin<Box<dyn Future<Output = Result<TgSentMessage, TelegramError>> + Send + 'a>>;

    fn disable_message_buttons<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        status_note_html: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>>;

    fn answer_callback_query<'a>(
        &'a self,
        callback_query_id: &'a str,
        text: &'a str,
        show_alert: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>>;
}

#[derive(Debug, Error)]
pub enum TelegramError {
    #[error("unauthorized telegram actor: {0}")]
    Unauthorized(String),
    #[error("rate limit exceeded: retry after {retry_after_ms} ms")]
    RateLimited { retry_after_ms: u64 },
    #[error("invalid or expired approval callback: {0}")]
    InvalidCallback(String),
    #[error("bot token missing (configure Windows Credential Manager or JARVIS_TELEGRAM_BOT_TOKEN)")]
    MissingBotToken,
    #[error("proactive telegram notifications are disabled by policy")]
    ProactiveNotificationsDisabled,
    #[error("telegram transport error: {0}")]
    Transport(String),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
}