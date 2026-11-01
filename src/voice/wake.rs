// src/voice/wake.rs
//! Контракт KWS (`WakeDetector`), режимы `both` / `oww` / `asr_text` / `either`,
//! `OwwWake` (`tract-onnx`), `AsrTextWake` (`sherpa-onnx` `OnlineRecognizer` + `WakeMatcher`)
//! с контролем `asr_duty_cycle_max`, и оркестратор `WakePipeline`
//! (Этап 7B, п. 4, 4a `7.md` и Приложение А).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::core::events::{UiEvent, VoiceState, WakeSource};
use crate::core::request::{CancelTarget, UserId, VoiceSessionId};
use crate::voice::features::{
    FeatureConfigV1, LogMelFeatureExtractor, WakeDecisionConfig, WakeDecisionGate,
};
use crate::voice::history::{AudioHistory, WakeAnchor};
use crate::voice::matcher::{
    EchoTextFilter, TokenWithTiming, WakeLexiconConfig, WakeMatchRejection, WakeMatcher,
};
use crate::voice::metrics::WakeRuntimeMetrics;
use crate::voice::vad::{Vad, VadEvent};
use crate::voice::{ModelsManifest, VoiceError, INTERNAL_CHANNELS, INTERNAL_SAMPLE_RATE};

/// Ключ модели `openWakeWord` в `models/manifest.toml`.
pub const MANIFEST_KEY_OWW_MODEL: &str = "oww_jarvis";

/// Рабочие режимы wake-конвейера (`wake.mode`, п. 4 `7.md` и Приложение А).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    /// По умолчанию при наличии модели `oww`: `OwwWake` постоянно, `AsrTextWake` подтверждает по окну.
    Both,
    /// Только акустический детектор `OwwWake`.
    Oww,
    /// Запасной режим без модели `oww`: `Vad` gate -> потоковый ASR с лимитом `asr_duty_cycle_max`.
    AsrText,
    /// Любой из двух детекторов (`OwwWake` ИЛИ `AsrTextWake`).
    Either,
}

impl WakeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Oww => "oww",
            Self::AsrText => "asr_text",
            Self::Either => "either",
        }
    }
}

/// Конфигурация wake-конвейера (`[voice.wake]` в `config/default.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeConfig {
    pub mode: WakeMode,
    pub lexicon_path: PathBuf,
    pub oww_model_manifest_key: String,
    pub asr_model_manifest_key: String,
    /// Максимальная длина окна подтверждения `AsrTextWake` после `OwwWake` (мс, `<= 2000`).
    pub confirm_window_ms: u32,
    /// Максимальная доля времени работы ASR за минуту в режиме `asr_text` (`0.02..=1.0`).
    pub asr_duty_cycle_max: f32,
    /// Окно ожидания продолжения фразы, если после «Джарвис» сразу наступила тишина (мс).
    pub followup_window_ms: u32,
    /// Длительность паузы для завершения захвата голосового запроса (мс).
    pub end_of_query_silence_ms: u32,
    /// Максимальная длительность одного голосового запроса после wake-токена (мс).
    pub max_query_duration_ms: u32,
    #[serde(default)]
    pub decision: WakeDecisionConfig,
}

impl Default for WakeConfig {
    fn default() -> Self {
        Self {
            mode: WakeMode::Both,
            lexicon_path: PathBuf::from("config/wake_ru.toml"),
            oww_model_manifest_key: MANIFEST_KEY_OWW_MODEL.to_string(),
            asr_model_manifest_key: "sherpa_asr_ru".to_string(),
            confirm_window_ms: 1_800,
            asr_duty_cycle_max: 0.25,
            followup_window_ms: 4_000,
            end_of_query_silence_ms: 800,
            max_query_duration_ms: 15_000,
            decision: WakeDecisionConfig::default(),
        }
    }
}

impl Eq for WakeConfig {}

impl WakeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.lexicon_path.as_os_str().is_empty() {
            return Err("voice.wake.lexicon_path must not be empty".to_string());
        }
        if self.confirm_window_ms == 0 || self.confirm_window_ms > 2_000 {
            return Err("voice.wake.confirm_window_ms must be in 1..=2000 ms".to_string());
        }
        if !(0.02..=1.0).contains(&self.asr_duty_cycle_max) {
            return Err("voice.wake.asr_duty_cycle_max must be in [0.02, 1.0]".to_string());
        }
        if self.followup_window_ms < 500 || self.followup_window_ms > 15_000 {
            return Err("voice.wake.followup_window_ms must be in 500..=15000 ms".to_string());
        }
        if self.end_of_query_silence_ms < 200 || self.end_of_query_silence_ms > 5_000 {
            return Err("voice.wake.end_of_query_silence_ms must be in 200..=5000 ms".to_string());
        }
        if self.max_query_duration_ms < 1_000 || self.max_query_duration_ms > 60_000 {
            return Err("voice.wake.max_query_duration_ms must be in 1000..=60000 ms".to_string());
        }
        self.decision.validate()
    }
}

/// Требования детектора к входному аудиопотоку (п. 4 `7.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeAudioRequirements {
    pub sample_rate: u32,
    pub channels: u8,
    pub preferred_frame_samples: usize,
}

/// Паспорт модели и рантайма KWS (п. 4, 5 `7.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeModelMetadata {
    pub backend_name: String,
    pub model_key: String,
    pub feature_schema_version: u32,
    /// Любая модель остаётся кандидатом до отчёта FAR/FRR владельца (п. 5 `7.md`).
    pub is_candidate_until_owner_eval: bool,
    pub personal_use_only: bool,
}

/// Пороговая конфигурация адаптера `WakeDetector` (п. 4, 6 `7.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeThresholdConfig {
    pub threshold: f32,
    pub speaking_threshold: f32,
    pub consecutive_detections: u32,
    pub hysteresis_release_threshold: f32,
}

/// Границы wake-слова в отсчётах 16 кГц с явной пометкой точности.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleBoundaryEstimate {
    pub wake_start_sample: u64,
    pub wake_end_sample: u64,
    pub is_estimated: bool,
}

/// Событие срабатывания детектора ключевого слова (п. 4, 4a `7.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeEvent {
    pub voice_session: VoiceSessionId,
    pub wake_start_sample: u64,
    pub wake_end_sample: u64,
    pub boundary_is_estimated: bool,
    pub source: WakeSource,
    /// Сырой счёт модели или оценка сходства (`raw_score`, не откалиброванная вероятность).
    pub raw_score: f32,
    pub matched_variant: String,
    pub trailing_query_text: String,
    pub is_cancel_command: bool,
    pub detected_at: jiff::Timestamp,
}

/// Контракт адаптера KWS (п. 4 `7.md`).
pub trait WakeDetector: Send {
    fn audio_requirements(&self) -> WakeAudioRequirements;
    fn metadata(&self) -> &WakeModelMetadata;
    fn threshold_config(&self) -> WakeThresholdConfig;
    fn set_threshold_config(&mut self, cfg: WakeThresholdConfig);
    fn reset(&mut self);
    fn process_frame(
        &mut self,
        frame_16k: &[f32],
        frame_start_sample: u64,
        is_speaking: bool,
    ) -> Result<Option<WakeEvent>, VoiceError>;
}

/// Акустический детектор `OwwWake` (openWakeWord на `tract-onnx`, ~1 поток).
pub struct OwwWake {
    metadata: WakeModelMetadata,
    extractor: LogMelFeatureExtractor,
    gate: WakeDecisionGate,
    #[cfg(feature = "oww")]
    tract_plan: Option<tract_onnx::prelude::TypedRunnableModel>,
    /// Явный test-double скорер для детерминированных тестов без внешних `.onnx` весов.
    custom_scorer: Option<Box<dyn FnMut(&[f32]) -> f32 + Send>>,
}

impl OwwWake {
    /// Создаёт `OwwWake` из `ModelsManifest` с проверкой SHA-256 и `personal_use_only`.
    /// Сигнатуры `tract_onnx::prelude::*` соответствуют `docs/api_notes/tract-onnx.md`.
    pub fn from_manifest(
        model_key: &str,
        manifest: &ModelsManifest,
        feature_cfg: FeatureConfigV1,
        decision_cfg: WakeDecisionConfig,
    ) -> Result<Self, VoiceError> {
        let model_path = manifest.verify_model(model_key)?;
        let entry = manifest.models.get(model_key).expect("verified above");
        let extractor = LogMelFeatureExtractor::new(feature_cfg.clone())?;
        let gate = WakeDecisionGate::new(decision_cfg, feature_cfg.sample_rate);

        #[cfg(feature = "oww")]
        let tract_plan = {
            use tract_onnx::prelude::*;
            let runnable = tract_onnx::onnx()
                .model_for_path(&model_path)
                .map_err(|e| VoiceError::Wake(format!("tract-onnx model_for_path error: {e}")))?
                .into_optimized()
                .map_err(|e| VoiceError::Wake(format!("tract-onnx into_optimized error: {e}")))?
                .into_runnable()
                .map_err(|e| VoiceError::Wake(format!("tract-onnx into_runnable error: {e}")))?;
            Some(runnable)
        };
        #[cfg(not(feature = "oww"))]
        let _ = model_path;

        Ok(Self {
            metadata: WakeModelMetadata {
                backend_name: "tract-onnx-oww".to_string(),
                model_key: model_key.to_string(),
                feature_schema_version: feature_cfg.schema_version,
                is_candidate_until_owner_eval: true,
                personal_use_only: entry.personal_use_only,
            },
            extractor,
            gate,
            #[cfg(feature = "oww")]
            tract_plan,
            custom_scorer: None,
        })
    }

    /// Создаёт тестовый экземпляр `OwwWake` (test double) с заданной функцией оценки признаков.
    pub fn new_with_scorer<F>(
        feature_cfg: FeatureConfigV1,
        decision_cfg: WakeDecisionConfig,
        scorer: F,
    ) -> Result<Self, VoiceError>
    where
        F: FnMut(&[f32]) -> f32 + Send + 'static,
    {
        let extractor = LogMelFeatureExtractor::new(feature_cfg.clone())?;
        let gate = WakeDecisionGate::new(decision_cfg, feature_cfg.sample_rate);
        Ok(Self {
            metadata: WakeModelMetadata {
                backend_name: "tract-onnx-oww-test-double".to_string(),
                model_key: "test_oww_jarvis".to_string(),
                feature_schema_version: feature_cfg.schema_version,
                is_candidate_until_owner_eval: true,
                personal_use_only: true,
            },
            extractor,
            gate,
            #[cfg(feature = "oww")]
            tract_plan: None,
            custom_scorer: Some(Box::new(scorer)),
        })
    }

    pub fn notify_tts_finished(&mut self, at_sample_index: u64) {
        self.gate.notify_tts_finished(at_sample_index);
    }

    fn infer_raw_score(&mut self, features: &[f32]) -> Result<f32, VoiceError> {
        if let Some(scorer) = self.custom_scorer.as_mut() {
            return Ok(scorer(features).clamp(0.0, 1.0));
        }
        #[cfg(feature = "oww")]
        if let Some(runnable) = self.tract_plan.as_ref() {
            use tract_onnx::prelude::*;
            let frames = self.extractor.config().expected_frames_per_window();
            let bins = self.extractor.config().mel_bins;
            let input: Tensor =
                tract_ndarray::Array3::<f32>::from_shape_vec((1, frames, bins), features.to_vec())
                    .map_err(|e| VoiceError::Wake(format!("feature tensor shape error: {e}")))?
                    .into_tensor();
            let outputs: TVec<TValue> = runnable
                .run(tvec!(input.into()))
                .map_err(|e| VoiceError::Wake(format!("tract-onnx run error: {e}")))?;
            let scores: &[f32] = outputs[0]
                .as_slice::<f32>()
                .map_err(|e| VoiceError::Wake(format!("tract-onnx as_slice error: {e}")))?;
            let score = scores.first().copied().unwrap_or(0.0);
            return Ok(score.clamp(0.0, 1.0));
        }
        Ok(0.0)
    }
}

impl WakeDetector for OwwWake {
    fn audio_requirements(&self) -> WakeAudioRequirements {
        WakeAudioRequirements {
            sample_rate: self.extractor.config().sample_rate,
            channels: INTERNAL_CHANNELS,
            preferred_frame_samples: self.extractor.config().classifier_step_samples(),
        }
    }

    fn metadata(&self) -> &WakeModelMetadata {
        &self.metadata
    }

    fn threshold_config(&self) -> WakeThresholdConfig {
        let c = self.gate.config();
        WakeThresholdConfig {
            threshold: c.threshold,
            speaking_threshold: c.speaking_threshold,
            consecutive_detections: c.consecutive_detections,
            hysteresis_release_threshold: c.hysteresis_release_threshold,
        }
    }

    fn set_threshold_config(&mut self, cfg: WakeThresholdConfig) {
        let mut d = self.gate.config().clone();
        d.threshold = cfg.threshold;
        d.speaking_threshold = cfg.speaking_threshold;
        d.consecutive_detections = cfg.consecutive_detections;
        d.hysteresis_release_threshold = cfg.hysteresis_release_threshold;
        self.gate.set_config(d);
    }

    fn reset(&mut self) {
        self.extractor.reset();
        self.gate.reset();
    }

    fn process_frame(
        &mut self,
        frame_16k: &[f32],
        frame_start_sample: u64,
        is_speaking: bool,
    ) -> Result<Option<WakeEvent>, VoiceError> {
        let end_sample = frame_start_sample + (frame_16k.len() as u64);
        let Some((win_start, win_end, features)) = self
            .extractor
            .push_samples_and_poll_window(frame_16k, end_sample)
        else {
            return Ok(None);
        };

        let raw_score = self.infer_raw_score(&features)?;
        let decision = self.gate.evaluate(raw_score, win_end, is_speaking);
        if decision.triggered {
            return Ok(Some(WakeEvent {
                voice_session: VoiceSessionId::new_v7(),
                wake_start_sample: win_start,
                wake_end_sample: win_end,
                boundary_is_estimated: true,
                source: WakeSource::Oww,
                raw_score: decision.raw_score,
                matched_variant: "джарвис".to_string(),
                trailing_query_text: String::new(),
                is_cancel_command: false,
                detected_at: jiff::Timestamp::now(),
            }));
        }
        Ok(None)
    }
}

/// Абстракция потокового распознавателя речи для подтверждения wake-слова (`AsrTextWake`).
pub trait StreamingWakeAsr: Send {
    fn accept_waveform(&mut self, samples_16k: &[f32]) -> Result<(), VoiceError>;
    fn partial_transcript(&mut self) -> Result<(String, Option<Vec<TokenWithTiming>>), VoiceError>;
    fn reset(&mut self);
}

/// Реализация `StreamingWakeAsr` поверх `sherpa_onnx::OnlineRecognizer` (feature `voice`).
/// Сигнатуры строго соответствуют `docs/api_notes/sherpa-onnx.md`.
#[cfg(feature = "voice")]
pub struct SherpaStreamingWakeAsr {
    recognizer: sherpa_onnx::OnlineRecognizer,
    stream: sherpa_onnx::OnlineStream,
    hotwords: Option<String>,
}

#[cfg(feature = "voice")]
impl SherpaStreamingWakeAsr {
    pub fn create(
        config: &sherpa_onnx::OnlineRecognizerConfig,
        hotwords: Option<String>,
    ) -> Result<Self, VoiceError> {
        let recognizer = sherpa_onnx::OnlineRecognizer::create(config).ok_or_else(|| {
            VoiceError::Wake("failed to create sherpa_onnx::OnlineRecognizer".to_string())
        })?;
        let stream = match hotwords.as_deref() {
            Some(hw) if !hw.trim().is_empty() => recognizer.create_stream_with_hotwords(hw),
            _ => recognizer.create_stream(),
        };
        Ok(Self {
            recognizer,
            stream,
            hotwords,
        })
    }
}

#[cfg(feature = "voice")]
impl StreamingWakeAsr for SherpaStreamingWakeAsr {
    fn accept_waveform(&mut self, samples_16k: &[f32]) -> Result<(), VoiceError> {
        self.stream
            .accept_waveform(INTERNAL_SAMPLE_RATE as i32, samples_16k);
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }
        Ok(())
    }

    fn partial_transcript(&mut self) -> Result<(String, Option<Vec<TokenWithTiming>>), VoiceError> {
        let Some(res) = self.recognizer.get_result(&self.stream) else {
            return Ok((String::new(), None));
        };
        let tokens = if !res.tokens.is_empty() && res.tokens.len() == res.timestamps.len() {
            let mut timed = Vec::with_capacity(res.tokens.len());
            for (idx, (tok, &ts_sec)) in res.tokens.iter().zip(res.timestamps.iter()).enumerate() {
                let start_s = (ts_sec.max(0.0) * (INTERNAL_SAMPLE_RATE as f32)).round() as u64;
                let end_s = res
                    .timestamps
                    .get(idx + 1)
                    .map(|&next_ts| {
                        (next_ts.max(ts_sec) * (INTERNAL_SAMPLE_RATE as f32)).round() as u64
                    })
                    .unwrap_or(start_s + 3_200);
                timed.push(TokenWithTiming {
                    text: tok.clone(),
                    start_sample: Some(start_s),
                    end_sample: Some(end_s),
                });
            }
            Some(timed)
        } else {
            None
        };
        Ok((res.text, tokens))
    }

    fn reset(&mut self) {
        self.recognizer.reset(&self.stream);
        self.stream = match self.hotwords.as_deref() {
            Some(hw) if !hw.trim().is_empty() => self.recognizer.create_stream_with_hotwords(hw),
            _ => self.recognizer.create_stream(),
        };
    }
}

/// Явно помеченный test-double `StreamingWakeAsr` для детерминированных модульных и интеграционных тестов.
pub struct ScriptedWakeAsr {
    handler: Box<
        dyn FnMut(&[f32]) -> (String, Option<Vec<TokenWithTiming>>) + Send,
    >,
    last_result: (String, Option<Vec<TokenWithTiming>>),
}

impl ScriptedWakeAsr {
    pub fn new_test_double<F>(handler: F) -> Self
    where
        F: FnMut(&[f32]) -> (String, Option<Vec<TokenWithTiming>>) + Send + 'static,
    {
        Self {
            handler: Box::new(handler),
            last_result: (String::new(), None),
        }
    }
}

impl StreamingWakeAsr for ScriptedWakeAsr {
    fn accept_waveform(&mut self, samples_16k: &[f32]) -> Result<(), VoiceError> {
        self.last_result = (self.handler)(samples_16k);
        Ok(())
    }

    fn partial_transcript(&mut self) -> Result<(String, Option<Vec<TokenWithTiming>>), VoiceError> {
        Ok(self.last_result.clone())
    }

    fn reset(&mut self) {
        self.last_result.0.clear();
        self.last_result.1 = None;
    }
}

/// Трекер лимита нагрузки ASR (`wake.asr_duty_cycle_max`, «секунд ASR в минуту»).
#[derive(Debug, Clone)]
pub struct AsrDutyCycleTracker {
    max_duty_cycle: f32,
    sample_rate: u32,
    window_events: VecDeque<(u64, u64)>, // (end_sample, asr_processed_samples)
    throttled_count: u64,
    throttle_skip_counter: u32,
}

impl AsrDutyCycleTracker {
    pub fn new(max_duty_cycle: f32, sample_rate: u32) -> Self {
        Self {
            max_duty_cycle: max_duty_cycle.clamp(0.02, 1.0),
            sample_rate,
            window_events: VecDeque::new(),
            throttled_count: 0,
            throttle_skip_counter: 0,
        }
    }

    /// Проверяет, допустимо ли запустить ASR на очередном интервале речи `now_sample`.
    /// При превышении `asr_duty_cycle_max` понижает частоту проверок и увеличивает счётчик.
    pub fn allow_asr_step(&mut self, now_sample: u64) -> bool {
        self.evict_older_than_minute(now_sample);
        let current_duty = self.current_duty_cycle();
        if current_duty <= self.max_duty_cycle {
            self.throttle_skip_counter = 0;
            return true;
        }
        self.throttled_count = self.throttled_count.saturating_add(1);
        self.throttle_skip_counter = self.throttle_skip_counter.wrapping_add(1);
        // При перегрузке пропускаем 3 из 4 проверок (понижение частоты, а не бесконечная работа)
        self.throttle_skip_counter % 4 == 0
    }

    pub fn record_asr_samples(&mut self, end_sample: u64, processed_samples: usize) {
        self.evict_older_than_minute(end_sample);
        self.window_events
            .push_back((end_sample, processed_samples as u64));
    }

    pub fn asr_seconds_per_minute(&self) -> f64 {
        let total_samples: u64 = self.window_events.iter().map(|(_, s)| *s).sum();
        (total_samples as f64) / f64::from(self.sample_rate)
    }

    pub fn current_duty_cycle(&self) -> f32 {
        (self.asr_seconds_per_minute() / 60.0) as f32
    }

    pub fn throttled_count(&self) -> u64 {
        self.throttled_count
    }

    fn evict_older_than_minute(&mut self, now_sample: u64) {
        let one_minute_samples = u64::from(self.sample_rate) * 60;
        let min_sample = now_sample.saturating_sub(one_minute_samples);
        while let Some(&(ts, _)) = self.window_events.front() {
            if ts < min_sample {
                self.window_events.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Текстовый детектор и верификатор `AsrTextWake` (п. 4a `7.md`).
pub struct AsrTextWake {
    asr: Box<dyn StreamingWakeAsr>,
    matcher: WakeMatcher,
    echo_filter: EchoTextFilter,
    duty_tracker: AsrDutyCycleTracker,
}

impl AsrTextWake {
    pub fn new(
        asr: Box<dyn StreamingWakeAsr>,
        lexicon: WakeLexiconConfig,
        asr_duty_cycle_max: f32,
    ) -> Result<Self, VoiceError> {
        let echo_filter = EchoTextFilter::new(lexicon.echo_similarity_reject_threshold);
        let matcher = WakeMatcher::new(lexicon)?;
        Ok(Self {
            asr,
            matcher,
            echo_filter,
            duty_tracker: AsrDutyCycleTracker::new(asr_duty_cycle_max, INTERNAL_SAMPLE_RATE),
        })
    }

    pub fn set_current_tts_utterance(&mut self, utterance: Option<String>) {
        self.echo_filter.set_current_tts_utterance(utterance);
    }

    pub fn duty_tracker(&self) -> &AsrDutyCycleTracker {
        &self.duty_tracker
    }

    pub fn reset(&mut self) {
        self.asr.reset();
    }

    /// Проверяет аудиосегмент `[segment_start_sample..segment_end_sample]` через потоковый ASR и `WakeMatcher`.
    /// Если wake не найден — распознанный текст уничтожается, обновляются только обезличенные счётчики.
    pub fn verify_audio_window(
        &mut self,
        window_samples: &[f32],
        segment_start_sample: u64,
        segment_end_sample: u64,
        is_speaking: bool,
        enforce_duty_cycle: bool,
        metrics: &WakeRuntimeMetrics,
    ) -> Result<Option<WakeEvent>, VoiceError> {
        if enforce_duty_cycle && !self.duty_tracker.allow_asr_step(segment_end_sample) {
            metrics.inc_duty_cycle_throttled();
            return Ok(None);
        }

        self.asr.reset();
        self.asr.accept_waveform(window_samples)?;
        self.duty_tracker
            .record_asr_samples(segment_end_sample, window_samples.len());
        metrics.record_asr_seconds_per_minute(self.duty_tracker.asr_seconds_per_minute());

        let (mut transcript, tokens) = self.asr.partial_transcript()?;
        let eval_res = self.matcher.evaluate_transcript(
            &transcript,
            tokens.as_deref(),
            segment_start_sample,
            segment_end_sample,
            is_speaking,
            &self.echo_filter,
        );

        // Приватность (п. 4a `7.md` и Приложение А): немедленно затираем буфер текста до wake
        transcript.clear();
        self.asr.reset();

        match eval_res {
            Ok(candidate) => {
                // Если границы были относительными внутри окна, сдвигаем к глобальному sample_index
                let (w_start, w_end) = if !candidate.boundary_is_estimated
                    && candidate.wake_start_sample < segment_start_sample
                {
                    (
                        segment_start_sample + candidate.wake_start_sample,
                        (segment_start_sample + candidate.wake_end_sample).min(segment_end_sample),
                    )
                } else {
                    (candidate.wake_start_sample, candidate.wake_end_sample)
                };
                Ok(Some(WakeEvent {
                    voice_session: VoiceSessionId::new_v7(),
                    wake_start_sample: w_start,
                    wake_end_sample: w_end,
                    boundary_is_estimated: candidate.boundary_is_estimated,
                    source: WakeSource::AsrText,
                    raw_score: candidate.similarity_score as f32,
                    matched_variant: candidate.matched_variant,
                    trailing_query_text: candidate.trailing_query_text,
                    is_cancel_command: candidate.is_cancel_command,
                    detected_at: jiff::Timestamp::now(),
                }))
            }
            Err(WakeMatchRejection::RejectedAsTtsEcho) => {
                metrics.inc_echo_rejected();
                metrics.inc_rejected_pre_wake();
                Ok(None)
            }
            Err(_) => {
                metrics.inc_rejected_pre_wake();
                Ok(None)
            }
        }
    }
}

/// Захваченный после подтверждения «Джарвис» голосовой запрос для передачи в Final STT (Этап 8).
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedVoiceQuery {
    pub anchor: WakeAnchor,
    pub source: WakeSource,
    pub initial_trailing_text: String,
    pub query_start_sample: u64,
    pub query_end_sample: u64,
    pub query_samples_16k: Vec<f32>,
}

/// Результат одного шага `WakePipeline::process_16k_chunk`.
#[derive(Debug, Clone, PartialEq)]
pub enum WakePipelineStepOutcome {
    Idle,
    WakeConfirmed(WakeEvent),
    CancelRequested {
        voice_session: VoiceSessionId,
        target: CancelTarget,
    },
    QueryCaptured(CapturedVoiceQuery),
}

#[derive(Debug, Clone)]
enum PipelinePhase {
    Listening,
    AwaitingOwwConfirm {
        oww_event: WakeEvent,
        window_start_sample: u64,
        confirm_deadline_sample: u64,
    },
    CapturingQuery {
        wake_event: WakeEvent,
        anchor: WakeAnchor,
        speech_seen_after_wake: bool,
        last_speech_sample: u64,
        followup_deadline_sample: u64,
        max_query_deadline_sample: u64,
    },
}

/// Единый always-on конвейер ожидания «Джарвис» и автоматической записи запроса (п. 4, 4a `7.md`).
pub struct WakePipeline {
    config: WakeConfig,
    owner_user: UserId,
    state: VoiceState,
    phase: PipelinePhase,
    oww: Option<Box<dyn WakeDetector>>,
    asr_wake: Option<AsrTextWake>,
    metrics: Arc<WakeRuntimeMetrics>,
    cooldown_until_sample: u64,
}

impl WakePipeline {
    pub fn new(
        config: WakeConfig,
        owner_user: UserId,
        oww: Option<Box<dyn WakeDetector>>,
        asr_wake: Option<AsrTextWake>,
        metrics: Arc<WakeRuntimeMetrics>,
    ) -> Result<Self, VoiceError> {
        config.validate().map_err(VoiceError::Wake)?;
        Ok(Self {
            config,
            owner_user,
            state: VoiceState::Standby,
            phase: PipelinePhase::Listening,
            oww,
            asr_wake,
            metrics,
            cooldown_until_sample: 0,
        })
    }

    pub fn state(&self) -> VoiceState {
        self.state
    }

    pub fn mode(&self) -> WakeMode {
        self.config.mode
    }

    pub fn metrics(&self) -> &Arc<WakeRuntimeMetrics> {
        &self.metrics
    }

    /// Сбрасывает внутреннюю фазу `WakePipeline` в ожидание нового wake-слова,
    /// когда захват запроса передан внешнему `VoiceSessionPipeline` (Этап 8).
    pub fn reset_to_listening(&mut self) {
        self.phase = PipelinePhase::Listening;
        if self.state != VoiceState::Speaking {
            self.state = VoiceState::Standby;
        }
    }

    /// Переводит конвейер в состояние `Speaking` (или возвращает в `Standby` с пост-TTS кулдауном).
    pub fn set_speaking_state(
        &mut self,
        speaking: bool,
        current_tts_text: Option<String>,
        at_sample_index: u64,
    ) -> UiEvent {
        if let Some(asr) = self.asr_wake.as_mut() {
            asr.set_current_tts_utterance(if speaking { current_tts_text } else { None });
        }
        if speaking {
            self.state = VoiceState::Speaking;
        } else {
            let cooldown_samples = (u64::from(INTERNAL_SAMPLE_RATE)
                * u64::from(self.config.decision.cooldown_after_tts_ms))
                / 1_000;
            self.cooldown_until_sample = self
                .cooldown_until_sample
                .max(at_sample_index + cooldown_samples);
            self.state = VoiceState::Standby;
        }
        UiEvent::VoiceState {
            state: self.state,
            at: jiff::Timestamp::now(),
        }
    }

    /// Обрабатывает очередной блок `16 кГц mono`, уже записанный в `AudioHistory`.
    pub fn process_16k_chunk<V: Vad>(
        &mut self,
        chunk_16k: &[f32],
        chunk_start_sample: u64,
        history: &mut AudioHistory,
        vad: &mut V,
        ui_events: &mut Vec<UiEvent>,
    ) -> Result<WakePipelineStepOutcome, VoiceError> {
        let chunk_end_sample = chunk_start_sample + (chunk_16k.len() as u64);
        let vad_event = vad.accept(chunk_16k, chunk_start_sample)?;
        let is_speaking_tts = self.state == VoiceState::Speaking;

        match self.phase.clone() {
            PipelinePhase::CapturingQuery {
                wake_event,
                anchor,
                mut speech_seen_after_wake,
                mut last_speech_sample,
                followup_deadline_sample,
                max_query_deadline_sample,
            } => {
                if vad_event.is_speech_active() || !wake_event.trailing_query_text.is_empty() {
                    speech_seen_after_wake = true;
                    if vad_event.is_speech_active() {
                        last_speech_sample = chunk_end_sample;
                    }
                }

                let silence_limit_samples = (u64::from(INTERNAL_SAMPLE_RATE)
                    * u64::from(self.config.end_of_query_silence_ms))
                    / 1_000;
                let end_by_silence = speech_seen_after_wake
                    && !vad_event.is_speech_active()
                    && chunk_end_sample.saturating_sub(last_speech_sample) >= silence_limit_samples;
                let end_by_followup_timeout =
                    !speech_seen_after_wake && chunk_end_sample >= followup_deadline_sample;
                let end_by_max_len = chunk_end_sample >= max_query_deadline_sample;

                if end_by_silence || end_by_max_len {
                    self.transition_state(VoiceState::Finalizing, ui_events);
                    let q_start = anchor.wake_end_sample.min(chunk_end_sample);
                    let mut query_samples = Vec::new();
                    if chunk_end_sample > q_start {
                        history.extract_exact_range(q_start, chunk_end_sample, &mut query_samples)?;
                    }
                    self.phase = PipelinePhase::Listening;
                    self.transition_state(VoiceState::Standby, ui_events);
                    return Ok(WakePipelineStepOutcome::QueryCaptured(CapturedVoiceQuery {
                        anchor,
                        source: wake_event.source,
                        initial_trailing_text: wake_event.trailing_query_text,
                        query_start_sample: q_start,
                        query_end_sample: chunk_end_sample,
                        query_samples_16k: query_samples,
                    }));
                } else if end_by_followup_timeout {
                    self.phase = PipelinePhase::Listening;
                    self.transition_state(VoiceState::Standby, ui_events);
                    return Ok(WakePipelineStepOutcome::Idle);
                } else {
                    self.phase = PipelinePhase::CapturingQuery {
                        wake_event,
                        anchor,
                        speech_seen_after_wake,
                        last_speech_sample,
                        followup_deadline_sample,
                        max_query_deadline_sample,
                    };
                    return Ok(WakePipelineStepOutcome::Idle);
                }
            }
            PipelinePhase::AwaitingOwwConfirm {
                oww_event,
                window_start_sample,
                confirm_deadline_sample,
            } => {
                if chunk_end_sample >= confirm_deadline_sample
                    || matches!(vad_event, VadEvent::SpeechEnd { .. })
                {
                    let mut window_buf = Vec::new();
                    let safe_start = window_start_sample.max(history.oldest_available_sample_index());
                    if chunk_end_sample > safe_start {
                        history.extract_exact_range(safe_start, chunk_end_sample, &mut window_buf)?;
                    }
                    self.phase = PipelinePhase::Listening;
                    let confirmed_opt = if let Some(asr_wake) = self.asr_wake.as_mut() {
                        asr_wake.verify_audio_window(
                            &window_buf,
                            safe_start,
                            chunk_end_sample,
                            is_speaking_tts,
                            false,
                            &self.metrics,
                        )?
                    } else {
                        None
                    };
                    if let Some(mut confirmed) = confirmed_opt {
                        confirmed.source = WakeSource::Both;
                        return self.on_wake_confirmed(
                            confirmed,
                            chunk_end_sample,
                            history,
                            ui_events,
                        );
                    }
                    if !is_speaking_tts {
                        self.transition_state(VoiceState::Standby, ui_events);
                    }
                    let _ = oww_event;
                    return Ok(WakePipelineStepOutcome::Idle);
                }
                return Ok(WakePipelineStepOutcome::Idle);
            }
            PipelinePhase::Listening => {}
        }

        if chunk_end_sample < self.cooldown_until_sample {
            self.metrics.inc_cooldown_suppressed();
            return Ok(WakePipelineStepOutcome::Idle);
        }

        if !is_speaking_tts {
            if vad_event.is_speech_active() && self.state == VoiceState::Standby {
                self.transition_state(VoiceState::SpeechDetected, ui_events);
            } else if !vad_event.is_speech_active() && self.state == VoiceState::SpeechDetected {
                self.transition_state(VoiceState::Standby, ui_events);
            }
        }

        let oww_hit = if matches!(
            self.config.mode,
            WakeMode::Both | WakeMode::Oww | WakeMode::Either
        ) {
            if let Some(oww) = self.oww.as_mut() {
                oww.process_frame(chunk_16k, chunk_start_sample, is_speaking_tts)?
            } else {
                None
            }
        } else {
            None
        };

        if let Some(oww_ev) = oww_hit {
            match self.config.mode {
                WakeMode::Oww | WakeMode::Either => {
                    return self.on_wake_confirmed(oww_ev, chunk_end_sample, history, ui_events);
                }
                WakeMode::Both => {
                    if self.asr_wake.is_some() {
                        self.transition_state(VoiceState::WakeScanning, ui_events);
                        let pre_roll = history.pre_roll_samples() as u64;
                        let win_start = oww_ev
                            .wake_start_sample
                            .saturating_sub(pre_roll)
                            .max(history.oldest_available_sample_index());
                        let confirm_samples = (u64::from(INTERNAL_SAMPLE_RATE)
                            * u64::from(self.config.confirm_window_ms))
                            / 1_000;
                        let mut immediate_buf = Vec::new();
                        if chunk_end_sample > win_start {
                            history.extract_exact_range(
                                win_start,
                                chunk_end_sample,
                                &mut immediate_buf,
                            )?;
                        }
                        let immediate_confirmed = if let Some(asr_wake) = self.asr_wake.as_mut() {
                            asr_wake.verify_audio_window(
                                &immediate_buf,
                                win_start,
                                chunk_end_sample,
                                is_speaking_tts,
                                false,
                                &self.metrics,
                            )?
                        } else {
                            None
                        };
                        if let Some(mut confirmed) = immediate_confirmed {
                            confirmed.source = WakeSource::Both;
                            return self.on_wake_confirmed(
                                confirmed,
                                chunk_end_sample,
                                history,
                                ui_events,
                            );
                        }
                        self.phase = PipelinePhase::AwaitingOwwConfirm {
                            oww_event: oww_ev,
                            window_start_sample: win_start,
                            confirm_deadline_sample: chunk_end_sample + confirm_samples,
                        };
                        return Ok(WakePipelineStepOutcome::Idle);
                    } else {
                        return self.on_wake_confirmed(oww_ev, chunk_end_sample, history, ui_events);
                    }
                }
                WakeMode::AsrText => {}
            }
        }

        if matches!(self.config.mode, WakeMode::AsrText | WakeMode::Either)
            && (vad_event.is_speech_active() || matches!(vad_event, VadEvent::SpeechEnd { .. }))
            && self.asr_wake.is_some()
        {
            if !is_speaking_tts {
                self.transition_state(VoiceState::WakeScanning, ui_events);
            }
            let speech_start = match vad_event {
                VadEvent::SpeechStart {
                    speech_start_sample,
                    ..
                }
                | VadEvent::SpeechContinue {
                    speech_start_sample,
                    ..
                }
                | VadEvent::SpeechEnd {
                    speech_start_sample,
                    ..
                } => speech_start_sample,
                VadEvent::Silence { .. } => chunk_start_sample,
            };
            let pre_roll = history.pre_roll_samples() as u64;
            let win_start = speech_start
                .saturating_sub(pre_roll)
                .max(history.oldest_available_sample_index());
            let mut window_buf = Vec::new();
            if chunk_end_sample > win_start {
                history.extract_exact_range(win_start, chunk_end_sample, &mut window_buf)?;
            }
            let confirmed_opt = if let Some(asr_wake) = self.asr_wake.as_mut() {
                asr_wake.verify_audio_window(
                    &window_buf,
                    win_start,
                    chunk_end_sample,
                    is_speaking_tts,
                    true,
                    &self.metrics,
                )?
            } else {
                None
            };
            if let Some(confirmed) = confirmed_opt {
                return self.on_wake_confirmed(confirmed, chunk_end_sample, history, ui_events);
            }
            if !is_speaking_tts && matches!(vad_event, VadEvent::SpeechEnd { .. }) {
                self.transition_state(VoiceState::Standby, ui_events);
            }
        }

        Ok(WakePipelineStepOutcome::Idle)
    }

    fn on_wake_confirmed(
        &mut self,
        wake_event: WakeEvent,
        now_sample: u64,
        history: &mut AudioHistory,
        ui_events: &mut Vec<UiEvent>,
    ) -> Result<WakePipelineStepOutcome, VoiceError> {
        let cooldown_samples = (u64::from(INTERNAL_SAMPLE_RATE)
            * u64::from(self.config.decision.cooldown_after_wake_ms))
            / 1_000;
        self.cooldown_until_sample = now_sample + cooldown_samples;

        let anchor = history.record_wake_event(
            wake_event.voice_session,
            wake_event.wake_start_sample,
            wake_event.wake_end_sample,
            wake_event.detected_at,
        )?;

        ui_events.push(UiEvent::WakeDetected {
            voice_session: wake_event.voice_session,
            source: wake_event.source,
        });
        self.transition_state(VoiceState::WakeConfirmed, ui_events);

        if wake_event.is_cancel_command {
            self.phase = PipelinePhase::Listening;
            self.transition_state(VoiceState::Standby, ui_events);
            return Ok(WakePipelineStepOutcome::CancelRequested {
                voice_session: wake_event.voice_session,
                target: CancelTarget::CurrentInteractive(self.owner_user),
            });
        }

        self.transition_state(VoiceState::CapturingQuery, ui_events);
        let followup_samples =
            (u64::from(INTERNAL_SAMPLE_RATE) * u64::from(self.config.followup_window_ms)) / 1_000;
        let max_query_samples =
            (u64::from(INTERNAL_SAMPLE_RATE) * u64::from(self.config.max_query_duration_ms))
                / 1_000;

        self.phase = PipelinePhase::CapturingQuery {
            speech_seen_after_wake: !wake_event.trailing_query_text.is_empty(),
            last_speech_sample: now_sample,
            followup_deadline_sample: now_sample + followup_samples,
            max_query_deadline_sample: now_sample + max_query_samples,
            anchor,
            wake_event: wake_event.clone(),
        };

        Ok(WakePipelineStepOutcome::WakeConfirmed(wake_event))
    }

    fn transition_state(&mut self, next: VoiceState, ui_events: &mut Vec<UiEvent>) {
        if self.state != next {
            self.state = next;
            ui_events.push(UiEvent::VoiceState {
                state: next,
                at: jiff::Timestamp::now(),
            });
        }
    }
}