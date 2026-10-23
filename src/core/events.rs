// src/core/events.rs
use serde::{Deserialize, Serialize};
use crate::core::request::{
    Channel, GenerationId, OperationId, OperationOutcome, RequestId, RequestState, VoiceSessionId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceState {
    Disabled,
    Standby,
    SpeechDetected,
    WakeScanning,
    WakeConfirmed,
    CapturingQuery,
    Finalizing,
    Thinking,
    Speaking,
    Training,
    DeviceError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WakeSource {
    AsrText,
    Oww,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationState {
    Unverified,
    Assumption,
    Supported,
    Disputed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeechPolicy {
    LowRiskStreaming,
    VerifyBeforeSpeak,
    TextOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseSegment {
    pub request: RequestId,
    pub generation: GenerationId,
    pub sequence: u32,
    pub text: String,
    pub verification_state: VerificationState,
    pub speech_policy: SpeechPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiEvent {
    VoiceState {
        state: VoiceState,
        #[serde(with = "crate::core::request::jiff_timestamp_serde")]
        at: jiff::Timestamp,
    },
    WakeDetected {
        voice_session: VoiceSessionId,
        source: WakeSource,
    },
    PartialTranscript {
        voice_session: VoiceSessionId,
        revision: u32,
        text: String,
    },
    RequestAccepted {
        request: RequestId,
        channel: Channel,
    },
    RequestState {
        request: RequestId,
        state: RequestState,
    },
    ResponseSegment(ResponseSegment),
    ApprovalRequested {
        operation: OperationId,
        summary: String,
    },
    OperationResult {
        operation: OperationId,
        outcome: OperationOutcome,
    },
    System {
        level: SystemLevel,
        message: String,
    },
}