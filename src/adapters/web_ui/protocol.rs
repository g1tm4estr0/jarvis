// src/adapters/web_ui/protocol.rs
use std::fs;
use std::path::Path;

use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};

use crate::core::events::{SystemLevel, UiEvent, VoiceState, WakeSource};
use crate::core::request::{
    Channel, OperationId, OperationOutcome, RequestId, RequestState, VoiceSessionId,
};
use crate::security::approvals::{ApprovalPayload, ApprovalPreview, ApprovalVote};
use crate::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};

pub const UI_PROTOCOL_VERSION: u8 = 1;
pub const SNIPPET_NOT_FETCHED_NOTE: &str = "страница не загружалась";

/// Единая обёртка сообщения WebSocket (п. 2 `6.5.md`):
/// `{ "v": 1, "seq": <u64>, "type": "<snake_case>", "data": { ... } }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WsEventEnvelope {
    pub v: u8,
    pub seq: u64,
    #[serde(flatten)]
    pub payload: WsEventPayload,
}

impl WsEventEnvelope {
    pub fn new(seq: u64, payload: WsEventPayload) -> Self {
        Self {
            v: UI_PROTOCOL_VERSION,
            seq,
            payload,
        }
    }
}

/// Полезная нагрузка события WebSocket. Поле `type` строго соответствует вариантам `UiEvent` в `snake_case`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WsEventPayload {
    VoiceState {
        #[schemars(with = "String")]
        state: VoiceState,
        at: String,
    },
    WakeDetected {
        #[schemars(with = "String")]
        voice_session: VoiceSessionId,
        #[schemars(with = "String")]
        source: WakeSource,
    },
    PartialTranscript {
        #[schemars(with = "String")]
        voice_session: VoiceSessionId,
        revision: u32,
        text: String,
    },
    RequestAccepted {
        #[schemars(with = "String")]
        request: RequestId,
        #[schemars(with = "String")]
        channel: Channel,
    },
    RequestState {
        #[schemars(with = "String")]
        request: RequestId,
        #[schemars(with = "String")]
        state: RequestState,
    },
    ResponseSegment(UiResponseSegmentDto),
    ApprovalRequested {
        #[schemars(with = "String")]
        operation: OperationId,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        card: Option<UiApprovalCardDto>,
    },
    OperationResult {
        #[schemars(with = "String")]
        operation: OperationId,
        #[schemars(with = "String")]
        outcome: OperationOutcome,
    },
    System {
        #[schemars(with = "String")]
        level: SystemLevel,
        message: String,
    },
}

impl WsEventPayload {
    pub fn from_ui_event(event: &UiEvent, approval_card: Option<UiApprovalCardDto>) -> Self {
        match event {
            UiEvent::VoiceState { state, at } => WsEventPayload::VoiceState {
                state: *state,
                at: at.to_string(),
            },
            UiEvent::WakeDetected {
                voice_session,
                source,
            } => WsEventPayload::WakeDetected {
                voice_session: *voice_session,
                source: *source,
            },
            UiEvent::PartialTranscript {
                voice_session,
                revision,
                text,
            } => WsEventPayload::PartialTranscript {
                voice_session: *voice_session,
                revision: *revision,
                text: text.clone(),
            },
            UiEvent::RequestAccepted { request, channel } => WsEventPayload::RequestAccepted {
                request: *request,
                channel: *channel,
            },
            UiEvent::RequestState { request, state } => WsEventPayload::RequestState {
                request: *request,
                state: *state,
            },
            UiEvent::ResponseSegment(seg) => {
                WsEventPayload::ResponseSegment(UiResponseSegmentDto::from(seg))
            }
            UiEvent::ApprovalRequested { operation, summary } => {
                WsEventPayload::ApprovalRequested {
                    operation: *operation,
                    summary: summary.clone(),
                    card: approval_card,
                }
            }
            UiEvent::OperationResult { operation, outcome } => WsEventPayload::OperationResult {
                operation: *operation,
                outcome: *outcome,
            },
            UiEvent::System { level, message } => WsEventPayload::System {
                level: *level,
                message: message.clone(),
            },
        }
    }
}

/// Источник ответа для отображения в UI (п. 4 `6.5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiSourceCitationDto {
    pub source_id: String,
    pub final_url: String,
    pub fetched_at: Option<String>,
    pub snippet_only: bool,
    pub note: String,
}

impl UiSourceCitationDto {
    pub fn fetched(
        source_id: impl Into<String>,
        final_url: impl Into<String>,
        fetched_at: impl Into<String>,
    ) -> Self {
        let ts = fetched_at.into();
        Self {
            source_id: source_id.into(),
            final_url: final_url.into(),
            fetched_at: Some(ts.clone()),
            snippet_only: false,
            note: format!("загружено {ts}"),
        }
    }

    pub fn snippet_only(source_id: impl Into<String>, result_url: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            final_url: result_url.into(),
            fetched_at: None,
            snippet_only: true,
            note: SNIPPET_NOT_FETCHED_NOTE.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiResponseSegmentDto {
    pub request: String,
    pub generation: String,
    pub sequence: u32,
    pub text: String,
    pub verification_state: VerificationState,
    pub speech_policy: SpeechPolicy,
    #[serde(default)]
    pub sources: Vec<UiSourceCitationDto>,
}

impl From<&ResponseSegment> for UiResponseSegmentDto {
    fn from(seg: &ResponseSegment) -> Self {
        Self {
            request: seg.request.to_string(),
            generation: seg.generation.to_string(),
            sequence: seg.sequence,
            text: seg.text.clone(),
            verification_state: seg.verification_state,
            speech_policy: seg.speech_policy,
            sources: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiWakeIndicatorDto {
    pub voice_session: String,
    pub source: String,
    pub detected_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiActiveRequestDto {
    pub request_id: String,
    pub channel: String,
    pub state: String,
    pub user_text: Option<String>,
    pub accumulated_response: String,
    pub verification_state: Option<VerificationState>,
    pub speech_policy: Option<SpeechPolicy>,
    pub sources: Vec<UiSourceCitationDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiApprovalCardDto {
    pub operation_id: String,
    pub tool_id: String,
    pub tool_version: String,
    pub summary: String,
    pub preview: ApprovalPreview,
    pub nonce: String,
    pub expires_at: String,
}

impl UiApprovalCardDto {
    pub fn from_payload(payload: &ApprovalPayload, summary: String) -> Self {
        Self {
            operation_id: payload.operation_id.to_string(),
            tool_id: payload.tool_id.clone(),
            tool_version: payload.tool_version.clone(),
            summary,
            preview: payload.preview.clone(),
            nonce: payload.nonce.to_string(),
            expires_at: payload.expires_at.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiJobSummaryDto {
    pub job_id: String,
    pub title: String,
    pub status: String,
    pub detail: String,
    pub progress_percent: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiServiceStatusDto {
    pub name: String,
    pub online: bool,
    pub detail: String,
}

/// Ответ `GET /api/state` (п. 2 `6.5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApiStateResponse {
    pub v: u8,
    pub seq: u64,
    pub voice_state: String,
    pub voice_state_updated_at: String,
    pub last_wake: Option<UiWakeIndicatorDto>,
    pub partial_transcript: Option<String>,
    pub training_mode_active: bool,
    pub active_request: Option<UiActiveRequestDto>,
    pub pending_approvals: Vec<UiApprovalCardDto>,
    pub jobs: Vec<UiJobSummaryDto>,
    pub services: Vec<UiServiceStatusDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostMessageRequest {
    pub text: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostMessageResponse {
    pub request_id: String,
    pub state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostCancelRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostCancelResponse {
    pub cancelled: bool,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostApprovalRequest {
    pub operation_id: String,
    pub vote: ApprovalVote,
    pub nonce: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostApprovalResponse {
    pub operation_id: String,
    pub vote: ApprovalVote,
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostTrainingModeRequest {
    pub active: bool,
}

/// Корневой тип для генерации `docs/ui_protocol.json` через `schemars`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UiProtocolSchema {
    pub ws_envelope: WsEventEnvelope,
    pub state_response: ApiStateResponse,
    pub post_message_request: PostMessageRequest,
    pub post_message_response: PostMessageResponse,
    pub post_cancel_request: PostCancelRequest,
    pub post_cancel_response: PostCancelResponse,
    pub post_approval_request: PostApprovalRequest,
    pub post_approval_response: PostApprovalResponse,
    pub post_training_mode_request: PostTrainingModeRequest,
}

pub fn generate_ui_protocol_schema_json() -> Result<String, serde_json::Error> {
    let root_schema = schema_for!(UiProtocolSchema);
    serde_json::to_string_pretty(&root_schema)
}

pub fn write_ui_protocol_schema_file(path: &Path) -> std::io::Result<()> {
    let json = generate_ui_protocol_schema_json()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, json)
}