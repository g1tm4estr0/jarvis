// src/voice/pipeline.rs
//! Автомат голосовой сессии Этапа 8 (п. 4, 5 `8.md`):
//! внутренние подшаги (`Endpointing`, `Submitted`, `ReadyForNextWake`) и их строгое отображение
//! только на канонические `VoiceState` из Ядра §6, гейтинг `PartialTranscript`,
//! отбрасывание устаревших speculative-результатов и отправка единственного `InboundMessage` в `CoreHandle`.

use serde::{Deserialize, Serialize};
use strsim::normalized_levenshtein;

use crate::core::events::{UiEvent, VoiceState};
use crate::core::request::{
    CancelTarget, Channel, InboundMessage, Priority, RequestId, SessionId, UserId, VoiceMeta,
    VoiceSessionId,
};
use crate::core::CoreHandle;
use crate::voice::audio_io::AudioInputSource;
use crate::voice::history::{AudioHistory, WakeAnchor};
use crate::voice::matcher::{normalize_wake_text, WakeLexiconConfig};
use crate::voice::normalizer::{NormalizedUtteranceKind, VoiceTranscriptNormalizer};
use crate::voice::stt::{
    OfflineRecognizer, PartialTranscriptEvent, SttFinalizationReason, SttResult,
    StreamingRecognizer,
};
use crate::voice::vad::Vad;
use crate::voice::wake::{WakeEvent, WakePipeline, WakePipelineStepOutcome};
use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};

/// Союзы/предлоги и незавершённые связки на конце частичной фразы, при которых внутренняя пауза
/// расширяется до `clause_continuation_pause_ms` (п. 4 `8.md`: команды с внутренними паузами).
const INCOMPLETE_CLAUSE_TRAILING_WORDS: &[&str] = &[
    "и", "а", "но", "или", "либо", "что", "чтобы", "если", "когда", "потому", "также", "плюс",
    "минус", "на", "в", "во", "к", "ко", "с", "со", "от", "до", "для", "про", "нет", "не",
];

/// Настройки захвата голосовой сессии после wake (п. 4 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSessionConfig {
    /// Ожидание начала речи после одиночного «Джарвис» (мс).
    pub followup_window_ms: u32,
    /// Pre-roll до точки срабатывания (мс).
    pub pre_roll_ms: u32,
    /// Минимальная длительность речи в запросе (мс).
    pub min_speech_ms: u32,
    /// Удержание активности речи после короткого провала энергии (hangover, мс).
    pub hangover_ms: u32,
    /// Пауза конца фразы (стартовый диапазон настройки 650–900 мс, п. 4 `8.md`).
    pub end_pause_ms: u32,
    /// Расширенная пауза, если фраза оборвалась на союзе/предлоге/«нет, не ...» (мс).
    pub clause_continuation_pause_ms: u32,
    /// Максимальная длительность одного голосового запроса (мс).
    pub max_duration_ms: u32,
    /// Режим диктовки (увеличенная пауза конца фразы для длинных заметок).
    pub dictation_mode: bool,
    /// Пауза конца фразы в режиме `dictation_mode` (мс).
    pub dictation_end_pause_ms: u32,
}

impl Default for VoiceSessionConfig {
    fn default() -> Self {
        Self {
            followup_window_ms: 4_000,
            pre_roll_ms: 500,
            min_speech_ms: 180,
            hangover_ms: 220,
            end_pause_ms: 750,
            clause_continuation_pause_ms: 1_250,
            max_duration_ms: 15_000,
            dictation_mode: false,
            dictation_end_pause_ms: 1_800,
        }
    }
}

impl VoiceSessionConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.followup_window_ms < 500 || self.followup_window_ms > 15_000 {
            return Err("voice.session.followup_window_ms must be in 500..=15000 ms".into());
        }
        if self.min_speech_ms < 60 || self.min_speech_ms > 2_000 {
            return Err("voice.session.min_speech_ms must be in 60..=2000 ms".into());
        }
        if self.hangover_ms > 2_000 {
            return Err("voice.session.hangover_ms must be <= 2000 ms".into());
        }
        if self.end_pause_ms < 250 || self.end_pause_ms > 5_000 {
            return Err("voice.session.end_pause_ms must be in 250..=5000 ms (recommended start: 650..=900 ms)".into());
        }
        if self.clause_continuation_pause_ms < self.end_pause_ms {
            return Err("voice.session.clause_continuation_pause_ms must be >= end_pause_ms".into());
        }
        if self.max_duration_ms < 1_000 || self.max_duration_ms > 120_000 {
            return Err("voice.session.max_duration_ms must be in 1000..=120000 ms".into());
        }
        if self.dictation_end_pause_ms < self.end_pause_ms {
            return Err("voice.session.dictation_end_pause_ms must be >= end_pause_ms".into());
        }
        Ok(())
    }

    pub fn effective_end_pause_ms(&self, trailing_text_hint: &str) -> u32 {
        if self.dictation_mode {
            return self.dictation_end_pause_ms;
        }
        if ends_with_incomplete_clause_token(trailing_text_hint) {
            return self.clause_continuation_pause_ms;
        }
        self.end_pause_ms
    }
}

fn ends_with_incomplete_clause_token(text: &str) -> bool {
    let norm = normalize_wake_text(text);
    let Some(last_word) = norm.split_whitespace().last() else {
        return false;
    };
    INCOMPLETE_CLAUSE_TRAILING_WORDS.contains(&last_word)
}

/// Внутренний подшаг автомата захвата (п. 4 `8.md`: НЕ публикуется в `UiEvent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InternalCaptureSubstate {
    Standby,
    SpeechDetected,
    WakeScanning,
    WakeConfirmed,
    CapturingQuery,
    /// Внутренний подшаг обнаружения паузы конца фразы -> публично `CapturingQuery` / `Finalizing`.
    Endpointing,
    Finalizing,
    /// Внутренний подшаг отправленного `Request` -> публично `Thinking` (до `Speaking` / `Standby`).
    Submitted,
    /// Захват готов к новому wake, пока предыдущий запрос ещё в `Thinking` или `Speaking`.
    ReadyForNextWake,
    DeviceError,
}

impl InternalCaptureSubstate {
    /// Каноническое отображение внутреннего подшага на публичный `VoiceState` (Ядро §6, п. 4 `8.md`).
    pub fn to_public_voice_state(
        self,
        active_request_thinking: bool,
        tts_speaking_or_queued: bool,
    ) -> VoiceState {
        if self == Self::DeviceError {
            return VoiceState::DeviceError;
        }
        if tts_speaking_or_queued {
            return VoiceState::Speaking;
        }
        match self {
            Self::Standby | Self::ReadyForNextWake => {
                if active_request_thinking {
                    VoiceState::Thinking
                } else {
                    VoiceState::Standby
                }
            }
            Self::SpeechDetected => VoiceState::SpeechDetected,
            Self::WakeScanning => VoiceState::WakeScanning,
            Self::WakeConfirmed => VoiceState::WakeConfirmed,
            Self::CapturingQuery | Self::Endpointing => VoiceState::CapturingQuery,
            Self::Finalizing => VoiceState::Finalizing,
            Self::Submitted => VoiceState::Thinking,
            Self::DeviceError => VoiceState::DeviceError,
        }
    }
}

/// Локальный read-only снимок предзагрузки контекста по `PartialTranscript` после `WakeConfirmed` (п. 5 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeculativeContextSnapshot {
    pub voice_session: VoiceSessionId,
    pub revision: u32,
    pub based_on_partial: String,
    pub candidate_keywords: Vec<String>,
}

/// Трекер read-only предзагрузки контекста по `PartialTranscript` (п. 5 `8.md`).
/// При сильном изменении `partial` старые speculative-результаты немедленно отбрасываются.
#[derive(Debug, Clone, Default)]
pub struct SpeculativeContextTracker {
    current: Option<SpeculativeContextSnapshot>,
    invalidated_count: u64,
}

impl SpeculativeContextTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current(&self) -> Option<&SpeculativeContextSnapshot> {
        self.current.as_ref()
    }

    pub fn invalidated_count(&self) -> u64 {
        self.invalidated_count
    }

    pub fn clear(&mut self) {
        self.current = None;
    }

    /// Обновляет локальные read-only кандидаты после `WakeConfirmed`.
    /// Если новый `partial` сильно отличается от предыдущего (`similarity < 0.65` и не является
    /// префиксным продолжением), старый speculative-результат отбрасывается.
    pub fn on_post_wake_partial(&mut self, ev: &PartialTranscriptEvent) {
        let norm_new = normalize_wake_text(&ev.partial_text);
        if let Some(prev) = self.current.as_ref() {
            let norm_prev = normalize_wake_text(&prev.based_on_partial);
            let is_prefix_extension = norm_new.starts_with(&norm_prev);
            let sim = normalized_levenshtein(&norm_prev, &norm_new);
            if !is_prefix_extension && sim < 0.65 {
                self.invalidated_count = self.invalidated_count.saturating_add(1);
                self.current = None;
            }
        }

        let keywords: Vec<String> = norm_new
            .split_whitespace()
            .filter(|w| w.chars().count() >= 3)
            .map(str::to_string)
            .collect();

        self.current = Some(SpeculativeContextSnapshot {
            voice_session: ev.voice_session,
            revision: ev.revision,
            based_on_partial: ev.partial_text.clone(),
            candidate_keywords: keywords,
        });
    }
}

/// Терминальная причина завершения голосовой сессии захвата (п. 4 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceSessionExitOutcome {
    /// Wake не подтвердился — распознанный текст уничтожен.
    NoWake,
    /// После одиночного «Джарвис» не последовало речи в пределах `followup_window_ms`.
    NoSpeech { voice_session: VoiceSessionId },
    /// Распознана команда управления («Джарвис, стоп») — вызван `CoreHandle::cancel`, в LLM не идёт.
    ControlCommand {
        voice_session: VoiceSessionId,
        command: String,
    },
    /// Сессия отменена.
    Cancelled { voice_session: VoiceSessionId },
    /// Достигнут `max_duration_ms` — сегмент принудительно финализирован.
    MaxDuration {
        voice_session: VoiceSessionId,
        request_id: Option<RequestId>,
    },
    /// Обычное завершение фразы по `end_pause_ms` с отправкой единственного `InboundMessage`.
    SubmittedRequest {
        voice_session: VoiceSessionId,
        request_id: RequestId,
        inbound: InboundMessage,
    },
    /// Отказ аудиоустройства (`VoiceState::DeviceError`).
    DeviceError { reason: String },
}

/// Итог одного шага обработки аудиочанка в `VoiceSessionPipeline`.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineTickReport {
    pub internal_substate: InternalCaptureSubstate,
    pub public_voice_state: VoiceState,
    pub emitted_ui_events: Vec<UiEvent>,
    pub last_stt_result: Option<SttResult>,
    pub session_exit: Option<VoiceSessionExitOutcome>,
}

#[derive(Debug, Clone)]
struct ActiveCaptureSession {
    voice_session: VoiceSessionId,
    anchor: WakeAnchor,
    wake_event: WakeEvent,
    speech_seen_after_wake: bool,
    speech_samples_accumulated: u64,
    last_speech_sample: u64,
    followup_deadline_sample: u64,
    max_duration_deadline_sample: u64,
    followup_ready_cue_emitted: bool,
    latest_partial_hint: String,
}

/// Координатор голосовой сессии Этапа 8:
/// `AudioInputSource -> AudioHistory -> WakePipeline -> StreamingRecognizer (partial) -> Endpointing -> OfflineRecognizer/Finalize -> VoiceTranscriptNormalizer -> CoreHandle::submit/cancel`.
pub struct VoiceSessionPipeline {
    session_cfg: VoiceSessionConfig,
    owner_user: UserId,
    dialogue_session: Option<SessionId>,
    history: AudioHistory,
    wake_pipeline: WakePipeline,
    streaming_stt: Option<Box<dyn StreamingRecognizer>>,
    offline_stt: Option<Box<dyn OfflineRecognizer>>,
    normalizer: VoiceTranscriptNormalizer,
    speculative_tracker: SpeculativeContextTracker,
    active_capture: Option<ActiveCaptureSession>,
    internal_substate: InternalCaptureSubstate,
    public_state: VoiceState,
    active_request_thinking: bool,
    tts_generation_active: bool,
    tts_playback_queue_non_empty: bool,
}

impl VoiceSessionPipeline {
    pub fn new(
        session_cfg: VoiceSessionConfig,
        owner_user: UserId,
        dialogue_session: Option<SessionId>,
        history: AudioHistory,
        wake_pipeline: WakePipeline,
        streaming_stt: Option<Box<dyn StreamingRecognizer>>,
        offline_stt: Option<Box<dyn OfflineRecognizer>>,
        lexicon: WakeLexiconConfig,
    ) -> Result<Self, VoiceError> {
        session_cfg.validate().map_err(VoiceError::Stt)?;
        Ok(Self {
            session_cfg,
            owner_user,
            dialogue_session,
            history,
            wake_pipeline,
            streaming_stt,
            offline_stt,
            normalizer: VoiceTranscriptNormalizer::new(lexicon),
            speculative_tracker: SpeculativeContextTracker::new(),
            active_capture: None,
            internal_substate: InternalCaptureSubstate::Standby,
            public_state: VoiceState::Standby,
            active_request_thinking: false,
            tts_generation_active: false,
            tts_playback_queue_non_empty: false,
        })
    }

    pub fn public_voice_state(&self) -> VoiceState {
        self.public_state
    }

    pub fn internal_substate(&self) -> InternalCaptureSubstate {
        self.internal_substate
    }

    pub fn speculative_tracker(&self) -> &SpeculativeContextTracker {
        &self.speculative_tracker
    }

    pub fn history(&self) -> &AudioHistory {
        &self.history
    }

    pub fn history_mut(&mut self) -> &mut AudioHistory {
        &mut self.history
    }

    /// Координация с TTS-контуром и оркестратором (п. 4 `8.md`):
    /// `Speaking → Standby` наступает ТОЛЬКО когда завершена генерация ответа И опустела очередь
    /// воспроизведения; кратковременное опустение очереди между фразами при активной генерации
    /// НЕ сбрасывает статус в `Standby`.
    pub fn update_downstream_lifecycle(
        &mut self,
        request_thinking: bool,
        tts_generation_active: bool,
        tts_playback_queue_non_empty: bool,
        current_tts_utterance: Option<String>,
        at_sample_index: u64,
    ) -> Vec<UiEvent> {
        let mut events = Vec::new();
        self.active_request_thinking = request_thinking;
        self.tts_generation_active = tts_generation_active;
        self.tts_playback_queue_non_empty = tts_playback_queue_non_empty;

        let tts_speaking_effective = self.tts_generation_active || self.tts_playback_queue_non_empty;
        let _ = self.wake_pipeline.set_speaking_state(
            tts_speaking_effective,
            current_tts_utterance,
            at_sample_index,
        );

        if !request_thinking
            && !tts_speaking_effective
            && matches!(
                self.internal_substate,
                InternalCaptureSubstate::Submitted | InternalCaptureSubstate::ReadyForNextWake
            )
        {
            self.internal_substate = InternalCaptureSubstate::Standby;
        }

        self.sync_public_state(&mut events);
        events
    }

    /// Переводит конвейер в `DeviceError` (публичное состояние из Ядра §6).
    pub fn report_device_error(&mut self, reason: impl Into<String>) -> PipelineTickReport {
        let mut events = Vec::new();
        self.active_capture = None;
        self.speculative_tracker.clear();
        if let Some(st) = self.streaming_stt.as_mut() {
            st.reset();
        }
        self.internal_substate = InternalCaptureSubstate::DeviceError;
        self.sync_public_state(&mut events);
        PipelineTickReport {
            internal_substate: self.internal_substate,
            public_voice_state: self.public_state,
            emitted_ui_events: events,
            last_stt_result: None,
            session_exit: Some(VoiceSessionExitOutcome::DeviceError {
                reason: reason.into(),
            }),
        }
    }

    /// Обрабатывает один блок `16 кГц mono` и при завершении захвата отправляет финальный
    /// `InboundMessage` в `CoreHandle::submit` (или вызывает `CoreHandle::cancel` при команде «стоп»).
    pub async fn process_16k_chunk<V: Vad>(
        &mut self,
        chunk_16k: &[f32],
        chunk_start_sample: u64,
        vad: &mut V,
        voice_meta: &VoiceMeta,
        core: Option<&CoreHandle>,
    ) -> Result<PipelineTickReport, VoiceError> {
        let mut emitted_ui_events = Vec::new();
        let chunk_end_sample = chunk_start_sample + (chunk_16k.len() as u64);
        self.history.push_samples(chunk_16k, Some(chunk_start_sample));

        // Если мы уже в фазе активного захвата запроса после WakeConfirmed:
        if self.active_capture.is_some() {
            return self
                .step_active_capture(
                    chunk_16k,
                    chunk_start_sample,
                    chunk_end_sample,
                    vad,
                    voice_meta,
                    core,
                    &mut emitted_ui_events,
                )
                .await;
        }

        // Фаза ожидания Wake (до WakeConfirmed никакие PartialTranscript не публикуются!)
        let mut wake_ui_events = Vec::new();
        let outcome = self.wake_pipeline.process_16k_chunk(
            chunk_16k,
            chunk_start_sample,
            &mut self.history,
            vad,
            &mut wake_ui_events,
        )?;

        for ev in wake_ui_events {
            match ev {
                UiEvent::VoiceState { state, .. } => {
                    self.internal_substate = match state {
                        VoiceState::Standby => {
                            if self.active_request_thinking
                                || self.tts_generation_active
                                || self.tts_playback_queue_non_empty
                            {
                                InternalCaptureSubstate::ReadyForNextWake
                            } else {
                                InternalCaptureSubstate::Standby
                            }
                        }
                        VoiceState::SpeechDetected => InternalCaptureSubstate::SpeechDetected,
                        VoiceState::WakeScanning => InternalCaptureSubstate::WakeScanning,
                        VoiceState::WakeConfirmed => InternalCaptureSubstate::WakeConfirmed,
                        VoiceState::CapturingQuery => InternalCaptureSubstate::CapturingQuery,
                        VoiceState::Finalizing => InternalCaptureSubstate::Finalizing,
                        _ => self.internal_substate,
                    };
                    self.sync_public_state(&mut emitted_ui_events);
                }
                UiEvent::WakeDetected { .. } => {
                    emitted_ui_events.push(ev);
                }
                _ => {}
            }
        }

        match outcome {
            WakePipelineStepOutcome::Idle => Ok(PipelineTickReport {
                internal_substate: self.internal_substate,
                public_voice_state: self.public_state,
                emitted_ui_events,
                last_stt_result: None,
                session_exit: None,
            }),
            WakePipelineStepOutcome::CancelRequested {
                voice_session,
                target,
            } => {
                if let Some(c) = core {
                    c.cancel(target);
                }
                self.active_request_thinking = false;
                self.tts_generation_active = false;
                self.tts_playback_queue_non_empty = false;
                self.speculative_tracker.clear();
                self.internal_substate = InternalCaptureSubstate::Standby;
                self.sync_public_state(&mut emitted_ui_events);
                Ok(PipelineTickReport {
                    internal_substate: self.internal_substate,
                    public_voice_state: self.public_state,
                    emitted_ui_events,
                    last_stt_result: None,
                    session_exit: Some(VoiceSessionExitOutcome::ControlCommand {
                        voice_session,
                        command: "стоп".to_string(),
                    }),
                })
            }
            WakePipelineStepOutcome::WakeConfirmed(wake_event) => {
                // Передаём управление захватом запроса в VoiceSessionPipeline,
                // чтобы внутренний WakePipeline не выпустил дублирующий QueryCaptured.
                self.wake_pipeline.reset_to_listening();
                let anchor = self.history.record_wake_event(
                    wake_event.voice_session,
                    wake_event.wake_start_sample,
                    wake_event.wake_end_sample,
                    wake_event.detected_at,
                )?;
                if let Some(st) = self.streaming_stt.as_mut() {
                    st.reset();
                }
                self.speculative_tracker.clear();

                let followup_samples = (u64::from(INTERNAL_SAMPLE_RATE)
                    * u64::from(self.session_cfg.followup_window_ms))
                    / 1_000;
                let max_dur_samples = (u64::from(INTERNAL_SAMPLE_RATE)
                    * u64::from(self.session_cfg.max_duration_ms))
                    / 1_000;
                let has_immediate_trailing = !wake_event.trailing_query_text.trim().is_empty();

                // Если в том же аудиочанке после wake_end_sample уже есть сэмплы начала запроса —
                // подаём их в потоковый STT без потери первого слога (п. 4 `8.md`).
                if chunk_end_sample > wake_event.wake_end_sample {
                    let tail_start = wake_event.wake_end_sample.max(chunk_start_sample);
                    let offset = (tail_start - chunk_start_sample) as usize;
                    if offset < chunk_16k.len() {
                        self.feed_streaming_post_wake(
                            wake_event.voice_session,
                            &chunk_16k[offset..],
                            &mut emitted_ui_events,
                        )?;
                    }
                }

                self.active_capture = Some(ActiveCaptureSession {
                    voice_session: wake_event.voice_session,
                    anchor,
                    latest_partial_hint: wake_event.trailing_query_text.clone(),
                    speech_seen_after_wake: has_immediate_trailing,
                    speech_samples_accumulated: if has_immediate_trailing {
                        chunk_end_sample.saturating_sub(wake_event.wake_end_sample)
                    } else {
                        0
                    },
                    last_speech_sample: chunk_end_sample,
                    followup_deadline_sample: chunk_end_sample + followup_samples,
                    max_duration_deadline_sample: chunk_end_sample + max_dur_samples,
                    followup_ready_cue_emitted: !has_immediate_trailing,
                    wake_event,
                });
                self.internal_substate = InternalCaptureSubstate::CapturingQuery;
                self.sync_public_state(&mut emitted_ui_events);

                Ok(PipelineTickReport {
                    internal_substate: self.internal_substate,
                    public_voice_state: self.public_state,
                    emitted_ui_events,
                    last_stt_result: None,
                    session_exit: None,
                })
            }
            WakePipelineStepOutcome::QueryCaptured(captured) => {
                self.finalize_and_submit_segment(
                    captured.anchor.voice_session,
                    &captured.query_samples_16k,
                    &captured.initial_trailing_text,
                    SttFinalizationReason::EndPauseReached,
                    voice_meta,
                    core,
                    &mut emitted_ui_events,
                )
                .await
            }
        }
    }

    async fn step_active_capture<V: Vad>(
        &mut self,
        chunk_16k: &[f32],
        chunk_start_sample: u64,
        chunk_end_sample: u64,
        vad: &mut V,
        voice_meta: &VoiceMeta,
        core: Option<&CoreHandle>,
        emitted_ui_events: &mut Vec<UiEvent>,
    ) -> Result<PipelineTickReport, VoiceError> {
        let vad_ev = vad.accept(chunk_16k, chunk_start_sample)?;
        let voice_session = self
            .active_capture
            .as_ref()
            .expect("checked Some above")
            .voice_session;

        // Подаём аудио после WakeConfirmed в потоковый распознаватель для PartialTranscript
        self.feed_streaming_post_wake(voice_session, chunk_16k, emitted_ui_events)?;

        let mut cap = self.active_capture.take().expect("checked Some above");
        if let Some(st) = self.streaming_stt.as_ref() {
            if let Some(p) = st.partial() {
                cap.latest_partial_hint = p.partial_text.clone();
            }
        }

        let hangover_samples =
            (u64::from(INTERNAL_SAMPLE_RATE) * u64::from(self.session_cfg.hangover_ms)) / 1_000;
        let min_speech_samples =
            (u64::from(INTERNAL_SAMPLE_RATE) * u64::from(self.session_cfg.min_speech_ms)) / 1_000;

        if vad_ev.is_speech_active() {
            cap.speech_seen_after_wake = true;
            cap.speech_samples_accumulated = cap
                .speech_samples_accumulated
                .saturating_add(chunk_16k.len() as u64);
            cap.last_speech_sample = chunk_end_sample;
            self.internal_substate = InternalCaptureSubstate::CapturingQuery;
            self.sync_public_state(emitted_ui_events);
        } else if cap.speech_seen_after_wake
            && chunk_end_sample.saturating_sub(cap.last_speech_sample) > hangover_samples
        {
            // Внутренний подшаг Endpointing (накапливается пауза конца фразы;
            // публично остаётся CapturingQuery — п. 4 `8.md`).
            self.internal_substate = InternalCaptureSubstate::Endpointing;
            self.sync_public_state(emitted_ui_events);
        }

        let effective_pause_ms = self
            .session_cfg
            .effective_end_pause_ms(&cap.latest_partial_hint);
        let end_pause_samples =
            (u64::from(INTERNAL_SAMPLE_RATE) * u64::from(effective_pause_ms)) / 1_000;

        let enough_speech = cap.speech_samples_accumulated >= min_speech_samples
            || !cap.wake_event.trailing_query_text.trim().is_empty();
        let silence_elapsed = chunk_end_sample.saturating_sub(cap.last_speech_sample);

        // 1. Проверка follow-up окна при тишине после одиночного «Джарвис»
        if !cap.speech_seen_after_wake && chunk_end_sample >= cap.followup_deadline_sample {
            self.speculative_tracker.clear();
            if let Some(st) = self.streaming_stt.as_mut() {
                st.reset();
            }
            self.internal_substate = if self.active_request_thinking
                || self.tts_generation_active
                || self.tts_playback_queue_non_empty
            {
                InternalCaptureSubstate::ReadyForNextWake
            } else {
                InternalCaptureSubstate::Standby
            };
            self.sync_public_state(emitted_ui_events);
            return Ok(PipelineTickReport {
                internal_substate: self.internal_substate,
                public_voice_state: self.public_state,
                emitted_ui_events: std::mem::take(emitted_ui_events),
                last_stt_result: None,
                session_exit: Some(VoiceSessionExitOutcome::NoSpeech {
                    voice_session: cap.voice_session,
                }),
            });
        }

        // 2. Проверка завершения по end_pause или max_duration
        let reached_end_pause =
            cap.speech_seen_after_wake && enough_speech && silence_elapsed >= end_pause_samples;
        let reached_max_duration = chunk_end_sample >= cap.max_duration_deadline_sample;

        if reached_end_pause || reached_max_duration {
            let reason = if reached_max_duration {
                SttFinalizationReason::MaxDurationReached
            } else {
                SttFinalizationReason::EndPauseReached
            };
            let q_start = cap
                .anchor
                .wake_end_sample
                .max(self.history.oldest_available_sample_index())
                .min(chunk_end_sample);
            let mut query_samples_16k = Vec::new();
            if chunk_end_sample > q_start {
                self.history
                    .extract_exact_range(q_start, chunk_end_sample, &mut query_samples_16k)?;
            }
            return self
                .finalize_and_submit_segment(
                    cap.voice_session,
                    &query_samples_16k,
                    &cap.wake_event.trailing_query_text,
                    reason,
                    voice_meta,
                    core,
                    emitted_ui_events,
                )
                .await;
        }

        self.active_capture = Some(cap);
        Ok(PipelineTickReport {
            internal_substate: self.internal_substate,
            public_voice_state: self.public_state,
            emitted_ui_events: std::mem::take(emitted_ui_events),
            last_stt_result: None,
            session_exit: None,
        })
    }

    /// Принудительно финализирует активную сессию на конце файла (например, при `jarvis voice replay`).
    pub async fn flush_at_eof(
        &mut self,
        voice_meta: &VoiceMeta,
        core: Option<&CoreHandle>,
    ) -> Result<Option<PipelineTickReport>, VoiceError> {
        let Some(cap) = self.active_capture.take() else {
            return Ok(None);
        };
        let mut emitted_ui_events = Vec::new();
        let latest_idx = self.history.latest_sample_index();
        let q_start = cap
            .anchor
            .wake_end_sample
            .max(self.history.oldest_available_sample_index())
            .min(latest_idx);
        let mut query_samples_16k = Vec::new();
        if latest_idx > q_start {
            self.history
                .extract_exact_range(q_start, latest_idx, &mut query_samples_16k)?;
        }
        let report = self
            .finalize_and_submit_segment(
                cap.voice_session,
                &query_samples_16k,
                &cap.wake_event.trailing_query_text,
                SttFinalizationReason::ExplicitFlush,
                voice_meta,
                core,
                &mut emitted_ui_events,
            )
            .await?;
        Ok(Some(report))
    }

    fn feed_streaming_post_wake(
        &mut self,
        voice_session: VoiceSessionId,
        samples_16k: &[f32],
        emitted_ui_events: &mut Vec<UiEvent>,
    ) -> Result<(), VoiceError> {
        let Some(st) = self.streaming_stt.as_mut() else {
            return Ok(());
        };
        if !st.availability().is_ready() {
            return Ok(());
        }
        if let Some(partial_ev) = st.accept_audio_16k(voice_session, samples_16k)? {
            self.speculative_tracker.on_post_wake_partial(&partial_ev);
            emitted_ui_events.push(UiEvent::PartialTranscript {
                voice_session: partial_ev.voice_session,
                revision: partial_ev.revision,
                text: partial_ev.partial_text,
            });
        }
        Ok(())
    }

    async fn finalize_and_submit_segment(
        &mut self,
        voice_session: VoiceSessionId,
        query_samples_16k: &[f32],
        initial_trailing_text: &str,
        reason: SttFinalizationReason,
        voice_meta: &VoiceMeta,
        core: Option<&CoreHandle>,
        emitted_ui_events: &mut Vec<UiEvent>,
    ) -> Result<PipelineTickReport, VoiceError> {
        self.internal_substate = InternalCaptureSubstate::Finalizing;
        self.sync_public_state(emitted_ui_events);

        // Выбираем финальный STT: сначала OfflineRecognizer (GigaAM-v2), иначе StreamingRecognizer::finalize,
        // иначе начальный trailing_query_text из подтвердившего wake-ASR.
        let mut stt_result = if let Some(off) = self
            .offline_stt
            .as_mut()
            .filter(|o| o.availability().is_ready())
        {
            let res = off.recognize(query_samples_16k, reason, true)?;
            if let Some(st) = self.streaming_stt.as_mut() {
                st.reset();
            }
            res
        } else if let Some(st) = self
            .streaming_stt
            .as_mut()
            .filter(|s| s.availability().is_ready())
        {
            st.finalize(reason, true)?
        } else {
            let norm = self.normalizer.normalize(initial_trailing_text, true);
            SttResult {
                raw_text: norm.raw_text,
                normalized_text: norm.normalized_text,
                timestamps: Vec::new(),
                model: crate::voice::stt::SttModelMetadata {
                    backend_id: "wake-trailing-fallback".to_string(),
                    model_key: "wake_asr".to_string(),
                    artifact_sha256: None,
                    expected_sample_rate_hz: INTERNAL_SAMPLE_RATE,
                    chunk_size_ms: None,
                    is_streaming: true,
                    is_test_double: false,
                },
                finalization_reason: reason,
                warnings: norm.warnings,
            }
        };

        // Если после wake-окна запрос уже содержал начальную фразу в `initial_trailing_text`,
        // а пост-wake сегмент оказался пустым, используем нормализованный `initial_trailing_text`.
        if stt_result.normalized_text.trim().is_empty() && !initial_trailing_text.trim().is_empty()
        {
            let norm = self.normalizer.normalize(initial_trailing_text, true);
            stt_result.raw_text = norm.raw_text;
            stt_result.normalized_text = norm.normalized_text;
            stt_result.warnings = norm.warnings;
        }

        let norm_check = self.normalizer.normalize(&stt_result.normalized_text, false);
        self.speculative_tracker.clear();

        match norm_check.kind {
            NormalizedUtteranceKind::EmptyQuery => {
                self.internal_substate = InternalCaptureSubstate::Standby;
                self.sync_public_state(emitted_ui_events);
                Ok(PipelineTickReport {
                    internal_substate: self.internal_substate,
                    public_voice_state: self.public_state,
                    emitted_ui_events: std::mem::take(emitted_ui_events),
                    last_stt_result: Some(stt_result),
                    session_exit: Some(VoiceSessionExitOutcome::NoSpeech { voice_session }),
                })
            }
            NormalizedUtteranceKind::ControlCancelCommand { matched_word } => {
                if let Some(c) = core {
                    c.cancel(CancelTarget::CurrentInteractive(self.owner_user));
                }
                self.active_request_thinking = false;
                self.tts_generation_active = false;
                self.tts_playback_queue_non_empty = false;
                self.internal_substate = InternalCaptureSubstate::Standby;
                self.sync_public_state(emitted_ui_events);
                Ok(PipelineTickReport {
                    internal_substate: self.internal_substate,
                    public_voice_state: self.public_state,
                    emitted_ui_events: std::mem::take(emitted_ui_events),
                    last_stt_result: Some(stt_result),
                    session_exit: Some(VoiceSessionExitOutcome::ControlCommand {
                        voice_session,
                        command: matched_word,
                    }),
                })
            }
            NormalizedUtteranceKind::UserQuery => {
                let inbound = InboundMessage {
                    channel: Channel::Voice,
                    user: self.owner_user,
                    session: self.dialogue_session,
                    text: stt_result.normalized_text.clone(),
                    raw_text: Some(stt_result.raw_text.clone()),
                    voice: Some(voice_meta.clone()),
                    received_at: jiff::Timestamp::now(),
                };

                let req_id = if let Some(c) = core {
                    let handle = c
                        .submit_with_options(
                            inbound.clone(),
                            Priority::ActiveInteractive,
                            None,
                            None,
                        )
                        .await
                        .map_err(|e| VoiceError::Stt(format!("CoreHandle::submit error: {e}")))?;
                    handle.id
                } else {
                    RequestId::new_v7()
                };

                // Внутренний подшаг Submitted -> публично VoiceState::Thinking (п. 4 `8.md`)
                self.active_request_thinking = true;
                self.internal_substate = InternalCaptureSubstate::Submitted;
                self.sync_public_state(emitted_ui_events);
                // Переводим внутренний автомат захвата в ReadyForNextWake; публично остаётся Thinking!
                self.internal_substate = InternalCaptureSubstate::ReadyForNextWake;
                self.sync_public_state(emitted_ui_events);

                let exit = if reason == SttFinalizationReason::MaxDurationReached {
                    VoiceSessionExitOutcome::MaxDuration {
                        voice_session,
                        request_id: Some(req_id),
                    }
                } else {
                    VoiceSessionExitOutcome::SubmittedRequest {
                        voice_session,
                        request_id: req_id,
                        inbound,
                    }
                };

                Ok(PipelineTickReport {
                    internal_substate: self.internal_substate,
                    public_voice_state: self.public_state,
                    emitted_ui_events: std::mem::take(emitted_ui_events),
                    last_stt_result: Some(stt_result),
                    session_exit: Some(exit),
                })
            }
        }
    }

    fn sync_public_state(&mut self, emitted_ui_events: &mut Vec<UiEvent>) {
        let tts_speaking_effective =
            self.tts_generation_active || self.tts_playback_queue_non_empty;
        let next_public = self.internal_substate.to_public_voice_state(
            self.active_request_thinking,
            tts_speaking_effective,
        );
        if self.public_state != next_public {
            self.public_state = next_public;
            emitted_ui_events.push(UiEvent::VoiceState {
                state: next_public,
                at: jiff::Timestamp::now(),
            });
        }
    }

    /// Прогоняет весь детерминированный `AudioInputSource` от начала до конца (для `jarvis voice replay`).
    pub async fn replay_all_from_source<S: AudioInputSource, V: Vad>(
        &mut self,
        source: &mut S,
        vad: &mut V,
        core: Option<&CoreHandle>,
    ) -> Result<Vec<PipelineTickReport>, VoiceError> {
        let meta = source.voice_meta();
        let mut reports = Vec::new();
        while let Some(chunk) = source.next_16k_chunk()? {
            let rep = self
                .process_16k_chunk(&chunk.samples, chunk.start_sample_index, vad, &meta, core)
                .await?;
            if !rep.emitted_ui_events.is_empty() || rep.session_exit.is_some() {
                reports.push(rep);
            }
        }
        if let Some(eof_rep) = self.flush_at_eof(&meta, core).await? {
            reports.push(eof_rep);
        }
        Ok(reports)
    }
}