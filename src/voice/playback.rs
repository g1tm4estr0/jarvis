// src/voice/playback.rs
//! Очереди озвучки, ресемплинг к формату устройства, playback и мгновенная отмена (п. 1, 6, 8 `9.md`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::core::events::{SystemLevel, UiEvent};
use crate::core::request::{GenerationId, RequestId};
use crate::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};
use crate::voice::tts::{TtsConfig, TtsEngine, TtsSynthesisRequest};
use crate::voice::tts_cache::{TtsAudioCache, TtsCacheKeyInputs};
use crate::voice::tts_normalizer::{StatefulSentenceSplitter, TtsTextNormalizer};

use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};
use crate::core::events::VoiceState;

/// Согласованный формат выходного аудиоустройства `cpal` (п. 6 `9.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputDeviceFormat {
    pub device_name: String,
    pub sample_rate_hz: u32,
    pub channels: u8,
}

/// Причина отклонения или пропуска сегмента на входе TTS (п. 1 `9.md`, N13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SegmentSpeechRejection {
    PolicyTextOnly,
    UnverifiedSignificantSegment,
    DisputedVerificationState,
    StaleOrCancelledGeneration { generation: GenerationId },
    EmptyAfterNormalization,
    TextQueueFull { max_segments: usize },
    PcmDurationLimitExceeded { max_duration_ms: u32 },
    OutputDeviceUnavailable {
        fallback_to_text_only: bool,
        reason: String,
    },
}

/// Метрики отмены и очередей воспроизведения (п. 6, 8 `9.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TtsPlaybackMetricsSnapshot {
    pub segments_accepted: u64,
    pub segments_rejected_policy_or_unverified: u64,
    pub phrases_synthesized: u64,
    pub cache_hits: u64,
    pub late_chunks_dropped: u64,
    pub cancellations_count: u64,
    pub last_logical_stop_latency_ms: Option<u64>,
    pub last_audible_stop_latency_ms: Option<u64>,
    pub output_device_failures: u64,
}

/// Снимок состояния озвучки для связи с `VoiceSessionPipeline` и `EchoTextFilter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsSpeakingLifecycleState {
    pub is_speaking_or_queued: bool,
    pub active_request: Option<RequestId>,
    pub active_generation: Option<GenerationId>,
    pub current_tts_utterance: Option<String>,
}

/// Абстракция выходного аудио-синка (реальный `cpal` + `rtrb` либо тестовый приёмник).
pub trait AudioOutputSink: Send + Sync {
    fn output_format(&self) -> Result<OutputDeviceFormat, VoiceError>;
    /// Отправляет уже ресемплированные под частоту и каналы устройства сэмплы `f32`.
    fn enqueue_device_pcm(
        &self,
        generation: GenerationId,
        interleaved_samples: &[f32],
    ) -> Result<(), VoiceError>;
    /// Мгновенно очищает буфер и глушит воспроизведение, возвращая задержку слышимой остановки в мс.
    fn stop_and_mute_immediately(&self) -> u64;
    fn queued_duration_ms(&self) -> u32;
    fn is_test_double(&self) -> bool;
}

/// Тестовый и headless аудио-синк с проверкой сбоев устройства и замером остановки (`is_test_double = true`).
pub struct InMemoryAudioOutputSink {
    format: OutputDeviceFormat,
    fail_device: AtomicBool,
    muted: AtomicBool,
    simulated_os_buffer_drain_ms: u64,
    queued_samples: Mutex<VecDeque<(GenerationId, Vec<f32>)>>,
}

impl InMemoryAudioOutputSink {
    pub fn new_test_double(
        device_name: impl Into<String>,
        sample_rate_hz: u32,
        channels: u8,
        simulated_os_buffer_drain_ms: u64,
    ) -> Self {
        Self {
            format: OutputDeviceFormat {
                device_name: device_name.into(),
                sample_rate_hz,
                channels,
            },
            fail_device: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            simulated_os_buffer_drain_ms,
            queued_samples: Mutex::new(VecDeque::new()),
        }
    }

    pub fn set_simulate_device_failure(&self, fail: bool) {
        self.fail_device.store(fail, Ordering::SeqCst);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    pub fn total_queued_interleaved_samples(&self) -> usize {
        self.queued_samples
            .lock()
            .unwrap()
            .iter()
            .map(|(_, v)| v.len())
            .sum()
    }

    pub fn pop_next_played_chunk(&self) -> Option<(GenerationId, Vec<f32>)> {
        self.queued_samples.lock().unwrap().pop_front()
    }
}

impl AudioOutputSink for InMemoryAudioOutputSink {
    fn output_format(&self) -> Result<OutputDeviceFormat, VoiceError> {
        if self.fail_device.load(Ordering::SeqCst) {
            return Err(VoiceError::StreamError {
                device: self.format.device_name.clone(),
                reason: "Выходное аудиоустройство недоступно или отключено".to_string(),
            });
        }
        Ok(self.format.clone())
    }

    fn enqueue_device_pcm(
        &self,
        generation: GenerationId,
        interleaved_samples: &[f32],
    ) -> Result<(), VoiceError> {
        if self.fail_device.load(Ordering::SeqCst) {
            return Err(VoiceError::StreamError {
                device: self.format.device_name.clone(),
                reason: "Сбой записи в выходное аудиоустройство".to_string(),
            });
        }
        self.muted.store(false, Ordering::SeqCst);
        self.queued_samples
            .lock()
            .unwrap()
            .push_back((generation, interleaved_samples.to_vec()));
        Ok(())
    }

    fn stop_and_mute_immediately(&self) -> u64 {
        self.muted.store(true, Ordering::SeqCst);
        self.queued_samples.lock().unwrap().clear();
        self.simulated_os_buffer_drain_ms
    }

    fn queued_duration_ms(&self) -> u32 {
        let total_samples = self.total_queued_interleaved_samples();
        let denom = (self.format.sample_rate_hz as usize)
            .saturating_mul(usize::from(self.format.channels.max(1)));
        if denom == 0 {
            return 0;
        }
        ((total_samples as u64 * 1000) / (denom as u64)) as u32
    }

    fn is_test_double(&self) -> bool {
        true
    }
}

#[derive(Debug)]
struct PlaybackInnerState {
    active_request: Option<RequestId>,
    active_generation: Option<GenerationId>,
    cancelled_generations: VecDeque<GenerationId>,
    splitter: StatefulSentenceSplitter,
    pending_phrases: VecDeque<(RequestId, GenerationId, String)>,
    current_tts_utterance: Option<String>,
    aec_reference_16k: VecDeque<f32>,
    speech_gain: f32,
    last_logical_stop_latency_ms: Option<u64>,
    last_audible_stop_latency_ms: Option<u64>,
}

const MAX_AEC_REFERENCE_SAMPLES_16K: usize = (INTERNAL_SAMPLE_RATE as usize) * 15;

/// Координатор озвучки `TtsPlaybackController` (принимает ТОЛЬКО `ResponseSegment` после gate, п. 1 `9.md`).
pub struct TtsPlaybackController {
    config: TtsConfig,
    normalizer: TtsTextNormalizer,
    cache: TtsAudioCache,
    engine: Arc<dyn TtsEngine>,
    sink: Arc<dyn AudioOutputSink>,
    abort_current_synth: Arc<AtomicBool>,
    inner: Mutex<PlaybackInnerState>,
    segments_accepted: AtomicU64,
    segments_rejected: AtomicU64,
    phrases_synthesized: AtomicU64,
    cache_hits: AtomicU64,
    late_chunks_dropped: AtomicU64,
    cancellations_count: AtomicU64,
    output_device_failures: AtomicU64,
}

impl TtsPlaybackController {
    pub fn new(
        config: TtsConfig,
        normalizer: TtsTextNormalizer,
        cache: TtsAudioCache,
        engine: Arc<dyn TtsEngine>,
        sink: Arc<dyn AudioOutputSink>,
    ) -> Self {
        let splitter = StatefulSentenceSplitter::new(config.splitter.clone());
        Self {
            config,
            normalizer,
            cache,
            engine,
            sink,
            abort_current_synth: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(PlaybackInnerState {
                active_request: None,
                active_generation: None,
                cancelled_generations: VecDeque::with_capacity(32),
                splitter,
                pending_phrases: VecDeque::new(),
                current_tts_utterance: None,
                aec_reference_16k: VecDeque::new(),
                speech_gain: 1.0,
                last_logical_stop_latency_ms: None,
                last_audible_stop_latency_ms: None,
            }),
            segments_accepted: AtomicU64::new(0),
            segments_rejected: AtomicU64::new(0),
            phrases_synthesized: AtomicU64::new(0),
            cache_hits: AtomicU64::new(0),
            late_chunks_dropped: AtomicU64::new(0),
            cancellations_count: AtomicU64::new(0),
            output_device_failures: AtomicU64::new(0),
        }
    }

    /// Единственная точка входа текста на озвучку: принимает только `ResponseSegment` после gate (п. 1 `9.md`).
    pub fn submit_verified_segment(
        &self,
        segment: &ResponseSegment,
    ) -> Result<usize, SegmentSpeechRejection> {
        // 1. Проверка политики публикации и состояния верификации (п. 1 `9.md`, инвариант N13)
        match segment.speech_policy {
            SpeechPolicy::TextOnly => {
                self.segments_rejected.fetch_add(1, Ordering::Relaxed);
                return Err(SegmentSpeechRejection::PolicyTextOnly);
            }
            SpeechPolicy::VerifyBeforeSpeak => {
                if segment.verification_state != VerificationState::Supported {
                    self.segments_rejected.fetch_add(1, Ordering::Relaxed);
                    return Err(SegmentSpeechRejection::UnverifiedSignificantSegment);
                }
            }
            SpeechPolicy::LowRiskStreaming => {
                if segment.verification_state == VerificationState::Disputed {
                    self.segments_rejected.fetch_add(1, Ordering::Relaxed);
                    return Err(SegmentSpeechRejection::DisputedVerificationState);
                }
            }
        }

        // Защита от утечки служебного JSON или разорванных тегов рассуждений
        if looks_like_leaked_internal_artifact(&segment.text) {
            self.segments_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(SegmentSpeechRejection::PolicyTextOnly);
        }

        // 2. Проверка актуальности GenerationId (защита от late chunks, инвариант N5)
        let ready_sentences = {
            let mut guard = self.inner.lock().unwrap();
            if guard.cancelled_generations.contains(&segment.generation) {
                self.late_chunks_dropped.fetch_add(1, Ordering::Relaxed);
                return Err(SegmentSpeechRejection::StaleOrCancelledGeneration {
                    generation: segment.generation,
                });
            }
            if let Some(current_gen) = guard.active_generation {
                if current_gen != segment.generation {
                    // Новый generation вытесняет старый только если старый не в списке отменённых,
                    // иначе если пришёл запоздалый пакет от прошлого запроса — отбрасываем.
                    if let Some(current_req) = guard.active_request {
                        if current_req == segment.request {
                            self.late_chunks_dropped.fetch_add(1, Ordering::Relaxed);
                            return Err(SegmentSpeechRejection::StaleOrCancelledGeneration {
                                generation: segment.generation,
                            });
                        }
                    }
                    guard.splitter.reset();
                    guard.pending_phrases.clear();
                }
            }
            guard.active_request = Some(segment.request);
            guard.active_generation = Some(segment.generation);

            if guard.pending_phrases.len() >= self.config.max_text_segments_queue {
                return Err(SegmentSpeechRejection::TextQueueFull {
                    max_segments: self.config.max_text_segments_queue,
                });
            }

            self.abort_current_synth.store(false, Ordering::SeqCst);
            guard.splitter.push_text(&segment.text)
        };

        self.segments_accepted.fetch_add(1, Ordering::Relaxed);
        self.process_extracted_sentences(segment.request, segment.generation, ready_sentences)
    }

    /// Сигнализирует об окончании текстового потока данного `generation` (flush остатка `StatefulSentenceSplitter`).
    pub fn finish_generation(
        &self,
        generation: GenerationId,
    ) -> Result<usize, SegmentSpeechRejection> {
        let (req_id, tail_opt) = {
            let mut guard = self.inner.lock().unwrap();
            if guard.cancelled_generations.contains(&generation)
                || guard.active_generation != Some(generation)
            {
                self.late_chunks_dropped.fetch_add(1, Ordering::Relaxed);
                return Err(SegmentSpeechRejection::StaleOrCancelledGeneration { generation });
            }
            let req = guard.active_request.unwrap_or_else(RequestId::new_v7);
            (req, guard.splitter.finish())
        };

        if let Some(tail) = tail_opt {
            self.process_extracted_sentences(req_id, generation, vec![tail])
        } else {
            Ok(0)
        }
    }

    /// Отмечает, что воспроизведение текущей очереди завершено устройством (переход в `Standby`).
    pub fn mark_playback_drained(&self, generation: GenerationId) {
        let mut guard = self.inner.lock().unwrap();
        if guard.active_generation == Some(generation) && self.sink.queued_duration_ms() == 0 {
            guard.current_tts_utterance = None;
            guard.active_generation = None;
            guard.active_request = None;
        }
    }

    /// Мгновенная отмена по `GenerationId` или полная остановка озвучки (п. 8 `9.md`).
    pub fn cancel_generation(&self, generation: Option<GenerationId>) -> Vec<UiEvent> {
        let started = Instant::now();
        self.abort_current_synth.store(true, Ordering::SeqCst);

        {
            let mut guard = self.inner.lock().unwrap();
            if let Some(target_gen) = generation {
                remember_cancelled(&mut guard.cancelled_generations, target_gen);
                guard
                    .pending_phrases
                    .retain(|(_, gen_id, _)| *gen_id != target_gen);
                if guard.active_generation == Some(target_gen) {
                    guard.splitter.reset();
                    guard.current_tts_utterance = None;
                    guard.active_generation = None;
                    guard.active_request = None;
                }
            } else {
                if let Some(active_gen) = guard.active_generation.take() {
                    remember_cancelled(&mut guard.cancelled_generations, active_gen);
                }
                guard.active_request = None;
                guard.splitter.reset();
                guard.pending_phrases.clear();
                guard.current_tts_utterance = None;
            }
            let logical_ms = started.elapsed().as_millis() as u64;
            guard.last_logical_stop_latency_ms = Some(logical_ms);
        }

        let sink_drain_ms = self.sink.stop_and_mute_immediately();
        let total_audible_ms = (started.elapsed().as_millis() as u64).saturating_add(sink_drain_ms);
        {
            let mut guard = self.inner.lock().unwrap();
            guard.last_audible_stop_latency_ms = Some(total_audible_ms);
        }

        self.cancellations_count.fetch_add(1, Ordering::Relaxed);

        vec![UiEvent::VoiceState {
            state: VoiceState::Standby,
            at: jiff::Timestamp::now(),
        }]
    }

    pub fn lifecycle_state(&self) -> TtsSpeakingLifecycleState {
        let guard = self.inner.lock().unwrap();
        let sink_busy = self.sink.queued_duration_ms() > 0;
        let has_pending = !guard.pending_phrases.is_empty();
        let is_speaking_or_queued =
            guard.active_generation.is_some() && (sink_busy || has_pending || guard.current_tts_utterance.is_some());

        TtsSpeakingLifecycleState {
            is_speaking_or_queued,
            active_request: guard.active_request,
            active_generation: guard.active_generation,
            current_tts_utterance: guard.current_tts_utterance.clone(),
        }
    }

    pub fn metrics_snapshot(&self) -> TtsPlaybackMetricsSnapshot {
        let guard = self.inner.lock().unwrap();
        TtsPlaybackMetricsSnapshot {
            segments_accepted: self.segments_accepted.load(Ordering::Relaxed),
            segments_rejected_policy_or_unverified: self.segments_rejected.load(Ordering::Relaxed),
            phrases_synthesized: self.phrases_synthesized.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            late_chunks_dropped: self.late_chunks_dropped.load(Ordering::Relaxed),
            cancellations_count: self.cancellations_count.load(Ordering::Relaxed),
            last_logical_stop_latency_ms: guard.last_logical_stop_latency_ms,
            last_audible_stop_latency_ms: guard.last_audible_stop_latency_ms,
            output_device_failures: self.output_device_failures.load(Ordering::Relaxed),
        }
    }

    /// Устанавливает коэффициент усиления / ducking TTS (`0.1..=1.0`, п. 3 `10.md`).
    pub fn set_speech_gain(&self, gain: f32) {
        let mut guard = self.inner.lock().unwrap();
        guard.speech_gain = gain.clamp(0.1, 1.0);
    }

    pub fn speech_gain(&self) -> f32 {
        self.inner.lock().unwrap().speech_gain
    }

    /// Возвращает накопленный reference-сигнал PCM (16 кГц mono) для AEC этапа 10.
    pub fn drain_aec_reference_16k(&self, max_samples: usize) -> Vec<f32> {
        let mut guard = self.inner.lock().unwrap();
        let take_n = max_samples.min(guard.aec_reference_16k.len());
        guard.aec_reference_16k.drain(..take_n).collect()
    }

    /// Обрабатывает ошибку выходного устройства, переводя ответ в текстовый режим и формируя `UiEvent`.
    pub fn handle_device_failure_ui_events(&self, reason: &str) -> Vec<UiEvent> {
        vec![
            UiEvent::VoiceState {
                state: VoiceState::DeviceError,
                at: jiff::Timestamp::now(),
            },
            UiEvent::System {
                level: SystemLevel::Warn,
                message: format!(
                    "Выходное аудиоустройство недоступно ({reason}); ответ показан текстом."
                ),
            },
        ]
    }

    fn process_extracted_sentences(
        &self,
        request_id: RequestId,
        generation: GenerationId,
        sentences: Vec<String>,
    ) -> Result<usize, SegmentSpeechRejection> {
        let mut synthesized_count = 0usize;

        for raw_sentence in sentences {
            let norm = self
                .normalizer
                .normalize_for_speech(&raw_sentence, self.config.formatting_mode);
            let spoken = norm.spoken_text.trim().to_string();
            if spoken.is_empty() {
                continue;
            }

            // Повторная защита: слово «Джарвис» никогда не должно пройти в синтезатор (Приложение А)
            if self.normalizer.contains_forbidden_wake_word(&spoken) {
                continue;
            }

            // Проверка лимита очереди и длительности PCM (п. 6 `9.md`, инвариант N6)
            if self.sink.queued_duration_ms() >= self.config.max_queued_pcm_duration_ms {
                return Err(SegmentSpeechRejection::PcmDurationLimitExceeded {
                    max_duration_ms: self.config.max_queued_pcm_duration_ms,
                });
            }

            {
                let mut guard = self.inner.lock().unwrap();
                if guard.cancelled_generations.contains(&generation) {
                    self.late_chunks_dropped.fetch_add(1, Ordering::Relaxed);
                    return Err(SegmentSpeechRejection::StaleOrCancelledGeneration { generation });
                }
                if guard.pending_phrases.len() >= self.config.max_text_segments_queue {
                    return Err(SegmentSpeechRejection::TextQueueFull {
                        max_segments: self.config.max_text_segments_queue,
                    });
                }
                guard
                    .pending_phrases
                    .push_back((request_id, generation, spoken.clone()));
                guard.current_tts_utterance = Some(spoken.clone());
            }

            let res = self.synthesize_and_enqueue_phrase(generation, &spoken);
            {
                let mut guard = self.inner.lock().unwrap();
                let _ = guard.pending_phrases.pop_front();
            }
            res?;
            synthesized_count += 1;
        }

        if synthesized_count == 0 && self.lifecycle_state().current_tts_utterance.is_none() {
            return Ok(0);
        }
        Ok(synthesized_count)
    }

    fn synthesize_and_enqueue_phrase(
        &self,
        generation: GenerationId,
        spoken_text: &str,
    ) -> Result<(), SegmentSpeechRejection> {
        let dev_format = match self.sink.output_format() {
            Ok(fmt) => fmt,
            Err(e) => {
                self.output_device_failures.fetch_add(1, Ordering::Relaxed);
                return Err(SegmentSpeechRejection::OutputDeviceUnavailable {
                    fallback_to_text_only: true,
                    reason: e.to_string(),
                });
            }
        };

        let model_meta = self.engine.metadata();
        let model_sha256 = model_meta
            .map(|m| m.model_sha256.clone())
            .unwrap_or_else(|| "unknown-model".to_string());
        let model_sr = model_meta
            .map(|m| m.sample_rate_hz)
            .unwrap_or(self.config.sample_rate_hz);

        let cache_inputs = TtsCacheKeyInputs {
            normalized_text: spoken_text.to_string(),
            model_sha256,
            voice_id: self.config.voice_id.clone(),
            speaker_id: self.config.speaker_id,
            sample_rate_hz: model_sr,
            normalizer_version: self.normalizer.normalizer_version(),
            length_scale_milli: self.config.length_scale_milli,
            noise_scale_milli: self.config.noise_scale_milli,
            noise_w_milli: self.config.noise_w_milli,
        };

        let (mono_samples, src_rate) =
            if let Ok(Some(cached)) = self.cache.get(&cache_inputs) {
                self.cache_hits.fetch_add(1, Ordering::Relaxed);
                (cached.samples_f32, cached.metadata.sample_rate_hz)
            } else {
                let req = TtsSynthesisRequest {
                    spoken_text: spoken_text.to_string(),
                    speaker_id: self.config.speaker_id,
                    length_scale_milli: self.config.length_scale_milli,
                    noise_scale_milli: self.config.noise_scale_milli,
                    noise_w_milli: self.config.noise_w_milli,
                };
                match self.engine.synthesize(&req, &self.abort_current_synth) {
                    Ok(synth) => {
                        let _ = self.cache.put(&cache_inputs, &synth.samples_f32);
                        (synth.samples_f32, synth.sample_rate_hz)
                    }
                    Err(e) => {
                        if self.abort_current_synth.load(Ordering::SeqCst) {
                            self.late_chunks_dropped.fetch_add(1, Ordering::Relaxed);
                            return Err(SegmentSpeechRejection::StaleOrCancelledGeneration {
                                generation,
                            });
                        }
                        self.output_device_failures.fetch_add(1, Ordering::Relaxed);
                        return Err(SegmentSpeechRejection::OutputDeviceUnavailable {
                            fallback_to_text_only: true,
                            reason: e.to_string(),
                        });
                    }
                }
            };

        // Повторно проверяем, не был ли отменён generation во время синтеза (инвариант N5)
        {
            let guard = self.inner.lock().unwrap();
            if self.abort_current_synth.load(Ordering::SeqCst)
                || guard.cancelled_generations.contains(&generation)
                || guard.active_generation != Some(generation)
            {
                self.late_chunks_dropped.fetch_add(1, Ordering::Relaxed);
                return Err(SegmentSpeechRejection::StaleOrCancelledGeneration { generation });
            }
        }

        let speech_gain = self.inner.lock().unwrap().speech_gain;
        let gained_mono: Vec<f32> = if (speech_gain - 1.0).abs() > 1e-4 {
            mono_samples
                .iter()
                .map(|&s| (s * speech_gain).clamp(-1.0, 1.0))
                .collect()
        } else {
            mono_samples
        };

        // Ресемплинг к формату устройства (выполняется здесь, в worker-потоке, НЕ в RT-callback!)
        let device_mono = resample_linear_f32(&gained_mono, src_rate, dev_format.sample_rate_hz);
        let device_interleaved = upmix_mono_to_channels(&device_mono, dev_format.channels);

        // Также готовим 16 кГц mono reference-сигнал для AEC этапа 10 (с тем же speech_gain!)
        let aec_16k = resample_linear_f32(&gained_mono, src_rate, INTERNAL_SAMPLE_RATE);
        if let Err(e) = self.sink.enqueue_device_pcm(generation, &device_interleaved) {
            self.output_device_failures.fetch_add(1, Ordering::Relaxed);
            return Err(SegmentSpeechRejection::OutputDeviceUnavailable {
                fallback_to_text_only: true,
                reason: e.to_string(),
            });
        }

        {
            let mut guard = self.inner.lock().unwrap();
            for s in aec_16k {
                if guard.aec_reference_16k.len() >= MAX_AEC_REFERENCE_SAMPLES_16K {
                    guard.aec_reference_16k.pop_front();
                }
                guard.aec_reference_16k.push_back(s);
            }
        }

        self.phrases_synthesized.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn remember_cancelled(list: &mut VecDeque<GenerationId>, gen_id: GenerationId) {
    if !list.contains(&gen_id) {
        if list.len() >= 32 {
            list.pop_front();
        }
        list.push_back(gen_id);
    }
}

fn looks_like_leaked_internal_artifact(text: &str) -> bool {
    let t = text.trim();
    t.contains("<think>")
        || t.contains("</think>")
        || t.contains("<tool_call>")
        || t.contains("</tool_call>")
        || t.starts_with("<th")
        || t.ends_with("ink>")
        || t.starts_with("<tool_")
        || t.ends_with("call>")
        || (t.starts_with('{') && t.ends_with('}') && t.contains("\"tool_calls\""))
}

/// Быстрый детерминированный ресемплер в потоке подготовки PCM (вне RT-колбэка).
pub fn resample_linear_f32(input: &[f32], src_rate_hz: u32, dst_rate_hz: u32) -> Vec<f32> {
    if input.is_empty() || src_rate_hz == 0 || dst_rate_hz == 0 {
        return Vec::new();
    }
    if src_rate_hz == dst_rate_hz {
        return input.to_vec();
    }
    let ratio = (src_rate_hz as f64) / (dst_rate_hz as f64);
    let out_len = (((input.len() as f64) / ratio).ceil() as usize).max(1);
    let mut output = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src_pos = (i as f64) * ratio;
        let idx0 = (src_pos.floor() as usize).min(input.len() - 1);
        let idx1 = (idx0 + 1).min(input.len() - 1);
        let frac = (src_pos - (idx0 as f64)) as f32;
        let sample = input[idx0] * (1.0 - frac) + input[idx1] * frac;
        output.push(sample.clamp(-1.0, 1.0));
    }
    output
}

pub fn upmix_mono_to_channels(mono: &[f32], channels: u8) -> Vec<f32> {
    let ch = usize::from(channels.max(1));
    if ch == 1 {
        return mono.to_vec();
    }
    let mut out = Vec::with_capacity(mono.len() * ch);
    for &s in mono {
        for _ in 0..ch {
            out.push(s);
        }
    }
    out
}