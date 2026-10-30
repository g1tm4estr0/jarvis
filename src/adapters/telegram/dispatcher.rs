// src/adapters/telegram/dispatcher.rs
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::adapters::telegram::callbacks::{ApprovalInlineButton, TelegramApprovalCallbackManager};
use crate::adapters::telegram::formatting::{
    chunk_telegram_message, escape_html, format_response_html,
};
use crate::adapters::telegram::identity::{
    extract_explicit_resume_ref, AuthorizeMessageInput, TelegramChatType, TelegramIdentityGuard,
};
use crate::adapters::telegram::{
    TelegramBotTransport, TelegramConfig, TelegramError, TgIncomingCallbackQuery,
    TgIncomingMessage, TgSentMessage, TgUpdate, TgUpdateKind, ADAPTER_NAME_TELEGRAM,
    CHECKPOINT_KEY_LAST_UPDATE_ID, TELEGRAM_MAX_MESSAGE_CHARS,
};
use crate::config::SecretsConfig;
use crate::core::request::{CancelTarget, Channel, InboundMessage, OperationId, RequestId};
use crate::core::CoreHandle;
use crate::jobs::repository::{get_adapter_checkpoint, upsert_adapter_checkpoint_tx};
use crate::jobs::scheduler::{JobDeliveryOutcome, JobNotificationSink, JobScheduler};
use crate::jobs::types::{Job, JobRunId, JobStatus};
use crate::security::approvals::ApprovalVote;
use crate::skills::types::VerificationState;
use crate::storage::db::StorageDb;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramDispatchOutcome {
    DuplicateSkipped { update_id: i64 },
    CommandHandled { command: String },
    RequestSubmitted { request_id: RequestId, chunks_sent: usize },
    CallbackProcessed { operation_id: OperationId, vote: ApprovalVote },
    IgnoredUnsupported,
}

struct SlidingRateLimiter {
    max_per_minute: u32,
    timestamps: StdMutex<VecDeque<Instant>>,
}

impl SlidingRateLimiter {
    fn new(max_per_minute: u32) -> Self {
        Self {
            max_per_minute: max_per_minute.max(1),
            timestamps: StdMutex::new(VecDeque::new()),
        }
    }

    fn check_and_record(&self, now: Instant) -> Result<(), TelegramError> {
        let mut guard = self.timestamps.lock().unwrap_or_else(|p| p.into_inner());
        let window = Duration::from_secs(60);
        while let Some(&front) = guard.front() {
            if now.checked_duration_since(front).unwrap_or_default() >= window {
                guard.pop_front();
            } else {
                break;
            }
        }
        if guard.len() >= self.max_per_minute as usize {
            let retry_after_ms = guard
                .front()
                .and_then(|&oldest| window.checked_sub(now.duration_since(oldest)))
                .map(|d| d.as_millis() as u64)
                .unwrap_or(1_000);
            return Err(TelegramError::RateLimited {
                retry_after_ms: retry_after_ms.max(100),
            });
        }
        guard.push_back(now);
        Ok(())
    }
}

/// Диспетчер обновлений Telegram (п. 1–3, 8 `6.md`).
pub struct TelegramUpdateDispatcher {
    config: TelegramConfig,
    storage: StorageDb,
    core: CoreHandle,
    jobs: Arc<JobScheduler>,
    identity_guard: TelegramIdentityGuard,
    callback_manager: TelegramApprovalCallbackManager,
    transport: Arc<dyn TelegramBotTransport>,
    rate_limiter: SlidingRateLimiter,
    last_checkpoint_cache: StdMutex<Option<i64>>,
}

impl TelegramUpdateDispatcher {
    pub fn new(
        config: TelegramConfig,
        storage: StorageDb,
        core: CoreHandle,
        jobs: Arc<JobScheduler>,
        transport: Arc<dyn TelegramBotTransport>,
    ) -> Result<Self, TelegramError> {
        let identity_guard = TelegramIdentityGuard::new(config.clone())?;
        let callback_manager =
            TelegramApprovalCallbackManager::new(storage.clone(), config.approval_callback_ttl_secs);
        let rate_limiter = SlidingRateLimiter::new(config.max_messages_per_minute);
        Ok(Self {
            config,
            storage,
            core,
            jobs,
            identity_guard,
            callback_manager,
            transport,
            rate_limiter,
            last_checkpoint_cache: StdMutex::new(None),
        })
    }

    pub fn callback_manager(&self) -> &TelegramApprovalCallbackManager {
        &self.callback_manager
    }

    pub fn identity_guard(&self) -> &TelegramIdentityGuard {
        &self.identity_guard
    }

    /// Читает устойчивый `last_update_id` из таблицы `adapter_checkpoints` (миграция этапа 6).
    pub async fn load_checkpoint_update_id(&self) -> Result<Option<i64>, TelegramError> {
        {
            let cached = *self
                .last_checkpoint_cache
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if cached.is_some() {
                return Ok(cached);
            }
        }
        let persisted = self
            .storage
            .execute_read(|conn| {
                get_adapter_checkpoint(conn, ADAPTER_NAME_TELEGRAM, CHECKPOINT_KEY_LAST_UPDATE_ID)
            })
            .await?;

        let parsed = persisted.and_then(|s| s.trim().parse::<i64>().ok());
        *self
            .last_checkpoint_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = parsed;
        Ok(parsed)
    }

    async fn save_checkpoint_update_id(
        &self,
        update_id: i64,
        now_utc: i64,
    ) -> Result<(), TelegramError> {
        let val = update_id.to_string();
        self.storage
            .execute_write(move |tx| {
                upsert_adapter_checkpoint_tx(
                    tx,
                    ADAPTER_NAME_TELEGRAM,
                    CHECKPOINT_KEY_LAST_UPDATE_ID,
                    &val,
                    now_utc,
                )
            })
            .await?;
        let mut guard = self
            .last_checkpoint_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *guard = Some(guard.map_or(update_id, |prev| prev.max(update_id)));
        Ok(())
    }

    /// Обрабатывает один `TgUpdate` с дедупликацией по `update_id` и сохранением checkpoint'а в БД.
    pub async fn handle_update(
        &self,
        update: TgUpdate,
        now_utc: i64,
        now_monotonic: Instant,
    ) -> Result<TelegramDispatchOutcome, TelegramError> {
        if let Some(last_id) = self.load_checkpoint_update_id().await? {
            if update.update_id <= last_id {
                return Ok(TelegramDispatchOutcome::DuplicateSkipped {
                    update_id: update.update_id,
                });
            }
        }

        let outcome = match update.kind {
            TgUpdateKind::Message(msg) => {
                self.handle_message(msg, now_utc, now_monotonic).await?
            }
            TgUpdateKind::CallbackQuery(cb) => {
                self.handle_callback(cb, now_utc, now_monotonic).await?
            }
            TgUpdateKind::Unsupported => TelegramDispatchOutcome::IgnoredUnsupported,
        };

        // Фиксируем checkpoint только после успешной авторизации и обработки update!
        self.save_checkpoint_update_id(update.update_id, now_utc)
            .await?;

        Ok(outcome)
    }

    async fn handle_message(
        &self,
        msg: TgIncomingMessage,
        now_utc: i64,
        now_monotonic: Instant,
    ) -> Result<TelegramDispatchOutcome, TelegramError> {
        let raw_text = msg.text.as_deref().unwrap_or_default().trim();
        let (resume_ref, cleaned_text) = extract_explicit_resume_ref(raw_text);

        let auth = self.identity_guard.authorize_message(
            &AuthorizeMessageInput {
                telegram_user_id: msg.from_user_id,
                telegram_username: msg.from_username.clone(),
                telegram_chat_id: msg.chat_id,
                chat_type: msg.chat_type,
            },
            resume_ref.as_ref(),
        )?;

        self.rate_limiter.check_and_record(now_monotonic)?;

        if cleaned_text.eq_ignore_ascii_case("/stop") || cleaned_text.starts_with("/stop@") {
            self.core
                .cancel(CancelTarget::CurrentInteractive(auth.internal_user_id));
            self.send_chunked_html(
                auth.telegram_chat_id,
                "<b>Остановлено:</b> текущая интерактивная задача отменена.",
            )
            .await?;
            return Ok(TelegramDispatchOutcome::CommandHandled {
                command: "/stop".to_string(),
            });
        }

        if cleaned_text.eq_ignore_ascii_case("/status") || cleaned_text.starts_with("/status@") {
            let active_jobs = self
                .jobs
                .list_jobs(Some(auth.internal_user_id), Some(JobStatus::Active), 50)
                .await
                .map_err(|e| TelegramError::Transport(e.to_string()))?;
            let status_html = format!(
                "<b>Статус Jarvis:</b> активен\nСессия: <code>{}</code>\nАктивных задач по расписанию: <b>{}</b>",
                escape_html(&auth.session_id.to_string()),
                active_jobs.len()
            );
            self.send_chunked_html(auth.telegram_chat_id, &status_html)
                .await?;
            return Ok(TelegramDispatchOutcome::CommandHandled {
                command: "/status".to_string(),
            });
        }

        if cleaned_text.eq_ignore_ascii_case("/jobs") || cleaned_text.starts_with("/jobs@") {
            let jobs = self
                .jobs
                .list_jobs(Some(auth.internal_user_id), None, 25)
                .await
                .map_err(|e| TelegramError::Transport(e.to_string()))?;
            let body = if jobs.is_empty() {
                "<b>Задачи по расписанию:</b> нет запланированных задач.".to_string()
            } else {
                let mut lines = vec!["<b>Задачи по расписанию:</b>".to_string()];
                for j in jobs {
                    lines.push(format!(
                        "• <code>{}</code> — <b>{}</b> [{}] ({}, TZ: <code>{}</code>, next_utc: {:?})",
                        escape_html(&j.job_id.to_string()),
                        escape_html(&j.title),
                        escape_html(j.status.as_str()),
                        escape_html(&j.local_rule_text),
                        escape_html(&j.timezone_iana),
                        j.next_run_at_utc
                    ));
                }
                lines.join("\n")
            };
            self.send_chunked_html(auth.telegram_chat_id, &body).await?;
            return Ok(TelegramDispatchOutcome::CommandHandled {
                command: "/jobs".to_string(),
            });
        }

        let received_at = jiff::Timestamp::from_second(now_utc)
            .unwrap_or_else(|_| jiff::Timestamp::now());
        let inbound = InboundMessage {
            channel: Channel::Telegram,
            user: auth.internal_user_id,
            session: Some(auth.session_id),
            text: cleaned_text,
            raw_text: msg.text,
            voice: None,
            received_at,
        };

        let handle = self
            .core
            .submit(inbound)
            .await
            .map_err(|e| TelegramError::Transport(format!("core.submit failed: {e}")))?;
        let req_id = handle.id;

        let outcome = handle
            .rx
            .await
            .map_err(|_| TelegramError::Transport("request oneshot closed".to_string()))?;

        let reply_raw = outcome.response_text.unwrap_or_else(|| {
            format!(
                "Запрос завершён со статусом: {}",
                outcome.final_state.as_str()
            )
        });
        let html = format_response_html(&reply_raw, VerificationState::Supported);
        let chunks_sent = self.send_chunked_html(auth.telegram_chat_id, &html).await?;

        Ok(TelegramDispatchOutcome::RequestSubmitted {
            request_id: req_id,
            chunks_sent,
        })
    }

    async fn handle_callback(
        &self,
        cb: TgIncomingCallbackQuery,
        now_utc: i64,
        now_monotonic: Instant,
    ) -> Result<TelegramDispatchOutcome, TelegramError> {
        self.rate_limiter.check_and_record(now_monotonic)?;

        let (record, vote) = self
            .callback_manager
            .handle_callback_decision(
                &self.identity_guard,
                &self.core,
                cb.from_user_id,
                cb.from_username,
                cb.chat_id,
                cb.chat_type,
                &cb.data,
                now_utc,
            )
            .await?;

        let status_note = match vote {
            ApprovalVote::Approve => "✅ Подтверждено владельцем (кнопка погашена)",
            ApprovalVote::Reject => "❌ Отклонено владельцем (кнопка погашена)",
        };

        if let Some(msg_id) = cb.message_id.or(record.telegram_message_id) {
            let _ = self
                .transport
                .disable_message_buttons(cb.chat_id, msg_id, status_note)
                .await;
        }
        let _ = self
            .transport
            .answer_callback_query(&cb.callback_query_id, status_note, false)
            .await;

        Ok(TelegramDispatchOutcome::CallbackProcessed {
            operation_id: record.operation_id,
            vote,
        })
    }

    /// Отправляет карточку подтверждения с одноразовыми inline-кнопками в разрешённый чат владельца.
    pub async fn send_approval_request_card(
        &self,
        operation_id: OperationId,
        approval_nonce: Uuid,
        summary_text: &str,
        now_utc: i64,
    ) -> Result<(String, TgSentMessage), TelegramError> {
        let owner_tg_uid = *self.config.allowed_user_ids.first().ok_or_else(|| {
            TelegramError::Unauthorized("allowed_user_ids is empty".to_string())
        })?;
        let owner_tg_cid = *self.config.allowed_chat_ids.first().ok_or_else(|| {
            TelegramError::Unauthorized("allowed_chat_ids is empty".to_string())
        })?;

        let reg = self
            .callback_manager
            .register_approval_card(
                operation_id,
                self.identity_guard.owner_user_id(),
                owner_tg_uid,
                owner_tg_cid,
                approval_nonce,
                now_utc,
            )
            .await?;

        let html = format!(
            "<b>Требуется подтверждение операции</b>\nID: <code>{}</code>\n{}",
            escape_html(&operation_id.to_string()),
            escape_html(summary_text)
        );

        let sent = self
            .transport
            .send_html_message(owner_tg_cid, &html, &reg.buttons)
            .await?;
        self.callback_manager
            .bind_sent_message_id(&reg.callback_id, sent.message_id)
            .await?;

        Ok((reg.callback_id, sent))
    }

    /// Инициативная отправка уведомления владельцу в Telegram (после 5B).
    pub async fn send_proactive_owner_message(
        &self,
        raw_message: &str,
    ) -> Result<TgSentMessage, TelegramError> {
        if !self.config.proactive_notifications_enabled {
            return Err(TelegramError::ProactiveNotificationsDisabled);
        }
        let owner_tg_cid = *self.config.allowed_chat_ids.first().ok_or_else(|| {
            TelegramError::Unauthorized("allowed_chat_ids is empty".to_string())
        })?;
        let html = escape_html(raw_message);
        let chunks = chunk_telegram_message(&html, TELEGRAM_MAX_MESSAGE_CHARS);
        let mut last_sent = None;
        for chunk in chunks {
            last_sent = Some(
                self.transport
                    .send_html_message(owner_tg_cid, &chunk, &[])
                    .await?,
            );
        }
        last_sent.ok_or_else(|| TelegramError::Transport("empty proactive message".to_string()))
    }

    async fn send_chunked_html(
        &self,
        chat_id: i64,
        html_text: &str,
    ) -> Result<usize, TelegramError> {
        let chunks = chunk_telegram_message(html_text, TELEGRAM_MAX_MESSAGE_CHARS);
        let count = chunks.len();
        for chunk in chunks {
            self.transport
                .send_html_message(chat_id, &chunk, &[])
                .await?;
        }
        Ok(count)
    }
}

impl JobNotificationSink for TelegramUpdateDispatcher {
    fn deliver<'a>(
        &'a self,
        job: &'a Job,
        _run_id: JobRunId,
        _scheduled_for_utc: i64,
        channel: Channel,
        message: &'a str,
    ) -> Pin<Box<dyn Future<Output = JobDeliveryOutcome> + Send + 'a>> {
        Box::pin(async move {
            if channel != Channel::Telegram {
                return JobDeliveryOutcome::Delivered {
                    provider_ref: Some("non_telegram_channel".to_string()),
                };
            }
            let formatted = format!("🔔 Напоминание [{}]: {}", job.title, message);
            match self.send_proactive_owner_message(&formatted).await {
                Ok(sent) => JobDeliveryOutcome::Delivered {
                    provider_ref: Some(format!("tg:{}:{}", sent.chat_id, sent.message_id)),
                },
                Err(TelegramError::Transport(reason)) if reason.contains("timeout_ambiguous") => {
                    JobDeliveryOutcome::UnknownOutcome { reason }
                }
                Err(e) => JobDeliveryOutcome::Failed {
                    reason: e.to_string(),
                },
            }
        })
    }
}

pub struct TelegramAdapter {
    dispatcher: Arc<TelegramUpdateDispatcher>,
    transport: Arc<dyn TelegramBotTransport>,
    poll_timeout_secs: u64,
}

impl TelegramAdapter {
    pub fn new(
        dispatcher: Arc<TelegramUpdateDispatcher>,
        transport: Arc<dyn TelegramBotTransport>,
        poll_timeout_secs: u64,
    ) -> Self {
        Self {
            dispatcher,
            transport,
            poll_timeout_secs,
        }
    }

    pub async fn run(&self, cancel: CancellationToken) -> Result<(), TelegramError> {
        info!("TelegramAdapter long-polling loop started");
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let offset = self
                .dispatcher
                .load_checkpoint_update_id()
                .await?
                .map(|id| id.saturating_add(1));

            let updates = tokio::select! {
                _ = cancel.cancelled() => break,
                res = self.transport.get_updates(offset, self.poll_timeout_secs) => res?,
            };

            for upd in updates {
                let now_utc = jiff::Timestamp::now().as_second();
                if let Err(err) = self
                    .dispatcher
                    .handle_update(upd, now_utc, Instant::now())
                    .await
                {
                    warn!(error = %err, "telegram update rejected or failed");
                }
            }
        }
        Ok(())
    }
}

/// Читает токен Telegram-бота из `SecretsConfig` / переменной окружения `JARVIS_TELEGRAM_BOT_TOKEN`
/// или Windows Credential Manager.
pub fn resolve_bot_token(secrets: &SecretsConfig) -> Result<String, TelegramError> {
    if let Some(ref token) = secrets.telegram_bot_token {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Ok(env_token) = std::env::var("JARVIS_TELEGRAM_BOT_TOKEN") {
        let trimmed = env_token.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    Err(TelegramError::MissingBotToken)
}

pub struct ReqwestTelegramTransport {
    client: reqwest::Client,
    base_bot_url: String,
}

impl ReqwestTelegramTransport {
    pub fn new(config: &TelegramConfig, bot_token: &str) -> Result<Self, TelegramError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(
                config
                    .request_timeout_ms
                    .max(config.poll_timeout_secs * 1000 + 5_000),
            ))
            .no_proxy()
            .build()
            .map_err(|e| TelegramError::Transport(e.to_string()))?;
        let base_bot_url = format!(
            "{}/bot{}",
            config.api_base_url.trim_end_matches('/'),
            bot_token.trim()
        );
        Ok(Self {
            client,
            base_bot_url,
        })
    }
}

impl TelegramBotTransport for ReqwestTelegramTransport {
    fn get_updates<'a>(
        &'a self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<TgUpdate>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("{}/getUpdates", self.base_bot_url);
            let body = json!({
                "offset": offset,
                "timeout": timeout_secs,
                "allowed_updates": ["message", "callback_query"]
            });
            let resp: Value = self
                .client
                .post(&url)
                .json(&body)
                .send()
                .await
                .map_err(|e| TelegramError::Transport(e.to_string()))?
                .json()
                .await
                .map_err(|e| TelegramError::Transport(e.to_string()))?;
            let items = resp
                .get("result")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let update_id = item.get("update_id").and_then(Value::as_i64).unwrap_or(0);
                if let Some(m) = item.get("message") {
                    let chat_type = match m
                        .pointer("/chat/type")
                        .and_then(Value::as_str)
                        .unwrap_or("private")
                    {
                        "private" => TelegramChatType::Private,
                        "group" => TelegramChatType::Group,
                        "supergroup" => TelegramChatType::Supergroup,
                        _ => TelegramChatType::Channel,
                    };
                    out.push(TgUpdate {
                        update_id,
                        kind: TgUpdateKind::Message(TgIncomingMessage {
                            message_id: m.get("message_id").and_then(Value::as_i64).unwrap_or(0),
                            from_user_id: m
                                .pointer("/from/id")
                                .and_then(Value::as_i64)
                                .unwrap_or(0),
                            from_username: m
                                .pointer("/from/username")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            chat_id: m.pointer("/chat/id").and_then(Value::as_i64).unwrap_or(0),
                            chat_type,
                            text: m
                                .get("text")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            date_utc: m.get("date").and_then(Value::as_i64).unwrap_or(0),
                        }),
                    });
                } else if let Some(cb) = item.get("callback_query") {
                    let chat_type = match cb
                        .pointer("/message/chat/type")
                        .and_then(Value::as_str)
                        .unwrap_or("private")
                    {
                        "private" => TelegramChatType::Private,
                        "group" => TelegramChatType::Group,
                        "supergroup" => TelegramChatType::Supergroup,
                        _ => TelegramChatType::Channel,
                    };
                    out.push(TgUpdate {
                        update_id,
                        kind: TgUpdateKind::CallbackQuery(TgIncomingCallbackQuery {
                            callback_query_id: cb
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            from_user_id: cb
                                .pointer("/from/id")
                                .and_then(Value::as_i64)
                                .unwrap_or(0),
                            from_username: cb
                                .pointer("/from/username")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            chat_id: cb
                                .pointer("/message/chat/id")
                                .and_then(Value::as_i64)
                                .unwrap_or(0),
                            chat_type,
                            message_id: cb
                                .pointer("/message/message_id")
                                .and_then(Value::as_i64),
                            data: cb
                                .get("data")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                        }),
                    });
                }
            }
            Ok(out)
        })
    }

    fn send_html_message<'a>(
        &'a self,
        chat_id: i64,
        html_text: &'a str,
        inline_buttons: &'a [ApprovalInlineButton],
    ) -> Pin<Box<dyn Future<Output = Result<TgSentMessage, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("{}/sendMessage", self.base_bot_url);
            let mut payload = json!({
                "chat_id": chat_id,
                "text": html_text,
                "parse_mode": "HTML"
            });
            if !inline_buttons.is_empty() {
                let row: Vec<Value> = inline_buttons
                    .iter()
                    .map(|b| json!({ "text": b.text, "callback_data": b.callback_data }))
                    .collect();
                payload["reply_markup"] = json!({ "inline_keyboard": [row] });
            }
            let resp: Value = self
                .client
                .post(&url)
                .json(&payload)
                .send()
                .await
                .map_err(|e| TelegramError::Transport(e.to_string()))?
                .json()
                .await
                .map_err(|e| TelegramError::Transport(e.to_string()))?;
            let message_id = resp
                .pointer("/result/message_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    TelegramError::Transport(format!("sendMessage failed: {resp}"))
                })?;
            Ok(TgSentMessage {
                chat_id,
                message_id,
            })
        })
    }

    fn disable_message_buttons<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        _status_note_html: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("{}/editMessageReplyMarkup", self.base_bot_url);
            let payload = json!({
                "chat_id": chat_id,
                "message_id": message_id,
                "reply_markup": { "inline_keyboard": [] }
            });
            let _ = self.client.post(&url).json(&payload).send().await;
            Ok(())
        })
    }

    fn answer_callback_query<'a>(
        &'a self,
        callback_query_id: &'a str,
        text: &'a str,
        show_alert: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("{}/answerCallbackQuery", self.base_bot_url);
            let payload = json!({
                "callback_query_id": callback_query_id,
                "text": text,
                "show_alert": show_alert
            });
            let _ = self.client.post(&url).json(&payload).send().await;
            Ok(())
        })
    }
}