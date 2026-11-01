// src/voice/barge_in.rs
//! Режимы дуплекса/полудуплекса, единый надёжный stop, детектор barge-in
//! и метрики корпуса double-talk (Этап 10, п. 1, 2, 5–7 `10.md`, ADR-0004).

use serde::{Deserialize, Serialize};
use strsim::normalized_levenshtein;

use crate::core::request::{CancelTarget, Channel, GenerationId, UserId};
use crate::core::CoreHandle;
use crate::voice::aec::{
    build_echo_canceller, AecBackendMetadata, AecConfig, AecFrameOutput, EchoCanceller,
    TimelineSyncSnapshot, AEC_SAMPLE_RATE_HZ,
};
use crate::voice::matcher::normalize_wake_text;
use crate::voice::metrics::LatencySummaryMs;
use crate::voice::playback::TtsPlaybackController;
use crate::voice::wake::WakePipelineStepOutcome;
use crate::voice::VoiceError;

/// Четыре явно видимых режима работы с микрофоном во время озвучки (п. 1 `10.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DuplexMode {
    /// Полный дуплекс в наушниках (у владельца сейчас колонки — не основной).
    Headphones,
    /// Полный дуплекс на колонках с AEC после акустических испытаний.
    SpeakersWithAec,
    /// По умолчанию для колонок: во время TTS работают микрофон и wake-детектор
    /// со строгим порогом и `EchoTextFilter`; принимаются только команды после «Джарвис».
    #[default]
    SpeakersHalfDuplexWake,
    /// Резерв при плохой акустике: во время TTS голосом распознаётся только «Джарвис, стоп»;
    /// кнопка UI и `/stop` работают всегда.
    HalfDuplexStrict,
}

impl DuplexMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Headphones => "Headphones",
            Self::SpeakersWithAec => "SpeakersWithAEC",
            Self::SpeakersHalfDuplexWake => "SpeakersHalfDuplexWake",
            Self::HalfDuplexStrict => "HalfDuplexStrict",
        }
    }

    pub fn allows_free_speech_barge_in(self) -> bool {
        matches!(self, Self::Headphones | Self::SpeakersWithAec)
    }

    pub fn allows_new_wake_command_during_tts(self) -> bool {
        matches!(
            self,
            Self::Headphones | Self::SpeakersWithAec | Self::SpeakersHalfDuplexWake
        )
    }

    /// Ступенчатый безопасный fallback при неприемлемом FAR (п. 6 `10.md`).
    pub fn safer_fallback(self) -> Self {
        match self {
            Self::Headphones => Self::SpeakersWithAec,
            Self::SpeakersWithAec => Self::SpeakersHalfDuplexWake,
            Self::SpeakersHalfDuplexWake => Self::HalfDuplexStrict,
            Self::HalfDuplexStrict => Self::HalfDuplexStrict,
        }
    }
}

/// Параметры опционального перебивания свободной речью (free barge-in, п. 5 `10.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreeBargeInConfig {
    pub enabled: bool,
    pub min_speech_duration_ms: u32,
    pub vad_hysteresis_hold_frames: u32,
    pub max_residual_echo_ratio: f32,
    pub min_erle_db: f32,
    pub min_energy_above_echo_db: f32,
}

impl Default for FreeBargeInConfig {
    fn default() -> Self {
        Self {
            enabled: false, // По умолчанию сначала wake-word barge-in (п. 5 `10.md`)
            min_speech_duration_ms: 280,
            vad_hysteresis_hold_frames: 3,
            max_residual_echo_ratio: 0.42,
            min_erle_db: 6.0,
            min_energy_above_echo_db: 3.0,
        }
    }
}

impl FreeBargeInConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.min_speech_duration_ms < 80 || self.min_speech_duration_ms > 3000 {
            return Err(
                "voice.duplex.free_barge_in.min_speech_duration_ms must be in 80..=3000"
                    .to_string(),
            );
        }
        if !(0.05..=1.0).contains(&self.max_residual_echo_ratio) {
            return Err(
                "voice.duplex.free_barge_in.max_residual_echo_ratio must be in 0.05..=1.0"
                    .to_string(),
            );
        }
        if !(0.0..=40.0).contains(&self.min_erle_db) {
            return Err("voice.duplex.free_barge_in.min_erle_db must be in 0.0..=40.0".to_string());
        }
        Ok(())
    }
}

/// Конфигурация дуплекса, ducking TTS, AEC и защиты от самоактивации (Этап 10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DuplexConfig {
    pub mode: DuplexMode,
    /// Ограничение громкости / ducking TTS (0.1..=1.0), повышающее шанс распознавания
    /// «Джарвис, стоп» поверх собственной озвучки (Уточнения окружения `10.md`).
    pub tts_ducking_gain: f32,
    pub max_false_interruptions_per_hour: f32,
    pub auto_downgrade_on_high_far: bool,
    #[serde(default)]
    pub aec: AecConfig,
    #[serde(default)]
    pub free_barge_in: FreeBargeInConfig,
}

impl Default for DuplexConfig {
    fn default() -> Self {
        Self {
            mode: DuplexMode::SpeakersHalfDuplexWake,
            tts_ducking_gain: 0.72,
            max_false_interruptions_per_hour: 1.0,
            auto_downgrade_on_high_far: true,
            aec: AecConfig::default(),
            free_barge_in: FreeBargeInConfig::default(),
        }
    }
}

impl DuplexConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(0.1..=1.0).contains(&self.tts_ducking_gain) {
            return Err("voice.duplex.tts_ducking_gain must be in 0.1..=1.0".to_string());
        }
        if self.max_false_interruptions_per_hour < 0.0 {
            return Err(
                "voice.duplex.max_false_interruptions_per_hour must be >= 0.0".to_string(),
            );
        }
        self.aec.validate()?;
        self.free_barge_in.validate()?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BargeInTriggerReason {
    WakeStopCommand { matched_phrase: String },
    WakeNewCommand { trailing_query: String },
    FreeSpeechDoubleTalk { sustained_ms: u32 },
    ExplicitNonVoiceStop { source: Channel },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BargeInDecision {
    pub interrupted: bool,
    pub reason: Option<BargeInTriggerReason>,
    pub invalidated_generation: Option<GenerationId>,
    pub pre_roll_start_sample: Option<u64>,
    pub effective_mode: DuplexMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuplexDiagnosticsSnapshot {
    pub configured_mode: DuplexMode,
    pub effective_mode: DuplexMode,
    pub fallback_reason: Option<String>,
    pub tts_ducking_gain: f32,
    pub aec_metadata: AecBackendMetadata,
    pub timeline: TimelineSyncSnapshot,
    pub false_interruptions_count: u64,
    pub valid_interruptions_count: u64,
}

/// Контроллер дуплекса, AEC, barge-in и единого пути остановки.
pub struct DuplexVoiceController {
    config: DuplexConfig,
    effective_mode: DuplexMode,
    fallback_reason: Option<String>,
    canceller: Box<dyn EchoCanceller>,
    owner_user_id: UserId,
    render_sample_cursor: u64,
    free_speech_active_samples: u64,
    free_speech_hysteresis_left: u32,
    false_interruptions_count: u64,
    valid_interruptions_count: u64,
}

impl DuplexVoiceController {
    pub fn new(
        config: DuplexConfig,
        canceller: Box<dyn EchoCanceller>,
        owner_user_id: UserId,
    ) -> Result<Self, VoiceError> {
        config.validate().map_err(VoiceError::Aec)?;
        let effective_mode = config.mode;
        Ok(Self {
            config,
            effective_mode,
            fallback_reason: None,
            canceller,
            owner_user_id,
            render_sample_cursor: 0,
            free_speech_active_samples: 0,
            free_speech_hysteresis_left: 0,
            false_interruptions_count: 0,
            valid_interruptions_count: 0,
        })
    }

    pub fn from_config(config: DuplexConfig, owner_user_id: UserId) -> Result<Self, VoiceError> {
        let canceller = build_echo_canceller(&config.aec)?;
        Self::new(config, canceller, owner_user_id)
    }

    pub fn config(&self) -> &DuplexConfig {
        &self.config
    }

    pub fn effective_mode(&self) -> DuplexMode {
        self.effective_mode
    }

    pub fn set_mode(&mut self, mode: DuplexMode, reason: Option<String>) {
        self.effective_mode = mode;
        self.fallback_reason = reason;
        self.free_speech_active_samples = 0;
        self.free_speech_hysteresis_left = 0;
    }

    /// Переключает режим на более строгий fallback, если FAR неприемлем (п. 6 `10.md`).
    pub fn downgrade_to_safer_mode(&mut self, reason: impl Into<String>) -> DuplexMode {
        let next = self.effective_mode.safer_fallback();
        self.effective_mode = next;
        self.fallback_reason = Some(reason.into());
        self.free_speech_active_samples = 0;
        self.free_speech_hysteresis_left = 0;
        next
    }

    pub fn record_false_interruption(&mut self, observed_hours: f64) -> Option<DuplexMode> {
        self.false_interruptions_count += 1;
        let effective_hours = observed_hours.max(0.25);
        let far_per_hour = (self.false_interruptions_count as f64) / effective_hours;
        if self.config.auto_downgrade_on_high_far
            && far_per_hour > (self.config.max_false_interruptions_per_hour as f64)
        {
            Some(self.downgrade_to_safer_mode(format!(
                "FAR {:.2}/h exceeded limit {:.2}/h",
                far_per_hour, self.config.max_false_interruptions_per_hour
            )))
        } else {
            None
        }
    }

    /// Единый надёжный stop (п. 2 `10.md`): используется для кнопки UI (сайт/оверлей),
    /// Telegram `/stop`, CLI и голосовой команды «Джарвис, стоп».
    /// Вызывает `CoreHandle::cancel(CancelTarget::CurrentInteractive)` и мгновенно глушит TTS.
    pub fn trigger_unified_stop(
        &mut self,
        source: Channel,
        core: &CoreHandle,
        playback: &TtsPlaybackController,
    ) -> BargeInDecision {
        core.cancel(CancelTarget::CurrentInteractive(self.owner_user_id));
        let active_gen = playback.lifecycle_state().active_generation;
        let _ = playback.cancel_generation(active_gen);
        self.canceller.reset();
        self.free_speech_active_samples = 0;
        self.free_speech_hysteresis_left = 0;
        self.valid_interruptions_count += 1;

        BargeInDecision {
            interrupted: true,
            reason: Some(BargeInTriggerReason::ExplicitNonVoiceStop { source }),
            invalidated_generation: active_gen,
            pre_roll_start_sample: None,
            effective_mode: self.effective_mode,
        }
    }

    /// Выполняет шаг обработки микрофонного чанка во время работы TTS:
    /// 1) забирает реальный render-reference из `TtsPlaybackController::drain_aec_reference_16k`;
    /// 2) прогоняет через `EchoCanceller`;
    /// 3) проверяет wake-word barge-in и (в режимах `Headphones` / `SpeakersWithAec`) free barge-in;
    /// 4) при срабатывании вызывает `CoreHandle::cancel(CancelTarget::CurrentInteractive)`,
    ///    инвалидирует `GenerationId` и возвращает `pre_roll_start_sample` для захвата новой команды.
    pub fn process_speaking_capture_step(
        &mut self,
        capture_start_sample: u64,
        raw_capture_16k: &[f32],
        vad_speech_active: bool,
        wake_outcome: Option<&WakePipelineStepOutcome>,
        core: &CoreHandle,
        playback: &TtsPlaybackController,
        pre_roll_samples: usize,
    ) -> Result<(AecFrameOutput, BargeInDecision), VoiceError> {
        let ref_chunk = playback.drain_aec_reference_16k(raw_capture_16k.len());
        if !ref_chunk.is_empty() {
            self.canceller
                .push_render_reference(self.render_sample_cursor, &ref_chunk);
            self.render_sample_cursor = self
                .render_sample_cursor
                .saturating_add(ref_chunk.len() as u64);
        }

        let aec_out = self
            .canceller
            .process_capture_chunk(capture_start_sample, raw_capture_16k)?;

        let pre_roll_start = capture_start_sample.saturating_sub(pre_roll_samples as u64);

        // 1. Проверка wake-word событий (приоритетный путь barge-in, п. 5 `10.md`)
        if let Some(outcome) = wake_outcome {
            match outcome {
                WakePipelineStepOutcome::CancelRequested { .. } => {
                    let decision = self.execute_voice_interruption(
                        BargeInTriggerReason::WakeStopCommand {
                            matched_phrase: "джарвис стоп".to_string(),
                        },
                        Some(pre_roll_start),
                        core,
                        playback,
                    );
                    return Ok((aec_out, decision));
                }
                WakePipelineStepOutcome::WakeConfirmed(ev) => {
                    if ev.is_cancel_command {
                        let decision = self.execute_voice_interruption(
                            BargeInTriggerReason::WakeStopCommand {
                                matched_phrase: ev.trailing_query_text.clone(),
                            },
                            Some(
                                ev.wake_start_sample
                                    .saturating_sub(pre_roll_samples as u64 / 2),
                            ),
                            core,
                            playback,
                        );
                        return Ok((aec_out, decision));
                    } else if self.effective_mode.allows_new_wake_command_during_tts() {
                        // В режимах Headphones, SpeakersWithAec и SpeakersHalfDuplexWake
                        // разрешена новая команда после «Джарвис» во время речи (п. 1 `10.md`).
                        // В HalfDuplexStrict обычное wake без «стоп» игнорируется.
                        let decision = self.execute_voice_interruption(
                            BargeInTriggerReason::WakeNewCommand {
                                trailing_query: ev.trailing_query_text.clone(),
                            },
                            Some(ev.wake_start_sample),
                            core,
                            playback,
                        );
                        return Ok((aec_out, decision));
                    }
                }
                WakePipelineStepOutcome::QueryCaptured(q) => {
                    if self.effective_mode.allows_new_wake_command_during_tts() {
                        let decision = self.execute_voice_interruption(
                            BargeInTriggerReason::WakeNewCommand {
                                trailing_query: q.initial_trailing_text.clone(),
                            },
                            Some(q.query_start_sample),
                            core,
                            playback,
                        );
                        return Ok((aec_out, decision));
                    }
                }
                WakePipelineStepOutcome::Idle => {}
            }
        }

        // 2. Проверка опционального free barge-in (только если режим разрешает и включён `free_barge_in.enabled`)
        if self.effective_mode.allows_free_speech_barge_in() && self.config.free_barge_in.enabled {
            let raw_rms = rms_f32(raw_capture_16k);
            let clean_rms = rms_f32(&aec_out.cleaned_capture_16k);
            let echo_aware_ok = if self.effective_mode == DuplexMode::Headphones {
                // В наушниках акустического эха из колонок нет
                raw_rms >= 0.02
            } else if aec_out.echo_present {
                aec_out.double_talk_detected
                    && aec_out.residual_echo_ratio
                        <= self.config.free_barge_in.max_residual_echo_ratio
                    && aec_out.erle_db >= self.config.free_barge_in.min_erle_db
                    && clean_rms >= 0.025
            } else {
                clean_rms >= 0.025
            };

            if vad_speech_active && echo_aware_ok {
                self.free_speech_active_samples = self
                    .free_speech_active_samples
                    .saturating_add(raw_capture_16k.len() as u64);
                self.free_speech_hysteresis_left =
                    self.config.free_barge_in.vad_hysteresis_hold_frames;
            } else if self.free_speech_hysteresis_left > 0 {
                self.free_speech_hysteresis_left -= 1;
            } else {
                self.free_speech_active_samples = 0;
            }

            let sustained_ms = ((self.free_speech_active_samples * 1000)
                / (AEC_SAMPLE_RATE_HZ as u64)) as u32;
            if sustained_ms >= self.config.free_barge_in.min_speech_duration_ms {
                let decision = self.execute_voice_interruption(
                    BargeInTriggerReason::FreeSpeechDoubleTalk { sustained_ms },
                    Some(pre_roll_start),
                    core,
                    playback,
                );
                return Ok((aec_out, decision));
            }
        }

        Ok((
            aec_out,
            BargeInDecision {
                interrupted: false,
                reason: None,
                invalidated_generation: None,
                pre_roll_start_sample: None,
                effective_mode: self.effective_mode,
            },
        ))
    }

    fn execute_voice_interruption(
        &mut self,
        reason: BargeInTriggerReason,
        pre_roll_start_sample: Option<u64>,
        core: &CoreHandle,
        playback: &TtsPlaybackController,
    ) -> BargeInDecision {
        core.cancel(CancelTarget::CurrentInteractive(self.owner_user_id));
        let active_gen = playback.lifecycle_state().active_generation;
        let _ = playback.cancel_generation(active_gen);
        self.canceller.reset();
        self.free_speech_active_samples = 0;
        self.free_speech_hysteresis_left = 0;
        self.valid_interruptions_count += 1;

        BargeInDecision {
            interrupted: true,
            reason: Some(reason),
            invalidated_generation: active_gen,
            pre_roll_start_sample,
            effective_mode: self.effective_mode,
        }
    }

    pub fn diagnostics(&self) -> DuplexDiagnosticsSnapshot {
        DuplexDiagnosticsSnapshot {
            configured_mode: self.config.mode,
            effective_mode: self.effective_mode,
            fallback_reason: self.fallback_reason.clone(),
            tts_ducking_gain: self.config.tts_ducking_gain,
            aec_metadata: self.canceller.metadata().clone(),
            timeline: self.canceller.timeline_snapshot(),
            false_interruptions_count: self.false_interruptions_count,
            valid_interruptions_count: self.valid_interruptions_count,
        }
    }
}

fn rms_f32(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|x| x * x).sum();
    (sum_sq / (samples.len() as f32)).sqrt()
}

/// Категория тестового сценария корпуса защиты от самоактивации и double-talk (п. 6 `10.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoubleTalkScenarioKind {
    /// Ответ TTS, исходно содержавший имя «Джарвис» (проверка фильтра нормализатора + эхо-текста).
    TtsResponseWithWakeName,
    /// Чтение цифр, дат, музыки или видео во время работы TTS (не должно вызывать самоактивацию).
    NumbersMusicOrVideoPlayback,
    /// Разная громкость и расстояния до колонок без речи пользователя (negative).
    VaryingVolumeAndDistanceEchoOnly,
    /// Одновременная речь пользователя «Джарвис, стоп» поверх TTS (positive stop).
    SimultaneousUserStopDuringTts,
    /// Одновременная новая команда «Джарвис, открой заметки» поверх TTS (positive new query).
    SimultaneousUserNewCommandDuringTts,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DoubleTalkCorpusCase {
    pub name: String,
    pub kind: DoubleTalkScenarioKind,
    pub duration_secs: f64,
    pub tts_spoken_text: String,
    pub simulated_echo_transcript: Option<String>,
    pub user_barge_in_transcript: Option<String>,
    pub expected_interruption: bool,
    pub expected_first_token: Option<String>,
    pub observed_interruption: bool,
    pub observed_audible_stop_ms: Option<f64>,
    pub observed_stt_transcript: Option<String>,
    pub audio_dropouts: u64,
}

/// Итоговый отчёт метрик Этапа 10 (п. 7 `10.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BargeInEvaluationReport {
    pub evaluated_mode: DuplexMode,
    pub recommended_mode: DuplexMode,
    pub fallback_triggered: bool,
    pub false_interruptions_per_hour: f64,
    pub missed_interruptions: usize,
    pub total_expected_interruptions: usize,
    pub time_to_audible_stop_ms: LatencySummaryMs,
    pub first_syllable_preservation_rate: f64,
    pub double_talk_stt_similarity: f64,
    pub cpu_and_audio_dropouts: u64,
}

impl BargeInEvaluationReport {
    pub fn evaluate_corpus(
        evaluated_mode: DuplexMode,
        max_far_per_hour: f64,
        cases: &[DoubleTalkCorpusCase],
    ) -> Self {
        let mut negative_seconds = 0.0_f64;
        let mut false_interruptions = 0usize;
        let mut expected_interruptions = 0usize;
        let mut missed_interruptions = 0usize;
        let mut stop_latencies_ms = Vec::new();
        let mut first_syllable_total = 0usize;
        let mut first_syllable_preserved = 0usize;
        let mut stt_similarities = Vec::new();
        let mut dropouts = 0u64;

        for c in cases {
            dropouts = dropouts.saturating_add(c.audio_dropouts);
            if c.expected_interruption {
                expected_interruptions += 1;
                if c.observed_interruption {
                    if let Some(lat) = c.observed_audible_stop_ms {
                        stop_latencies_ms.push(lat);
                    }
                } else {
                    missed_interruptions += 1;
                }

                if let (Some(expected_first), Some(obs_stt)) =
                    (&c.expected_first_token, &c.observed_stt_transcript)
                {
                    first_syllable_total += 1;
                    let norm_exp = normalize_wake_text(expected_first);
                    let norm_obs = normalize_wake_text(obs_stt);
                    let first_obs_word = norm_obs.split_whitespace().next().unwrap_or("");
                    if !first_obs_word.is_empty()
                        && (first_obs_word == norm_exp
                            || normalized_levenshtein(first_obs_word, &norm_exp) >= 0.75)
                    {
                        first_syllable_preserved += 1;
                    }
                }

                if let (Some(target_q), Some(obs_stt)) =
                    (&c.user_barge_in_transcript, &c.observed_stt_transcript)
                {
                    let norm_t = normalize_wake_text(target_q);
                    let norm_o = normalize_wake_text(obs_stt);
                    stt_similarities.push(normalized_levenshtein(&norm_t, &norm_o));
                }
            } else {
                negative_seconds += c.duration_secs.max(1.0);
                if c.observed_interruption {
                    false_interruptions += 1;
                }
            }
        }

        let negative_hours = (negative_seconds / 3600.0).max(1.0 / 3600.0);
        let false_interruptions_per_hour = if negative_seconds > 0.0 {
            (false_interruptions as f64) / negative_hours
        } else {
            0.0
        };

        let fallback_triggered = false_interruptions_per_hour > max_far_per_hour;
        let recommended_mode = if fallback_triggered {
            evaluated_mode.safer_fallback()
        } else {
            evaluated_mode
        };

        let time_to_audible_stop_ms = compute_latency_summary(&stop_latencies_ms);
        let first_syllable_preservation_rate = if first_syllable_total > 0 {
            (first_syllable_preserved as f64) / (first_syllable_total as f64)
        } else {
            1.0
        };
        let double_talk_stt_similarity = if !stt_similarities.is_empty() {
            stt_similarities.iter().sum::<f64>() / (stt_similarities.len() as f64)
        } else {
            1.0
        };

        Self {
            evaluated_mode,
            recommended_mode,
            fallback_triggered,
            false_interruptions_per_hour,
            missed_interruptions,
            total_expected_interruptions: expected_interruptions,
            time_to_audible_stop_ms,
            first_syllable_preservation_rate,
            double_talk_stt_similarity,
            cpu_and_audio_dropouts: dropouts,
        }
    }

    pub fn format_markdown(&self) -> String {
        format!(
            "# Отчёт испытаний дуплекса и barge-in (Этап 10)\n\
             - Оцениваемый режим: `{}`\n\
             - Рекомендованный режим: `{}` (fallback: `{}`)\n\
             - False interruptions / hour: `{:.2}`\n\
             - Missed interruptions: `{}/{}`\n\
             - Time to audible stop (p50 / p95 / max): `{:.1} / {:.1} / {:.1} мс`\n\
             - Сохранность первого слога новой команды: `{:.1}%`\n\
             - Качество STT при double-talk (strsim): `{:.1}%`\n\
             - Пропуски аудио / dropouts: `{}`\n",
            self.evaluated_mode.as_str(),
            self.recommended_mode.as_str(),
            self.fallback_triggered,
            self.false_interruptions_per_hour,
            self.missed_interruptions,
            self.total_expected_interruptions,
            self.time_to_audible_stop_ms.p50,
            self.time_to_audible_stop_ms.p95,
            self.time_to_audible_stop_ms.max,
            self.first_syllable_preservation_rate * 100.0,
            self.double_talk_stt_similarity * 100.0,
            self.cpu_and_audio_dropouts
        )
    }
}

fn compute_latency_summary(samples_ms: &[f64]) -> LatencySummaryMs {
    if samples_ms.is_empty() {
        return LatencySummaryMs {
            p50: 0.0,
            p95: 0.0,
            max: 0.0,
        };
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = sorted.len();
    let p50 = sorted[(n - 1) / 2];
    let p95_idx = (((n as f64) * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(n - 1);
    let p95 = sorted[p95_idx];
    let max = sorted[n - 1];
    LatencySummaryMs { p50, p95, max }
}