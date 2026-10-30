// src/adapters/telegram/callbacks.rs
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::adapters::telegram::identity::{
    AuthorizeCallbackInput, TelegramChatType, TelegramIdentityGuard,
};
use crate::adapters::telegram::TelegramError;
use crate::core::request::{OperationId, UserId};
use crate::core::CoreHandle;
use crate::error::StorageError;
use crate::security::approvals::{ApprovalChannelSource, ApprovalDecision, ApprovalVote};
use crate::storage::db::StorageDb;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalInlineButton {
    pub text: String,
    /// Непрозрачная короткая ссылка вида `cb_a:<uuid>` или `cb_r:<uuid>` (<= 41 байт, без секретов и без payload).
    pub callback_data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramCallbackRecord {
    pub callback_id: String,
    pub operation_id: OperationId,
    pub user_id: UserId,
    pub telegram_user_id: i64,
    pub telegram_chat_id: i64,
    pub telegram_message_id: Option<i64>,
    pub approval_nonce: Uuid,
    pub expires_at_utc: i64,
    pub used_at_utc: Option<i64>,
    pub vote_applied: Option<ApprovalVote>,
    pub created_at_utc: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackRegistration {
    pub callback_id: String,
    pub buttons: Vec<ApprovalInlineButton>,
    pub expires_at_utc: i64,
}

/// Управляет жизненным циклом inline-кнопок подтверждения в Telegram (п. 3 `6.md`):
/// - в `callback_data` передаётся только непрозрачный UUID записи (`cb_a:<id>` / `cb_r:<id>`);
/// - проверяется точный `telegram_user_id`, `telegram_chat_id`, `UserId`, `OperationId`, TTL и одноразовость;
/// - после первого валидного нажатия запись атомарно помечается `used_at_utc`, защищая от двойного клика.
#[derive(Clone)]
pub struct TelegramApprovalCallbackManager {
    storage: StorageDb,
    ttl_secs: u64,
}

impl TelegramApprovalCallbackManager {
    pub fn new(storage: StorageDb, ttl_secs: u64) -> Self {
        Self {
            storage,
            ttl_secs: ttl_secs.max(5),
        }
    }

    pub async fn register_approval_card(
        &self,
        operation_id: OperationId,
        user_id: UserId,
        telegram_user_id: i64,
        telegram_chat_id: i64,
        approval_nonce: Uuid,
        now_utc: i64,
    ) -> Result<CallbackRegistration, TelegramError> {
        let callback_id = Uuid::now_v7().to_string();
        let expires_at_utc = now_utc.saturating_add(self.ttl_secs as i64);

        let cb_id_db = callback_id.clone();
        let op_str = operation_id.to_string();
        let usr_str = user_id.to_string();
        let nonce_str = approval_nonce.to_string();

        self.storage
            .execute_write(move |tx| {
                tx.execute(
                    "INSERT INTO telegram_approval_callbacks (
                        callback_id, operation_id, user_id, telegram_user_id, telegram_chat_id,
                        telegram_message_id, approval_nonce, expires_at_utc, used_at_utc,
                        vote_applied, created_at_utc
                    ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, NULL, NULL, ?8)",
                    params![
                        cb_id_db,
                        op_str,
                        usr_str,
                        telegram_user_id,
                        telegram_chat_id,
                        nonce_str,
                        expires_at_utc,
                        now_utc
                    ],
                )?;
                Ok(())
            })
            .await?;

        let buttons = vec![
            ApprovalInlineButton {
                text: "Подтвердить".to_string(),
                callback_data: format!("cb_a:{callback_id}"),
            },
            ApprovalInlineButton {
                text: "Отклонить".to_string(),
                callback_data: format!("cb_r:{callback_id}"),
            },
        ];

        Ok(CallbackRegistration {
            callback_id,
            buttons,
            expires_at_utc,
        })
    }

    pub async fn bind_sent_message_id(
        &self,
        callback_id: &str,
        telegram_message_id: i64,
    ) -> Result<(), TelegramError> {
        let cb_id = callback_id.to_string();
        self.storage
            .execute_write(move |tx| {
                tx.execute(
                    "UPDATE telegram_approval_callbacks
                     SET telegram_message_id = ?2
                     WHERE callback_id = ?1",
                    params![cb_id, telegram_message_id],
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub fn parse_callback_data(data: &str) -> Result<(String, ApprovalVote), TelegramError> {
        let trimmed = data.trim();
        let (vote, id_part) = if let Some(rest) = trimmed.strip_prefix("cb_a:") {
            (ApprovalVote::Approve, rest)
        } else if let Some(rest) = trimmed.strip_prefix("cb_r:") {
            (ApprovalVote::Reject, rest)
        } else {
            return Err(TelegramError::InvalidCallback(
                "unrecognized callback_data prefix".to_string(),
            ));
        };

        let parsed_uuid = Uuid::parse_str(id_part).map_err(|_| {
            TelegramError::InvalidCallback("callback_id is not a valid UUID".to_string())
        })?;
        Ok((parsed_uuid.to_string(), vote))
    }

    pub async fn get_record(
        &self,
        callback_id: &str,
    ) -> Result<Option<TelegramCallbackRecord>, TelegramError> {
        let cb_id = callback_id.to_string();
        self.storage
            .execute_read(move |conn| {
                let row_opt = conn
                    .query_row(
                        "SELECT callback_id, operation_id, user_id, telegram_user_id,
                                telegram_chat_id, telegram_message_id, approval_nonce,
                                expires_at_utc, used_at_utc, vote_applied, created_at_utc
                         FROM telegram_approval_callbacks
                         WHERE callback_id = ?1",
                        params![cb_id],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, i64>(4)?,
                                row.get::<_, Option<i64>>(5)?,
                                row.get::<_, String>(6)?,
                                row.get::<_, i64>(7)?,
                                row.get::<_, Option<i64>>(8)?,
                                row.get::<_, Option<String>>(9)?,
                                row.get::<_, i64>(10)?,
                            ))
                        },
                    )
                    .optional()?;

                let Some((
                    cid,
                    op_s,
                    usr_s,
                    tg_uid,
                    tg_cid,
                    tg_mid,
                    nonce_s,
                    exp,
                    used,
                    vote_s,
                    created,
                )) = row_opt
                else {
                    return Ok(None);
                };

                let op_uuid = Uuid::parse_str(&op_s)
                    .map_err(|e| StorageError::Conflict(format!("invalid operation_id: {e}")))?;
                let usr_uuid = Uuid::parse_str(&usr_s)
                    .map_err(|e| StorageError::Conflict(format!("invalid user_id: {e}")))?;
                let nonce_uuid = Uuid::parse_str(&nonce_s)
                    .map_err(|e| StorageError::Conflict(format!("invalid approval_nonce: {e}")))?;
                let vote_applied = match vote_s.as_deref() {
                    Some("approve") => Some(ApprovalVote::Approve),
                    Some("reject") => Some(ApprovalVote::Reject),
                    _ => None,
                };

                Ok(Some(TelegramCallbackRecord {
                    callback_id: cid,
                    operation_id: OperationId::from_uuid(op_uuid),
                    user_id: UserId::from_uuid(usr_uuid),
                    telegram_user_id: tg_uid,
                    telegram_chat_id: tg_cid,
                    telegram_message_id: tg_mid,
                    approval_nonce: nonce_uuid,
                    expires_at_utc: exp,
                    used_at_utc: used,
                    vote_applied,
                    created_at_utc: created,
                }))
            })
            .await
            .map_err(TelegramError::from)
    }

    /// Проверяет отправителя, одноразовость и TTL, помечает кнопку использованной и передаёт решение в `CoreHandle`.
    pub async fn handle_callback_decision(
        &self,
        identity_guard: &TelegramIdentityGuard,
        core: &CoreHandle,
        from_telegram_user_id: i64,
        from_username: Option<String>,
        telegram_chat_id: i64,
        chat_type: TelegramChatType,
        callback_data: &str,
        now_utc: i64,
    ) -> Result<(TelegramCallbackRecord, ApprovalVote), TelegramError> {
        let (callback_id, vote) = Self::parse_callback_data(callback_data)?;
        let record = self.get_record(&callback_id).await?.ok_or_else(|| {
            TelegramError::InvalidCallback(format!("unknown callback_id '{callback_id}'"))
        })?;

        // 1. Строгая проверка: чужой аккаунт или чужой чат отсекается ДО пометки кнопки использованной!
        identity_guard.authorize_callback(&AuthorizeCallbackInput {
            telegram_user_id: from_telegram_user_id,
            telegram_username: from_username,
            telegram_chat_id,
            chat_type,
            expected_telegram_user_id: record.telegram_user_id,
            expected_telegram_chat_id: record.telegram_chat_id,
            expected_internal_user_id: record.user_id,
        })?;

        if record.used_at_utc.is_some() {
            return Err(TelegramError::InvalidCallback(
                "approval button was already used (duplicate click rejected)".to_string(),
            ));
        }

        if now_utc >= record.expires_at_utc {
            return Err(TelegramError::InvalidCallback(
                "approval button TTL expired".to_string(),
            ));
        }

        // 2. Атомарное погашение кнопки в SQLite (защита от гонки двойного нажатия).
        let cb_id_db = callback_id.clone();
        let vote_str = match vote {
            ApprovalVote::Approve => "approve",
            ApprovalVote::Reject => "reject",
        };
        let claimed = self
            .storage
            .execute_write(move |tx| {
                let updated = tx.execute(
                    "UPDATE telegram_approval_callbacks
                     SET used_at_utc = ?2,
                         vote_applied = ?3
                     WHERE callback_id = ?1
                       AND used_at_utc IS NULL
                       AND expires_at_utc > ?2",
                    params![cb_id_db, now_utc, vote_str],
                )?;
                Ok(updated > 0)
            })
            .await?;

        if !claimed {
            return Err(TelegramError::InvalidCallback(
                "approval button already consumed or expired concurrently".to_string(),
            ));
        }

        let decided_at = jiff::Timestamp::from_second(now_utc)
            .unwrap_or_else(|_| jiff::Timestamp::now());
        let decision = ApprovalDecision::new(
            record.operation_id,
            record.user_id,
            vote,
            record.approval_nonce,
            decided_at,
        );

        core.decide_approval_with_source(decision, ApprovalChannelSource::TelegramCallback)
            .await
            .map_err(|e| TelegramError::InvalidCallback(e.to_string()))?;

        let mut updated_record = record;
        updated_record.used_at_utc = Some(now_utc);
        updated_record.vote_applied = Some(vote);

        Ok((updated_record, vote))
    }
}