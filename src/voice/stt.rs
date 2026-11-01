// src/voice/stt.rs
//! Раздельные контракты `StreamingRecognizer` и `OfflineRecognizer` (Ядро §6, п. 1–2 `8.md`),
//! общий `SttResult`, кандидаты `T-one` (8 кГц CTC) и `GigaAM-v2` (16 кГц offline transducer),
//! явная диагностика `Disabled` при отсутствии весов и маркированные test doubles.

use serde::{Deserialize, Serialize};

use crate::core::request::VoiceSessionId;
use crate::voice::dsp::{StatefulResampler16kTo8k, TONE_SAMPLE_RATE};
use crate::voice::matcher::WakeLexiconConfig;
use crate::voice::normalizer::{NormalizationWarning, VoiceTranscriptNormalizer};
use crate::voice::{ModelsManifest, VoiceError, INTERNAL_SAMPLE_RATE};

/// Ключи моделей кандидатов Этапа 8 в `models/manifest.toml`.
pub const MANIFEST_KEY_TONE_CTC_MODEL: &str = "tone_ctc_ru_8k";
pub const MANIFEST_KEY_TONE_TOKENS: &str = "tone_ctc_ru_tokens";
pub const MANIFEST_KEY_GIGAAM_ENCODER: &str = "gigaam_v2_encoder";
pub const MANIFEST_KEY_GIGAAM_DECODER: &str = "gigaam_v2_decoder";
pub const MANIFEST_KEY_GIGAAM_JOINER: &str = "gigaam_v2_joiner";
pub const MANIFEST_KEY_GIGAAM_TOKENS: &str = "gigaam_v2_tokens";

/// Выбранный режим финального распознавания речи (`[voice.stt]` в `config/default.toml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SttBackendChoice {
    /// Финальный распознаватель `GigaAM-v2` (offline transducer 16 кГц) после endpointing,
    /// опционально с потоковым `T-one` для `PartialTranscript`.
    GigaAmOffline,
    /// Потоковый `T-one` (8 кГц CTC, чанк 300 мс) и для partial, и для final.
    ToneStreaming,
}

/// Конфигурация подсистемы STT (`[voice.stt]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SttConfig {
    pub primary_backend: SttBackendChoice,
    pub enable_streaming_partials: bool,
    pub tone_model_key: String,
    pub tone_tokens_key: String,
    /// Размер чанка для T-one 8 кГц (по спецификации T-one — 300 мс = 2400 отсчётов @ 8 кГц;
    /// п. 2 `8.md`: не распространяется на другие модели).
    pub tone_chunk_ms: u32,
    pub gigaam_encoder_key: String,
    pub gigaam_decoder_key: String,
    pub gigaam_joiner_key: String,
    pub gigaam_tokens_key: String,
    pub num_threads: u32,
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            primary_backend: SttBackendChoice::GigaAmOffline,
            enable_streaming_partials: true,
            tone_model_key: MANIFEST_KEY_TONE_CTC_MODEL.to_string(),
            tone_tokens_key: MANIFEST_KEY_TONE_TOKENS.to_string(),
            tone_chunk_ms: 300,
            gigaam_encoder_key: MANIFEST_KEY_GIGAAM_ENCODER.to_string(),
            gigaam_decoder_key: MANIFEST_KEY_GIGAAM_DECODER.to_string(),
            gigaam_joiner_key: MANIFEST_KEY_GIGAAM_JOINER.to_string(),
            gigaam_tokens_key: MANIFEST_KEY_GIGAAM_TOKENS.to_string(),
            num_threads: 2,
        }
    }
}

impl SttConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.tone_model_key.trim().is_empty() || self.tone_tokens_key.trim().is_empty() {
            return Err("voice.stt.tone_model_key and tone_tokens_key must not be empty".into());
        }
        if self.tone_chunk_ms < 40 || self.tone_chunk_ms > 1_000 {
            return Err("voice.stt.tone_chunk_ms must be in 40..=1000 ms".into());
        }
        if self.gigaam_encoder_key.trim().is_empty()
            || self.gigaam_decoder_key.trim().is_empty()
            || self.gigaam_joiner_key.trim().is_empty()
            || self.gigaam_tokens_key.trim().is_empty()
        {
            return Err("voice.stt.gigaam_* keys must not be empty".into());
        }
        if self.num_threads == 0 || self.num_threads > 8 {
            return Err("voice.stt.num_threads must be in 1..=8 (Core §4 allows 2..4)".into());
        }
        Ok(())
    }
}

/// Причина завершения распознавания сегмента (п. 1 `8.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SttFinalizationReason {
    EndPauseReached,
    MaxDurationReached,
    ControlCommandDetected,
    ExplicitFlush,
    Cancelled,
}

/// Временная метка токена/слова от STT (в миллисекундах относительно начала сегмента).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SttWordTimestamp {
    pub token: String,
    pub start_ms: u32,
    pub end_ms: u32,
}

/// Паспорт модели распознавания речи (п. 1–2 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SttModelMetadata {
    pub backend_id: String,
    pub model_key: String,
    pub artifact_sha256: Option<String>,
    pub expected_sample_rate_hz: u32,
    pub chunk_size_ms: Option<u32>,
    pub is_streaming: bool,
    pub is_test_double: bool,
}

/// Диагностическое состояние бэкенда STT (п. 2 `8.md`: никакого тихого подлога пустой заглушкой).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SttBackendAvailability {
    Ready(SttModelMetadata),
    Disabled { model_key: String, reason: String },
}

impl SttBackendAvailability {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }
}

/// Событие частичного транскрипта во время потокового захвата (п. 1, 5 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialTranscriptEvent {
    pub voice_session: VoiceSessionId,
    pub revision: u32,
    pub partial_text: String,
    pub stability_estimate_permille: u16,
}

/// Общий финальный результат распознавания речи (п. 1 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SttResult {
    pub raw_text: String,
    pub normalized_text: String,
    pub timestamps: Vec<SttWordTimestamp>,
    pub model: SttModelMetadata,
    pub finalization_reason: SttFinalizationReason,
    pub warnings: Vec<NormalizationWarning>,
}

/// Потоковый распознаватель речи (Ядро §6, п. 1 `8.md`): `accept_audio -> partial -> finalize -> reset`.
/// Не может быть эмулирован флагом поверх offline-модели.
pub trait StreamingRecognizer: Send {
    fn availability(&self) -> &SttBackendAvailability;
    fn accept_audio_16k(
        &mut self,
        voice_session: VoiceSessionId,
        samples_16k: &[f32],
    ) -> Result<Option<PartialTranscriptEvent>, VoiceError>;
    fn partial(&self) -> Option<&PartialTranscriptEvent>;
    fn finalize(
        &mut self,
        reason: SttFinalizationReason,
        strip_leading_wake: bool,
    ) -> Result<SttResult, VoiceError>;
    fn reset(&mut self);
}

/// Офлайновый распознаватель речи по завершённому сегменту после endpointing (Ядро §6, п. 1 `8.md`).
pub trait OfflineRecognizer: Send {
    fn availability(&self) -> &SttBackendAvailability;
    fn recognize(
        &mut self,
        segment_16k: &[f32],
        reason: SttFinalizationReason,
        strip_leading_wake: bool,
    ) -> Result<SttResult, VoiceError>;
}

/// Кандидат потокового распознавания `T-one` (8 кГц CTC, чанк 300 мс) со stateful-ресемплером `16→8 кГц`.
pub struct ToneStreamingRecognizer {
    availability: SttBackendAvailability,
    resampler_8k: StatefulResampler16kTo8k,
    normalizer: VoiceTranscriptNormalizer,
    chunk_samples_8k: usize,
    pending_8k: Vec<f32>,
    scratch_8k: Vec<f32>,
    current_revision: u32,
    last_partial: Option<PartialTranscriptEvent>,
    #[cfg(feature = "voice")]
    sherpa: Option<(sherpa_onnx::OnlineRecognizer, sherpa_onnx::OnlineStream)>,
}

impl ToneStreamingRecognizer {
    /// Инициализирует `T-one` с проверкой `models/manifest.toml` и SHA-256.
    /// Если артефакт отсутствует или не прошёл проверку — возвращает экземпляр в состоянии `Disabled`
    /// с явной причиной (п. 2 `8.md`).
    pub fn from_manifest_or_disabled(
        cfg: &SttConfig,
        manifest: Option<&ModelsManifest>,
        lexicon: WakeLexiconConfig,
    ) -> Result<Self, VoiceError> {
        let chunk_samples_16k =
            ((u64::from(INTERNAL_SAMPLE_RATE) * u64::from(cfg.tone_chunk_ms)) / 1_000) as usize;
        let chunk_samples_8k =
            ((u64::from(TONE_SAMPLE_RATE) * u64::from(cfg.tone_chunk_ms)) / 1_000) as usize;
        let resampler_8k = StatefulResampler16kTo8k::new(chunk_samples_16k.max(480))?;
        let normalizer = VoiceTranscriptNormalizer::new(lexicon);

        let Some(manifest) = manifest else {
            return Ok(Self::new_disabled(
                &cfg.tone_model_key,
                "models/manifest.toml is missing; T-one 8 kHz CTC backend is Disabled",
                resampler_8k,
                normalizer,
                chunk_samples_8k,
            ));
        };

        let model_path = match manifest.verify_model(&cfg.tone_model_key) {
            Ok(p) => p,
            Err(e) => {
                return Ok(Self::new_disabled(
                    &cfg.tone_model_key,
                    &e.to_string(),
                    resampler_8k,
                    normalizer,
                    chunk_samples_8k,
                ))
            }
        };
        let tokens_path = match manifest.verify_model(&cfg.tone_tokens_key) {
            Ok(p) => p,
            Err(e) => {
                return Ok(Self::new_disabled(
                    &cfg.tone_model_key,
                    &e.to_string(),
                    resampler_8k,
                    normalizer,
                    chunk_samples_8k,
                ))
            }
        };
        let sha256 = manifest
            .models
            .get(&cfg.tone_model_key)
            .map(|m| m.sha256.clone());

        #[cfg(feature = "voice")]
        {
            let mut rec_cfg: sherpa_onnx::OnlineRecognizerConfig = unsafe { std::mem::zeroed() };
            rec_cfg.feat_config.sample_rate = TONE_SAMPLE_RATE as i32;
            rec_cfg.feat_config.feature_dim = 80;
            rec_cfg.model_config.tone_ctc.model = Some(model_path.display().to_string());
            rec_cfg.model_config.tokens = Some(tokens_path.display().to_string());
            rec_cfg.model_config.num_threads = cfg.num_threads as i32;
            rec_cfg.model_config.provider = Some("cpu".to_string());
            rec_cfg.decoding_method = Some("greedy_search".to_string());

            if let Some(recognizer) = sherpa_onnx::OnlineRecognizer::create(&rec_cfg) {
                let stream = recognizer.create_stream();
                let meta = SttModelMetadata {
                    backend_id: "sherpa-onnx-tone-ctc-8k".to_string(),
                    model_key: cfg.tone_model_key.clone(),
                    artifact_sha256: sha256,
                    expected_sample_rate_hz: TONE_SAMPLE_RATE,
                    chunk_size_ms: Some(cfg.tone_chunk_ms),
                    is_streaming: true,
                    is_test_double: false,
                };
                return Ok(Self {
                    availability: SttBackendAvailability::Ready(meta),
                    resampler_8k,
                    normalizer,
                    chunk_samples_8k,
                    pending_8k: Vec::with_capacity(chunk_samples_8k * 2),
                    scratch_8k: Vec::with_capacity(chunk_samples_8k),
                    current_revision: 0,
                    last_partial: None,
                    sherpa: Some((recognizer, stream)),
                });
            }
            return Ok(Self::new_disabled(
                &cfg.tone_model_key,
                "sherpa_onnx::OnlineRecognizer::create returned None for T-one 8 kHz artifact",
                resampler_8k,
                normalizer,
                chunk_samples_8k,
            ));
        }

        #[cfg(not(feature = "voice"))]
        {
            let _ = (model_path, tokens_path, sha256);
            Ok(Self::new_disabled(
                &cfg.tone_model_key,
                "compiled without feature 'voice' (sherpa-onnx disabled)",
                resampler_8k,
                normalizer,
                chunk_samples_8k,
            ))
        }
    }

    fn new_disabled(
        model_key: &str,
        reason: &str,
        resampler_8k: StatefulResampler16kTo8k,
        normalizer: VoiceTranscriptNormalizer,
        chunk_samples_8k: usize,
    ) -> Self {
        Self {
            availability: SttBackendAvailability::Disabled {
                model_key: model_key.to_string(),
                reason: reason.to_string(),
            },
            resampler_8k,
            normalizer,
            chunk_samples_8k,
            pending_8k: Vec::new(),
            scratch_8k: Vec::new(),
            current_revision: 0,
            last_partial: None,
            #[cfg(feature = "voice")]
            sherpa: None,
        }
    }
}

impl StreamingRecognizer for ToneStreamingRecognizer {
    fn availability(&self) -> &SttBackendAvailability {
        &self.availability
    }

    fn accept_audio_16k(
        &mut self,
        voice_session: VoiceSessionId,
        samples_16k: &[f32],
    ) -> Result<Option<PartialTranscriptEvent>, VoiceError> {
        if let SttBackendAvailability::Disabled { model_key, reason } = &self.availability {
            return Err(VoiceError::Stt(format!(
                "streaming recognizer '{model_key}' is Disabled: {reason}"
            )));
        }

        self.scratch_8k.clear();
        self.resampler_8k
            .process_16k_into(samples_16k, &mut self.scratch_8k)?;
        self.pending_8k.extend_from_slice(&self.scratch_8k);

        #[cfg(feature = "voice")]
        if let Some((ref recognizer, ref stream)) = self.sherpa {
            while self.pending_8k.len() >= self.chunk_samples_8k {
                let chunk: Vec<f32> = self.pending_8k.drain(..self.chunk_samples_8k).collect();
                stream.accept_waveform(TONE_SAMPLE_RATE as i32, &chunk);
                while recognizer.is_ready(stream) {
                    recognizer.decode(stream);
                }
            }
            if let Some(res) = recognizer.get_result(stream) {
                let trimmed = res.text.trim().to_string();
                if !trimmed.is_empty()
                    && self
                        .last_partial
                        .as_ref()
                        .map(|p| p.partial_text != trimmed)
                        .unwrap_or(true)
                {
                    self.current_revision = self.current_revision.saturating_add(1);
                    let ev = PartialTranscriptEvent {
                        voice_session,
                        revision: self.current_revision,
                        partial_text: trimmed,
                        stability_estimate_permille: 850,
                    };
                    self.last_partial = Some(ev.clone());
                    return Ok(Some(ev));
                }
            }
        }
        let _ = voice_session;
        Ok(None)
    }

    fn partial(&self) -> Option<&PartialTranscriptEvent> {
        self.last_partial.as_ref()
    }

    fn finalize(
        &mut self,
        reason: SttFinalizationReason,
        strip_leading_wake: bool,
    ) -> Result<SttResult, VoiceError> {
        let meta = match &self.availability {
            SttBackendAvailability::Ready(m) => m.clone(),
            SttBackendAvailability::Disabled { model_key, reason } => {
                return Err(VoiceError::Stt(format!(
                    "streaming recognizer '{model_key}' is Disabled: {reason}"
                )));
            }
        };

        self.scratch_8k.clear();
        self.resampler_8k.flush_into(&mut self.scratch_8k)?;
        self.pending_8k.extend_from_slice(&self.scratch_8k);

        let mut raw_text = String::new();
        let mut timestamps = Vec::new();

        #[cfg(feature = "voice")]
        if let Some((ref recognizer, ref stream)) = self.sherpa {
            if !self.pending_8k.is_empty() {
                stream.accept_waveform(TONE_SAMPLE_RATE as i32, &self.pending_8k);
                self.pending_8k.clear();
            }
            stream.input_finished();
            while recognizer.is_ready(stream) {
                recognizer.decode(stream);
            }
            if let Some(res) = recognizer.get_result(stream) {
                raw_text = res.text;
                for (idx, (tok, &ts_sec)) in res.tokens.iter().zip(res.timestamps.iter()).enumerate()
                {
                    let start_ms = (ts_sec.max(0.0) * 1_000.0).round() as u32;
                    let end_ms = res
                        .timestamps
                        .get(idx + 1)
                        .map(|&n| (n.max(ts_sec) * 1_000.0).round() as u32)
                        .unwrap_or(start_ms + 120);
                    timestamps.push(SttWordTimestamp {
                        token: tok.clone(),
                        start_ms,
                        end_ms,
                    });
                }
            }
        }

        let norm = self.normalizer.normalize(&raw_text, strip_leading_wake);
        self.reset();
        Ok(SttResult {
            raw_text: norm.raw_text,
            normalized_text: norm.normalized_text,
            timestamps,
            model: meta,
            finalization_reason: reason,
            warnings: norm.warnings,
        })
    }

    fn reset(&mut self) {
        self.resampler_8k.reset();
        self.pending_8k.clear();
        self.scratch_8k.clear();
        self.current_revision = 0;
        self.last_partial = None;
        #[cfg(feature = "voice")]
        if let Some((ref recognizer, ref mut stream)) = self.sherpa {
            recognizer.reset(stream);
            *stream = recognizer.create_stream();
        }
    }
}

/// Кандидат финального распознавания `GigaAM-v2` (16 кГц transducer) по сегменту после endpointing (п. 2 `8.md`).
pub struct GigaAmOfflineRecognizer {
    availability: SttBackendAvailability,
    normalizer: VoiceTranscriptNormalizer,
}

impl GigaAmOfflineRecognizer {
    /// Проверяет наличие и SHA-256 весов `GigaAM-v2` в `models/manifest.toml`.
    /// При отсутствии весов или неподтверждённом артефакте возвращает `Disabled` с точной диагностикой
    /// (никаких пустых production-заглушек, п. 2 `8.md`).
    pub fn from_manifest_or_disabled(
        cfg: &SttConfig,
        manifest: Option<&ModelsManifest>,
        lexicon: WakeLexiconConfig,
    ) -> Self {
        let normalizer = VoiceTranscriptNormalizer::new(lexicon);
        let Some(manifest) = manifest else {
            return Self {
                availability: SttBackendAvailability::Disabled {
                    model_key: cfg.gigaam_encoder_key.clone(),
                    reason: "models/manifest.toml is missing; GigaAM-v2 offline recognizer is Disabled".into(),
                },
                normalizer,
            };
        };

        for key in [
            &cfg.gigaam_encoder_key,
            &cfg.gigaam_decoder_key,
            &cfg.gigaam_joiner_key,
            &cfg.gigaam_tokens_key,
        ] {
            if let Err(e) = manifest.verify_model(key) {
                return Self {
                    availability: SttBackendAvailability::Disabled {
                        model_key: key.clone(),
                        reason: e.to_string(),
                    },
                    normalizer,
                };
            }
        }

        Self {
            availability: SttBackendAvailability::Disabled {
                model_key: cfg.gigaam_encoder_key.clone(),
                reason: "GigaAM-v2 offline C-binding requires verified OfflineRecognizer entry in docs/api_notes/sherpa-onnx.md; kept Disabled instead of fake stub".into(),
            },
            normalizer,
        }
    }

    pub fn normalizer(&self) -> &VoiceTranscriptNormalizer {
        &self.normalizer
    }
}

impl OfflineRecognizer for GigaAmOfflineRecognizer {
    fn availability(&self) -> &SttBackendAvailability {
        &self.availability
    }

    fn recognize(
        &mut self,
        _segment_16k: &[f32],
        _reason: SttFinalizationReason,
        _strip_leading_wake: bool,
    ) -> Result<SttResult, VoiceError> {
        match &self.availability {
            SttBackendAvailability::Disabled { model_key, reason } => Err(VoiceError::Stt(
                format!("offline recognizer '{model_key}' is Disabled: {reason}"),
            )),
            SttBackendAvailability::Ready(_) => Err(VoiceError::Stt(
                "offline recognizer backend not initialized".into(),
            )),
        }
    }
}

/// Явно помеченный test-double `StreamingRecognizer` (`is_test_double = true`) для тестов и WAV replay.
pub struct ScriptedStreamingRecognizer {
    availability: SttBackendAvailability,
    normalizer: VoiceTranscriptNormalizer,
    step_fn: Box<dyn FnMut(usize, &[f32]) -> Option<String> + Send>,
    call_count: usize,
    revision: u32,
    last_partial: Option<PartialTranscriptEvent>,
    accumulated_raw: String,
}

impl ScriptedStreamingRecognizer {
    pub fn new_test_double<F>(lexicon: WakeLexiconConfig, step_fn: F) -> Self
    where
        F: FnMut(usize, &[f32]) -> Option<String> + Send + 'static,
    {
        let meta = SttModelMetadata {
            backend_id: "scripted-streaming-test-double".to_string(),
            model_key: "test_tone_streaming_8k".to_string(),
            artifact_sha256: None,
            expected_sample_rate_hz: TONE_SAMPLE_RATE,
            chunk_size_ms: Some(300),
            is_streaming: true,
            is_test_double: true,
        };
        Self {
            availability: SttBackendAvailability::Ready(meta),
            normalizer: VoiceTranscriptNormalizer::new(lexicon),
            step_fn: Box::new(step_fn),
            call_count: 0,
            revision: 0,
            last_partial: None,
            accumulated_raw: String::new(),
        }
    }
}

impl StreamingRecognizer for ScriptedStreamingRecognizer {
    fn availability(&self) -> &SttBackendAvailability {
        &self.availability
    }

    fn accept_audio_16k(
        &mut self,
        voice_session: VoiceSessionId,
        samples_16k: &[f32],
    ) -> Result<Option<PartialTranscriptEvent>, VoiceError> {
        self.call_count += 1;
        if let Some(next_text) = (self.step_fn)(self.call_count, samples_16k) {
            self.accumulated_raw = next_text.clone();
            let changed = self
                .last_partial
                .as_ref()
                .map(|p| p.partial_text != next_text)
                .unwrap_or(true);
            if changed {
                self.revision = self.revision.saturating_add(1);
                let ev = PartialTranscriptEvent {
                    voice_session,
                    revision: self.revision,
                    partial_text: next_text,
                    stability_estimate_permille: 900,
                };
                self.last_partial = Some(ev.clone());
                return Ok(Some(ev));
            }
        }
        Ok(None)
    }

    fn partial(&self) -> Option<&PartialTranscriptEvent> {
        self.last_partial.as_ref()
    }

    fn finalize(
        &mut self,
        reason: SttFinalizationReason,
        strip_leading_wake: bool,
    ) -> Result<SttResult, VoiceError> {
        let SttBackendAvailability::Ready(ref meta) = self.availability else {
            unreachable!()
        };
        let norm = self
            .normalizer
            .normalize(&self.accumulated_raw, strip_leading_wake);
        let res = SttResult {
            raw_text: norm.raw_text,
            normalized_text: norm.normalized_text,
            timestamps: Vec::new(),
            model: meta.clone(),
            finalization_reason: reason,
            warnings: norm.warnings,
        };
        self.reset();
        Ok(res)
    }

    fn reset(&mut self) {
        self.call_count = 0;
        self.revision = 0;
        self.last_partial = None;
        self.accumulated_raw.clear();
    }
}

/// Явно помеченный test-double `OfflineRecognizer` (`is_test_double = true`) для тестов и WAV replay.
pub struct ScriptedOfflineRecognizer {
    availability: SttBackendAvailability,
    normalizer: VoiceTranscriptNormalizer,
    recognize_fn: Box<dyn FnMut(&[f32]) -> (String, Vec<SttWordTimestamp>) + Send>,
}

impl ScriptedOfflineRecognizer {
    pub fn new_test_double<F>(lexicon: WakeLexiconConfig, recognize_fn: F) -> Self
    where
        F: FnMut(&[f32]) -> (String, Vec<SttWordTimestamp>) + Send + 'static,
    {
        let meta = SttModelMetadata {
            backend_id: "scripted-offline-test-double".to_string(),
            model_key: "test_gigaam_v2_offline_16k".to_string(),
            artifact_sha256: None,
            expected_sample_rate_hz: INTERNAL_SAMPLE_RATE,
            chunk_size_ms: None,
            is_streaming: false,
            is_test_double: true,
        };
        Self {
            availability: SttBackendAvailability::Ready(meta),
            normalizer: VoiceTranscriptNormalizer::new(lexicon),
            recognize_fn: Box::new(recognize_fn),
        }
    }
}

impl OfflineRecognizer for ScriptedOfflineRecognizer {
    fn availability(&self) -> &SttBackendAvailability {
        &self.availability
    }

    fn recognize(
        &mut self,
        segment_16k: &[f32],
        reason: SttFinalizationReason,
        strip_leading_wake: bool,
    ) -> Result<SttResult, VoiceError> {
        let SttBackendAvailability::Ready(ref meta) = self.availability else {
            unreachable!()
        };
        let (raw_text, timestamps) = (self.recognize_fn)(segment_16k);
        let norm = self.normalizer.normalize(&raw_text, strip_leading_wake);
        Ok(SttResult {
            raw_text: norm.raw_text,
            normalized_text: norm.normalized_text,
            timestamps,
            model: meta.clone(),
            finalization_reason: reason,
            warnings: norm.warnings,
        })
    }
}