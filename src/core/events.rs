// src/core/events.rs
use serde::{Deserialize, Serialize};

use crate::core::request::{
    Channel, OperationId, OperationOutcome, RequestId, RequestState, VoiceSessionId,
};
pub use crate::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};

/// Состояние голосового конвейера (Ядро §6).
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

/// Источник срабатывания ключевого слова (Ядро §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WakeSource {
    AsrText,
    Oww,
    Both,
}

/// Уровень системного уведомления в `UiEvent::System`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemLevel {
    Info,
    Warn,
    Error,
}

/// События шины UI/адаптеров (Ядро §6; команды и отмена идут НЕ через broadcast).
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
    /// Публикуется строго после `skills::gate` (Ядро §6).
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