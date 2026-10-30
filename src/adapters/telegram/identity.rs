// src/adapters/telegram/identity.rs
use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::adapters::telegram::{TelegramConfig, TelegramError};
use crate::core::request::{RequestId, SessionId, UserId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramChatType {
    Private,
    Group,
    Supergroup,
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizeMessageInput {
    pub telegram_user_id: i64,
    pub telegram_username: Option<String>,
    pub telegram_chat_id: i64,
    pub chat_type: TelegramChatType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizeCallbackInput {
    pub telegram_user_id: i64,
    pub telegram_username: Option<String>,
    pub telegram_chat_id: i64,
    pub chat_type: TelegramChatType,
    pub expected_telegram_user_id: i64,
    pub expected_telegram_chat_id: i64,
    pub expected_internal_user_id: UserId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedTelegramContext {
    pub internal_user_id: UserId,
    pub telegram_user_id: i64,
    pub telegram_chat_id: i64,
    pub session_id: SessionId,
    pub resumed_from_request: Option<RequestId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplicitResumeRef {
    Session(SessionId),
    Request {
        request_id: RequestId,
        derived_session: SessionId,
    },
}

/// Извлекает явную ссылку на продолжение задачи между каналами (п. 2 `6.md`):
/// поддерживает префиксы `/resume ses:<uuid>`, `/resume req:<uuid>`, `resume:ses:<uuid>`, `resume:req:<uuid>`.
/// Никогда не сливает сообщения между каналами неявно без ссылки.
pub fn extract_explicit_resume_ref(raw_text: &str) -> (Option<ExplicitResumeRef>, String) {
    let trimmed = raw_text.trim();
    let without_cmd = if let Some(rest) = trimmed.strip_prefix("/resume") {
        rest.trim_start()
    } else {
        trimmed
    };

    let mut tokens = without_cmd.splitn(2, char::is_whitespace);
    let first = tokens.next().unwrap_or_default();
    let remainder = tokens.next().unwrap_or_default().trim();

    let normalized_token = first.strip_prefix("resume:").unwrap_or(first);

    if let Some(ses_str) = normalized_token.strip_prefix("ses:") {
        if let Ok(uuid) = Uuid::parse_str(ses_str) {
            let cleaned = if remainder.is_empty() {
                "Продолжи задачу в указанной сессии".to_string()
            } else {
                remainder.to_string()
            };
            return (
                Some(ExplicitResumeRef::Session(SessionId::from_uuid(uuid))),
                cleaned,
            );
        }
    }

    if let Some(req_str) = normalized_token.strip_prefix("req:") {
        if let Ok(uuid) = Uuid::parse_str(req_str) {
            let cleaned = if remainder.is_empty() {
                format!("Продолжи задачу по запросу req:{uuid}")
            } else {
                remainder.to_string()
            };
            return (
                Some(ExplicitResumeRef::Request {
                    request_id: RequestId::from_uuid(uuid),
                    derived_session: SessionId::from_uuid(uuid),
                }),
                cleaned,
            );
        }
    }

    (None, trimmed.to_string())
}

/// Проверяет Telegram identity (п. 1 `6.md`):
/// - только разрешённый числовой `telegram_user_id`;
/// - только разрешённый числовой `telegram_chat_id`;
/// - по умолчанию только `TelegramChatType::Private`;
/// - `@username` полностью игнорируется для авторизации;
/// - привязывает диалог к внутреннему `UserId` и управляет сессиями.
pub struct TelegramIdentityGuard {
    config: TelegramConfig,
    owner_user_id: UserId,
    chat_sessions: Mutex<HashMap<(UserId, i64), SessionId>>,
}

impl TelegramIdentityGuard {
    pub fn new(config: TelegramConfig) -> Result<Self, TelegramError> {
        let owner_uuid = Uuid::parse_str(config.owner_internal_user_id.trim()).map_err(|e| {
            TelegramError::Unauthorized(format!(
                "invalid owner_internal_user_id UUID '{}': {e}",
                config.owner_internal_user_id
            ))
        })?;
        Ok(Self {
            config,
            owner_user_id: UserId::from_uuid(owner_uuid),
            chat_sessions: Mutex::new(HashMap::new()),
        })
    }

    pub fn owner_user_id(&self) -> UserId {
        self.owner_user_id
    }

    fn verify_chat_type(&self, chat_type: TelegramChatType) -> Result<(), TelegramError> {
        match chat_type {
            TelegramChatType::Private => Ok(()),
            TelegramChatType::Group | TelegramChatType::Supergroup if self.config.allow_group_chats => {
                Ok(())
            }
            TelegramChatType::Group | TelegramChatType::Supergroup => {
                Err(TelegramError::Unauthorized(
                    "non-private chat rejected (only private chats are allowed by policy)".to_string(),
                ))
            }
            TelegramChatType::Channel => Err(TelegramError::Unauthorized(
                "broadcast channels are never allowed for interactive control".to_string(),
            )),
        }
    }

    fn verify_user_and_chat(
        &self,
        telegram_user_id: i64,
        telegram_chat_id: i64,
    ) -> Result<UserId, TelegramError> {
        if !self.config.allowed_user_ids.contains(&telegram_user_id) {
            return Err(TelegramError::Unauthorized(format!(
                "telegram user_id {telegram_user_id} is not in allowed_user_ids (username is never trusted)"
            )));
        }
        if !self.config.allowed_chat_ids.contains(&telegram_chat_id) {
            return Err(TelegramError::Unauthorized(format!(
                "telegram chat_id {telegram_chat_id} is not in allowed_chat_ids"
            )));
        }
        Ok(self.owner_user_id)
    }

    pub fn authorize_message(
        &self,
        input: &AuthorizeMessageInput,
        explicit_resume: Option<&ExplicitResumeRef>,
    ) -> Result<AuthorizedTelegramContext, TelegramError> {
        self.verify_chat_type(input.chat_type)?;
        let internal_user_id =
            self.verify_user_and_chat(input.telegram_user_id, input.telegram_chat_id)?;

        let mut sessions = self
            .chat_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = (internal_user_id, input.telegram_chat_id);

        let (session_id, resumed_from_request) = match explicit_resume {
            Some(ExplicitResumeRef::Session(ses)) => {
                sessions.insert(key, *ses);
                (*ses, None)
            }
            Some(ExplicitResumeRef::Request {
                request_id,
                derived_session,
            }) => {
                sessions.insert(key, *derived_session);
                (*derived_session, Some(*request_id))
            }
            None => {
                let ses = *sessions.entry(key).or_insert_with(SessionId::new_v7);
                (ses, None)
            }
        };

        Ok(AuthorizedTelegramContext {
            internal_user_id,
            telegram_user_id: input.telegram_user_id,
            telegram_chat_id: input.telegram_chat_id,
            session_id,
            resumed_from_request,
        })
    }

    pub fn authorize_callback(
        &self,
        input: &AuthorizeCallbackInput,
    ) -> Result<UserId, TelegramError> {
        self.verify_chat_type(input.chat_type)?;
        let internal_user_id =
            self.verify_user_and_chat(input.telegram_user_id, input.telegram_chat_id)?;

        if input.telegram_user_id != input.expected_telegram_user_id {
            return Err(TelegramError::Unauthorized(format!(
                "callback_query sender {} does not match operation owner {}",
                input.telegram_user_id, input.expected_telegram_user_id
            )));
        }
        if input.telegram_chat_id != input.expected_telegram_chat_id {
            return Err(TelegramError::Unauthorized(format!(
                "callback_query chat_id {} does not match operation chat_id {}",
                input.telegram_chat_id, input.expected_telegram_chat_id
            )));
        }
        if internal_user_id != input.expected_internal_user_id {
            return Err(TelegramError::Unauthorized(
                "internal UserId mismatch for callback_query".to_string(),
            ));
        }

        Ok(internal_user_id)
    }
}