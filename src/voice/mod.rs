// src/voice/mod.rs
//! Подсистема аудиовхода, RT-safe callback, DSP-ресемплинга, кольцевого буфера
//! `AudioHistory`, `Vad`, wake-конвейера «Джарвис», финального STT (`StreamingRecognizer` /
//! `OfflineRecognizer`), нормализации речи, автомата голосовой сессии, TTS и AEC/barge-in (Этапы 7A..10).

pub mod aec;
pub mod audio_io;
pub mod barge_in;
pub mod callback;
pub mod device;
pub mod dsp;
pub mod features;
pub mod history;
pub mod matcher;
pub mod metrics;
pub mod normalizer;
pub mod pipeline;
pub mod playback;
pub mod stt;
pub mod training;
pub mod tts;
pub mod tts_cache;
pub mod tts_normalizer;
pub mod vad;
pub mod wake;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub use aec::{
    build_echo_canceller, AecBackendChoice, AecBackendMetadata, AecConfig, AecFrameOutput,
    EchoCanceller, EchoReferenceTimeline, NlmsEchoCanceller, PassthroughEchoCanceller,
    ScriptedEchoCanceller, TimelineSyncSnapshot, WindowsVoiceDspProbeBackend,
    AEC_DEFAULT_FRAME_SAMPLES, AEC_SAMPLE_RATE_HZ,
};
pub use audio_io::{
    AudioInputSource, AudioSourceKind, InMemoryAudioInputSource, WavFileInputSource,
};
pub use barge_in::{
    BargeInDecision, BargeInEvaluationReport, BargeInTriggerReason, DoubleTalkCorpusCase,
    DoubleTalkScenarioKind, DuplexConfig, DuplexDiagnosticsSnapshot, DuplexMode,
    DuplexVoiceController, FreeBargeInConfig,
};
pub use callback::{
    process_callback_f32, process_callback_i16, process_callback_u16, CallbackTelemetry,
    CallbackTelemetrySnapshot, OverflowPolicy, SpscAudioBridge, SpscAudioConsumer,
    SpscAudioProducer,
};
pub use device::{
    enumerate_input_devices, format_devices_compatibility_section, negotiate_input_format,
    negotiate_input_format_from_list, AudioDeviceReport, DeviceLossDetector, DeviceStatus,
    NegotiatedAudioFormat, SupportedFormatDescriptor,
};
pub use dsp::{
    AudioDspChunk, AudioDspProcessor, Downmixer, StatefulResampler16k, StatefulResampler16kTo8k,
    TONE_SAMPLE_RATE,
};
pub use features::{
    FeatureConfigV1, FeatureNormalization, FeatureTensorLayout, LogMelFeatureExtractor,
    WakeDecisionConfig, WakeDecisionGate, WakeFrameDecision, FEATURE_SCHEMA_VERSION_V1,
};
pub use history::{AudioHistory, ExtractedAudioRange, StreamRangeCursor, WakeAnchor};
pub use matcher::{
    collapse_sibilant_affricates, normalize_wake_text, EchoTextFilter, TokenWithTiming,
    WakeLexiconConfig, WakeMatchCandidate, WakeMatchRejection, WakeMatcher,
};
pub use metrics::{
    LatencySummaryMs, WakeEvaluationCase, WakeQualityReport, WakeRuntimeMetrics,
    WakeRuntimeMetricsSnapshot, MIN_RECOMMENDED_NEGATIVE_HOURS,
};
pub use normalizer::{
    NormalizationWarning, NormalizedTranscript, NormalizedUtteranceKind, VoiceTranscriptNormalizer,
};
pub use pipeline::{
    InternalCaptureSubstate, PipelineTickReport, SpeculativeContextSnapshot,
    SpeculativeContextTracker, VoiceSessionConfig, VoiceSessionExitOutcome, VoiceSessionPipeline,
};
pub use playback::{
    resample_linear_f32, upmix_mono_to_channels, AudioOutputSink, InMemoryAudioOutputSink,
    OutputDeviceFormat, SegmentSpeechRejection, TtsPlaybackController, TtsPlaybackMetricsSnapshot,
    TtsSpeakingLifecycleState,
};
pub use stt::{
    GigaAmOfflineRecognizer, OfflineRecognizer, PartialTranscriptEvent, ScriptedOfflineRecognizer,
    ScriptedStreamingRecognizer, SttBackendAvailability, SttBackendChoice, SttConfig,
    SttFinalizationReason, SttModelMetadata, SttResult, SttWordTimestamp, StreamingRecognizer,
    ToneStreamingRecognizer,
};
pub use training::{
    TrainingConfig, TrainingManifest, TrainingRecorder, TrainingSampleKind, TrainingSampleMeta,
};
pub use tts::{
    PiperEngine, ScriptedTtsEngine, SidecarTtsEngine, TtsBackendAvailability, TtsBackendChoice,
    TtsCandidatePolicyConfig, TtsConfig, TtsEngine, TtsModelMetadata, TtsSynthesisRequest,
    TtsSynthesizedAudio, DEFAULT_PIPER_SAMPLE_RATE_HZ, MANIFEST_KEY_PIPER_CONFIG,
    MANIFEST_KEY_PIPER_MODEL,
};
pub use tts_cache::{
    CachedPcmMetadata, CachedTtsAudio, TtsAudioCache, TtsCacheConfig, TtsCacheKey,
    TtsCacheKeyInputs,
};
pub use tts_normalizer::{
    cardinal_ru_u64, NormalizedTtsPhrase, PhoneticsDictionary, SentenceSplitterConfig,
    SpeechFormattingMode, StatefulSentenceSplitter, TtsTextNormalizer,
    DEFAULT_TTS_NORMALIZER_VERSION,
};
pub use vad::{EnergyGateVad, SileroVadConfig, Vad, VadEvent, VoiceStateTracker};
pub use wake::{
    AsrDutyCycleTracker, AsrTextWake, CapturedVoiceQuery, OwwWake, SampleBoundaryEstimate,
    StreamingWakeAsr, WakeAudioRequirements, WakeConfig, WakeDetector, WakeEvent, WakeMode,
    WakeModelMetadata, WakePipeline, WakePipelineStepOutcome, WakeThresholdConfig,
};

/// Каноническая внутренняя частота дискретизации голосового тракта (16 кГц mono).
pub const INTERNAL_SAMPLE_RATE: u32 = 16_000;

/// Каноническое число каналов внутреннего голосового тракта (1 = mono).
pub const INTERNAL_CHANNELS: u8 = 1;

/// Размер одного фрейма для Silero VAD при 16 кГц (512 отсчётов = 32 мс).
pub const VAD_FRAME_SAMPLES: usize = 512;

/// Длительность кольцевого буфера `AudioHistory` по умолчанию (30 секунд, Приложение А).
pub const DEFAULT_HISTORY_DURATION_SECS: u32 = 30;

/// Предварительный отступ (pre-roll) до начала wake-слова по умолчанию (500 мс).
pub const DEFAULT_PRE_ROLL_MS: u32 = 500;

/// Конфигурация голосового тракта Этапов 7..10 (`[voice]` в `config/default.toml`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VoiceConfig {
    /// Включён ли голосовой конвейер.
    pub enabled: bool,
    /// Предпочитаемое имя входного аудиоустройства (`None` — системное по умолчанию).
    pub preferred_input_device: Option<String>,
    /// Ёмкость SPSC-буфера `rtrb` между RT-callback и `audio-dsp` потоком (в сэмплах).
    pub callback_ring_capacity_samples: usize,
    /// Размер входного чанка (в кадрах) для `rubato` в `audio-dsp` потоке.
    pub dsp_chunk_frames: usize,
    /// Длительность хранения аудио в `AudioHistory` (в секундах, по умолчанию 30 с).
    pub history_duration_secs: u32,
    /// Длительность `pre-roll` перед точкой срабатывания wake/речи (в миллисекундах).
    pub pre_roll_ms: u32,
    /// Тайм-аут отсутствия новых callback-событий до перевода в `VoiceState::DeviceError` (мс).
    pub device_loss_timeout_ms: u64,
    /// Путь к манифесту локальных моделей (`models/manifest.toml`).
    pub models_manifest_path: PathBuf,
    /// Параметры Silero VAD.
    #[serde(default)]
    pub vad: SileroVadConfig,
    /// Версионированная конфигурация акустических признаков KWS (п. 6 `7.md`).
    #[serde(default)]
    pub features: FeatureConfigV1,
    /// Конфигурация wake-конвейера (режимы `both`/`oww`/`asr_text`/`either`, пороги, кулдауны).
    #[serde(default)]
    pub wake: WakeConfig,
    /// Конфигурация записи тренировочных и тестовых примеров `Training` (п. 5 `7.md`).
    #[serde(default)]
    pub training: TrainingConfig,
    /// Конфигурация финального и потокового STT (Этап 8, п. 1–2 `8.md`).
    #[serde(default)]
    pub stt: SttConfig,
    /// Настройки сессии захвата запроса после wake (п. 4 `8.md`).
    #[serde(default)]
    pub session: VoiceSessionConfig,
    /// Конфигурация синтеза речи TTS и воспроизведения (Этап 9, `9.md`).
    #[serde(default)]
    pub tts: TtsConfig,
    /// Конфигурация дуплекса, полудуплекса, AEC и barge-in (Этап 10, `10.md`).
    #[serde(default)]
    pub duplex: DuplexConfig,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preferred_input_device: None,
            callback_ring_capacity_samples: 48_000 * 2, // ~1 секунда stereo @ 48 кГц
            dsp_chunk_frames: 1024,
            history_duration_secs: DEFAULT_HISTORY_DURATION_SECS,
            pre_roll_ms: DEFAULT_PRE_ROLL_MS,
            device_loss_timeout_ms: 2_500,
            models_manifest_path: PathBuf::from("models/manifest.toml"),
            vad: SileroVadConfig::default(),
            features: FeatureConfigV1::default(),
            wake: WakeConfig::default(),
            training: TrainingConfig::default(),
            stt: SttConfig::default(),
            session: VoiceSessionConfig::default(),
            tts: TtsConfig::default(),
            duplex: DuplexConfig::default(),
        }
    }
}
impl Eq for VoiceConfig {}

impl VoiceConfig {
    /// Валидация параметров аудиоконвейера, признаков, wake-режимов, Training, STT, сессии, TTS и дуплекса.
    pub fn validate(&self) -> Result<(), String> {
        if self.callback_ring_capacity_samples < 512 {
            return Err(
                "voice.callback_ring_capacity_samples must be at least 512 samples".to_string(),
            );
        }
        if self.dsp_chunk_frames < 64 || self.dsp_chunk_frames > 16_384 {
            return Err("voice.dsp_chunk_frames must be in 64..=16384".to_string());
        }
        if self.history_duration_secs == 0 || self.history_duration_secs > 300 {
            return Err("voice.history_duration_secs must be in 1..=300".to_string());
        }
        let history_total_ms = u64::from(self.history_duration_secs) * 1_000;
        if u64::from(self.pre_roll_ms) >= history_total_ms {
            return Err(
                "voice.pre_roll_ms must be strictly less than voice.history_duration_secs * 1000"
                    .to_string(),
            );
        }
        if self.device_loss_timeout_ms < 100 {
            return Err("voice.device_loss_timeout_ms must be >= 100 ms".to_string());
        }
        if self.models_manifest_path.as_os_str().is_empty() {
            return Err("voice.models_manifest_path must not be empty".to_string());
        }
        self.vad.validate()?;
        self.features.validate()?;
        self.wake.validate()?;
        self.training.validate()?;
        self.stt.validate()?;
        self.session.validate()?;
        self.tts.validate()?;
        self.duplex.validate()?;
        Ok(())
    }

    /// Ёмкость `AudioHistory` в отсчётах при 16 кГц mono.
    pub fn history_capacity_samples(&self) -> usize {
        (INTERNAL_SAMPLE_RATE as usize) * (self.history_duration_secs as usize)
    }

    /// Длина `pre-roll` в отсчётах при 16 кГц mono.
    pub fn pre_roll_samples(&self) -> usize {
        ((u64::from(INTERNAL_SAMPLE_RATE) * u64::from(self.pre_roll_ms)) / 1_000) as usize
    }
}

/// Описание одного модельного артефакта в `models/manifest.toml` (`7.md`: пути с SHA-256).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelArtifactEntry {
    pub path: PathBuf,
    pub sha256: String,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub personal_use_only: bool,
}

/// Манифест локальных моделей `models/manifest.toml` (никакого автоскачивания из кода).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelsManifest {
    #[serde(default)]
    pub models: BTreeMap<String, ModelArtifactEntry>,
}

impl ModelsManifest {
    /// Загружает `models/manifest.toml` с диска.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, VoiceError> {
        let path_ref = path.as_ref();
        let raw = fs::read_to_string(path_ref).map_err(|source| VoiceError::ManifestIo {
            path: path_ref.display().to_string(),
            reason: source.to_string(),
        })?;
        toml::from_str::<Self>(&raw).map_err(|err| VoiceError::ManifestParse {
            path: path_ref.display().to_string(),
            reason: err.to_string(),
        })
    }

    /// Проверяет существование файла модели и совпадение SHA-256 (без скачивания из сети).
    pub fn verify_model(&self, key: &str) -> Result<PathBuf, VoiceError> {
        let entry = self
            .models
            .get(key)
            .ok_or_else(|| VoiceError::ModelNotConfigured {
                model_key: key.to_string(),
            })?;
        let bytes = fs::read(&entry.path).map_err(|source| VoiceError::ModelFileMissing {
            model_key: key.to_string(),
            path: entry.path.display().to_string(),
            reason: source.to_string(),
        })?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual_hex = format!("{:x}", hasher.finalize());
        let expected_hex = entry.sha256.trim().to_ascii_lowercase();
        if actual_hex != expected_hex {
            return Err(VoiceError::ModelChecksumMismatch {
                model_key: key.to_string(),
                path: entry.path.display().to_string(),
                expected: expected_hex,
                actual: actual_hex,
            });
        }
        Ok(entry.path.clone())
    }
}

/// Сводные метрики аудиотракта Части 7A.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AudioPipelineMetrics {
    pub callback_invocations: u64,
    pub captured_frames: u64,
    pub dropped_samples: u64,
    pub overrun_events: u64,
    pub sequence_number: u64,
    pub stream_errors: u64,
    pub produced_16k_samples: u64,
    pub history_latest_sample_index: u64,
    pub history_wraparound_count: u64,
}

/// Ошибки аудиовхода, DSP, `AudioHistory`, `Vad`, `Wake`, `STT`, `AEC`, `AudioInputSource` и `Training`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VoiceError {
    #[error("no audio input device available: {0}")]
    NoInputDevice(String),
    #[error("preferred audio input device '{0}' not found")]
    PreferredDeviceNotFound(String),
    #[error("no supported capture format on device '{device}': {reason}")]
    FormatNegotiationFailed { device: String, reason: String },
    #[error("audio stream error on device '{device}': {reason}")]
    StreamError { device: String, reason: String },
    #[error("audio device lost or timed out after {elapsed_ms} ms")]
    DeviceLost { elapsed_ms: u64 },
    #[error("resampler initialization or processing error: {0}")]
    Resampler(String),
    #[error("invalid audio history range [{start_sample}..{end_sample}): {reason}")]
    InvalidHistoryRange {
        start_sample: u64,
        end_sample: u64,
        reason: String,
    },
    #[error("requested audio range [{requested_start}..{requested_end}) was overwritten (oldest available sample is {oldest_available})")]
    HistoryRangeOverwritten {
        requested_start: u64,
        requested_end: u64,
        oldest_available: u64,
    },
    #[error("VAD error: {0}")]
    Vad(String),
    #[error("KWS feature extractor error: {0}")]
    Features(String),
    #[error("wake lexicon error at '{path}': {reason}")]
    Lexicon { path: String, reason: String },
    #[error("wake pipeline error: {0}")]
    Wake(String),
    #[error("STT error: {0}")]
    Stt(String),
    #[error("AEC / duplex error: {0}")]
    Aec(String),
    #[error("audio input source error at '{path}': {reason}")]
    AudioSource { path: String, reason: String },
    #[error("training recorder error at '{path}': {reason}")]
    Training { path: String, reason: String },
    #[error("failed to read models manifest '{path}': {reason}")]
    ManifestIo { path: String, reason: String },
    #[error("failed to parse models manifest '{path}': {reason}")]
    ManifestParse { path: String, reason: String },
    #[error("model '{model_key}' is not configured in models/manifest.toml")]
    ModelNotConfigured { model_key: String },
    #[error("model '{model_key}' file missing at '{path}': {reason}")]
    ModelFileMissing {
        model_key: String,
        path: String,
        reason: String,
    },
    #[error("model '{model_key}' SHA-256 mismatch at '{path}': expected {expected}, found {actual}")]
    ModelChecksumMismatch {
        model_key: String,
        path: String,
        expected: String,
        actual: String,
    },
}