// src/core/request.rs
use std::fmt;
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};
use uuid::Uuid;

pub use crate::config::{LimitsConfig, TokenBudget};
use crate::error::CoreError;

/// Сериализация `jiff::Timestamp` в RFC 3339 строку без зависимости от optional features `jiff`.
pub(crate) mod jiff_timestamp_serde {
    use jiff::Timestamp;
    use serde::{self, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(ts: &Timestamp, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&ts.to_string())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Timestamp, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        s.parse::<Timestamp>().map_err(serde::de::Error::custom)
    }
}

macro_rules! define_uuid_v7_id {
    ($name:ident, $prefix:literal) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn new_v7() -> Self {
                Self(Uuid::now_v7())
            }

            pub fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            pub fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new_v7()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

define_uuid_v7_id!(RequestId, "req");
define_uuid_v7_id!(SessionId, "ses");
define_uuid_v7_id!(UserId, "usr");
define_uuid_v7_id!(GenerationId, "gen");
define_uuid_v7_id!(OperationId, "op");
define_uuid_v7_id!(JobId, "job");
define_uuid_v7_id!(VoiceSessionId, "vsn");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Channel {
    Voice,
    WebUi,
    Overlay,
    Telegram,
    Cli,
    Scheduler,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Voice => "voice",
            Channel::WebUi => "web_ui",
            Channel::Overlay => "overlay",
            Channel::Telegram => "telegram",
            Channel::Cli => "cli",
            Channel::Scheduler => "scheduler",
        }
    }
}

/// Пять классов приоритетов (порядок объявления = приоритет: Control наивысший).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Priority {
    Control,
    ActiveInteractive,
    User,
    Speculative,
    Background,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Control => "control",
            Priority::ActiveInteractive => "active_interactive",
            Priority::User => "user",
            Priority::Speculative => "speculative",
            Priority::Background => "background",
        }
    }

    pub fn is_interactive_or_user(self) -> bool {
        matches!(self, Priority::ActiveInteractive | Priority::User)
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    Pcm16Le,
    F32Le,
    F32,
    I16,
    U16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceMeta {
    pub sample_rate: u32,
    pub channels: u8,
    pub device_name: Option<String>,
    pub format: AudioFormat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundMessage {
    pub channel: Channel,
    pub user: UserId,
    pub session: Option<SessionId>,
    pub text: String,
    pub raw_text: Option<String>,
    pub voice: Option<VoiceMeta>,
    #[serde(with = "crate::core::request::jiff_timestamp_serde")]
    pub received_at: jiff::Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CancelTarget {
    Request(RequestId),
    CurrentInteractive(UserId),
    Operation(OperationId),
}

/// Автомат состояний запроса (п. 2 этапа 1):
/// Received -> Queued -> Preparing -> WaitingForLlm ->
/// Generating -> WaitingForTool/AwaitingApproval ->
/// Verifying -> Responding -> Completed.
/// Терминальные: Completed, Cancelled, Failed, Expired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RequestState {
    Received,
    Queued,
    Preparing,
    WaitingForLlm,
    Generating,
    WaitingForTool,
    AwaitingApproval,
    Verifying,
    Responding,
    Completed,
    Cancelled,
    Failed,
    Expired,
}

impl RequestState {
    pub fn as_str(self) -> &'static str {
        match self {
            RequestState::Received => "received",
            RequestState::Queued => "queued",
            RequestState::Preparing => "preparing",
            RequestState::WaitingForLlm => "waiting_for_llm",
            RequestState::Generating => "generating",
            RequestState::WaitingForTool => "waiting_for_tool",
            RequestState::AwaitingApproval => "awaiting_approval",
            RequestState::Verifying => "verifying",
            RequestState::Responding => "responding",
            RequestState::Completed => "completed",
            RequestState::Cancelled => "cancelled",
            RequestState::Failed => "failed",
            RequestState::Expired => "expired",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RequestState::Completed
                | RequestState::Cancelled
                | RequestState::Failed
                | RequestState::Expired
        )
    }

    pub fn can_transition_to(self, next: RequestState) -> bool {
        if self.is_terminal() {
            return next.is_terminal();
        }
        if matches!(
            next,
            RequestState::Cancelled | RequestState::Failed | RequestState::Expired
        ) {
            return true;
        }

        match (self, next) {
            (RequestState::Received, RequestState::Queued)
            | (RequestState::Received, RequestState::Preparing) => true,
            (RequestState::Queued, RequestState::Preparing) => true,
            (RequestState::Preparing, RequestState::WaitingForLlm) => true,
            (RequestState::WaitingForLlm, RequestState::Generating) => true,
            (RequestState::Generating, RequestState::WaitingForTool)
            | (RequestState::Generating, RequestState::AwaitingApproval)
            | (RequestState::Generating, RequestState::Verifying)
            | (RequestState::Generating, RequestState::Responding) => true,
            (RequestState::WaitingForTool, RequestState::AwaitingApproval)
            | (RequestState::WaitingForTool, RequestState::WaitingForLlm)
            | (RequestState::WaitingForTool, RequestState::Verifying) => true,
            (RequestState::AwaitingApproval, RequestState::WaitingForTool)
            | (RequestState::AwaitingApproval, RequestState::WaitingForLlm)
            | (RequestState::AwaitingApproval, RequestState::Verifying) => true,
            (RequestState::Verifying, RequestState::Responding)
            | (RequestState::Verifying, RequestState::WaitingForLlm) => true,
            (RequestState::Responding, RequestState::Completed) => true,
            _ => false,
        }
    }

    /// Проверяет и выполняет переход.
    /// Возвращает `Ok(true)`, если состояние изменилось, или `Ok(false)` при повторном
    /// терминальном переходе (состояние сохраняется первым терминальным, событие журналируется).
    pub fn transition(
        &mut self,
        request_id: RequestId,
        next: RequestState,
    ) -> Result<bool, CoreError> {
        if self.is_terminal() {
            if next.is_terminal() {
                info!(
                    request_id = %request_id,
                    current = self.as_str(),
                    attempted = next.as_str(),
                    "ignoring repeated terminal state transition (preserving first terminal state)"
                );
                return Ok(false);
            }
            return Err(CoreError::InvalidStateTransition {
                from: self.as_str().to_string(),
                to: next.as_str().to_string(),
            });
        }

        if !self.can_transition_to(next) {
            return Err(CoreError::InvalidStateTransition {
                from: self.as_str().to_string(),
                to: next.as_str().to_string(),
            });
        }

        let prev = *self;
        *self = next;
        debug!(
            request_id = %request_id,
            from = prev.as_str(),
            to = next.as_str(),
            "request state transitioned"
        );
        Ok(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationOutcome {
    Succeeded,
    Failed,
    Partial,
    UnknownOutcome,
}

impl OperationOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            OperationOutcome::Succeeded => "succeeded",
            OperationOutcome::Failed => "failed",
            OperationOutcome::Partial => "partial",
            OperationOutcome::UnknownOutcome => "unknown_outcome",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolLoopBudget {
    pub max_steps: u32,
    pub steps_used: u32,
    pub max_identical_failed_args: u32,
    pub max_tool_result_bytes: usize,
}

impl ToolLoopBudget {
    pub fn from_limits(limits: &LimitsConfig) -> Self {
        Self {
            max_steps: limits.max_tool_steps,
            steps_used: 0,
            max_identical_failed_args: limits.max_identical_failed_args,
            max_tool_result_bytes: limits.max_tool_result_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSource {
    DirectText {
        text: String,
    },
    VoiceTranscript {
        text: String,
        raw_text: Option<String>,
        meta: VoiceMeta,
    },
}

impl TextSource {
    pub fn text(&self) -> &str {
        match self {
            TextSource::DirectText { text } => text,
            TextSource::VoiceTranscript { text, .. } => text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestOutcome {
    pub request_id: RequestId,
    pub final_state: RequestState,
    pub response_text: Option<String>,
    pub operations: Vec<OperationId>,
    pub error: Option<CoreError>,
}

pub struct RequestHandle {
    pub id: RequestId,
    pub rx: oneshot::Receiver<RequestOutcome>,
}

/// Полный контекст управляемого запроса (п. 1 этапа 1).
/// `request_id` никогда не переиспользуется как `OperationId` или `JobId`.
#[derive(Debug, Clone)]
pub struct RequestContext {
    pub request_id: RequestId,
    pub user_id: UserId,
    pub channel: Channel,
    pub session_id: SessionId,
    pub priority: Priority,
    pub received_at: jiff::Timestamp,
    pub deadline: Instant,
    pub cancel_token: CancellationToken,
    pub token_budget: TokenBudget,
    pub tool_budget: ToolLoopBudget,
    pub source: TextSource,
    pub operations: Vec<OperationId>,
    pub state: RequestState,
}

impl RequestContext {
    pub fn from_inbound(
        msg: InboundMessage,
        priority: Priority,
        timeout: Duration,
        token_budget: TokenBudget,
        tool_budget: ToolLoopBudget,
        parent_cancel: Option<&CancellationToken>,
    ) -> Self {
        let request_id = RequestId::new_v7();
        let session_id = msg.session.unwrap_or_else(SessionId::new_v7);
        let cancel_token = match parent_cancel {
            Some(parent) => parent.child_token(),
            None => CancellationToken::new(),
        };
        let source = match msg.voice {
            Some(meta) => TextSource::VoiceTranscript {
                text: msg.text,
                raw_text: msg.raw_text,
                meta,
            },
            None => TextSource::DirectText { text: msg.text },
        };

        Self {
            request_id,
            user_id: msg.user,
            channel: msg.channel,
            session_id,
            priority,
            received_at: msg.received_at,
            deadline: Instant::now() + timeout,
            cancel_token,
            token_budget,
            tool_budget,
            source,
            operations: Vec::new(),
            state: RequestState::Received,
        }
    }

    pub fn transition_to(&mut self, next: RequestState) -> Result<bool, CoreError> {
        self.state.transition(self.request_id, next)
    }

    pub fn check_deadline_and_cancel(&mut self) -> Result<(), CoreError> {
        if self.cancel_token.is_cancelled() {
            let _ = self.transition_to(RequestState::Cancelled);
            return Err(CoreError::Cancelled);
        }
        if Instant::now() >= self.deadline {
            let _ = self.transition_to(RequestState::Expired);
            self.cancel_token.cancel();
            return Err(CoreError::Expired);
        }
        Ok(())
    }

    /// Создаёт и привязывает новый независимый `OperationId` (не равный `request_id`).
    pub fn spawn_operation_id(&mut self) -> OperationId {
        let mut op_id = OperationId::new_v7();
        while op_id.as_uuid() == self.request_id.as_uuid() {
            op_id = OperationId::new_v7();
        }
        self.operations.push(op_id);
        op_id
    }

    pub fn attach_operation(&mut self, op_id: OperationId) {
        debug_assert_ne!(
            op_id.as_uuid(),
            self.request_id.as_uuid(),
            "RequestId must never be reused as OperationId"
        );
        if !self.operations.contains(&op_id) {
            self.operations.push(op_id);
        }
    }
}