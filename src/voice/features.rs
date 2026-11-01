// src/voice/features.rs
//! Версионируемое извлечение акустических признаков (Log-Mel / STFT, скользящее окно
//! классификатора) и калибруемый решатель `WakeDecisionGate` (Этап 7B, п. 6 `7.md`).

use std::collections::VecDeque;
use std::f32::consts::PI;

use serde::{Deserialize, Serialize};

use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};

/// Текущая версия схемы акустических признаков KWS.
pub const FEATURE_SCHEMA_VERSION_V1: u32 = 1;

/// Способ нормализации лог-мел признаков (п. 6 `7.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureNormalization {
    /// Без дополнительной нормализации (сырой `ln(mel_energy + 1e-6)`).
    None,
    /// Пер-оконная нормализация к нулевому среднему и единичной дисперсии (CMVN).
    LogMelZeroMeanUnitVar,
    /// Масштабирование, совместимое с входом `openWakeWord` (`mel / 10.0 + 2.0`).
    OpenWakeWordScale,
}

/// Формат упаковки тензора признаков для подачи в модель (п. 6 `7.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureTensorLayout {
    /// `[frames, mel_bins]` (2D).
    FramesByBins,
    /// `[1, frames, mel_bins]` (3D).
    BatchFramesBins,
    /// `[1, 1, frames, mel_bins]` (4D NCHW).
    BatchChannelsFramesBins,
}

/// Версионированная конфигурация расчёта акустических признаков KWS (п. 6 `7.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureConfigV1 {
    pub schema_version: u32,
    pub sample_rate: u32,
    pub stft_window_samples: usize,
    pub stft_hop_samples: usize,
    pub fft_size: usize,
    pub mel_bins: usize,
    pub classifier_window_ms: u32,
    pub classifier_step_ms: u32,
    pub normalization: FeatureNormalization,
    pub layout: FeatureTensorLayout,
}

impl Default for FeatureConfigV1 {
    fn default() -> Self {
        Self {
            schema_version: FEATURE_SCHEMA_VERSION_V1,
            sample_rate: INTERNAL_SAMPLE_RATE,
            stft_window_samples: 400, // 25 мс @ 16 кГц
            stft_hop_samples: 160,    // 10 мс @ 16 кГц
            fft_size: 512,
            mel_bins: 32,
            classifier_window_ms: 1_200, // 1.2 с (кандидат из диапазона 1.0..=1.5 с)
            classifier_step_ms: 80,      // 80 мс (кандидат из диапазона 80..=100 мс)
            normalization: FeatureNormalization::OpenWakeWordScale,
            layout: FeatureTensorLayout::BatchFramesBins,
        }
    }
}

impl Eq for FeatureConfigV1 {}

impl FeatureConfigV1 {
    /// Валидация параметров признаков и совместимости с внутренним трактом 16 кГц.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != FEATURE_SCHEMA_VERSION_V1 {
            return Err(format!(
                "voice.features.schema_version must be {FEATURE_SCHEMA_VERSION_V1}, got {}",
                self.schema_version
            ));
        }
        if self.sample_rate != INTERNAL_SAMPLE_RATE {
            return Err(format!(
                "voice.features.sample_rate must be {INTERNAL_SAMPLE_RATE} Hz"
            ));
        }
        if self.stft_window_samples < 64 || self.stft_window_samples > self.fft_size {
            return Err(
                "voice.features.stft_window_samples must be in 64..=fft_size".to_string(),
            );
        }
        if self.stft_hop_samples == 0 || self.stft_hop_samples > self.stft_window_samples {
            return Err(
                "voice.features.stft_hop_samples must be in 1..=stft_window_samples".to_string(),
            );
        }
        if !self.fft_size.is_power_of_two() || self.fft_size < 128 || self.fft_size > 2048 {
            return Err(
                "voice.features.fft_size must be a power of two in 128..=2048".to_string(),
            );
        }
        if self.mel_bins < 8 || self.mel_bins > 128 {
            return Err("voice.features.mel_bins must be in 8..=128".to_string());
        }
        if self.classifier_window_ms < 500 || self.classifier_window_ms > 3_000 {
            return Err(
                "voice.features.classifier_window_ms must be in 500..=3000 ms".to_string(),
            );
        }
        if self.classifier_step_ms < 20 || self.classifier_step_ms > 500 {
            return Err("voice.features.classifier_step_ms must be in 20..=500 ms".to_string());
        }
        Ok(())
    }

    /// Длина окна классификатора в отсчётах (например, 19 200 при 1200 мс @ 16 кГц).
    pub fn classifier_window_samples(&self) -> usize {
        ((u64::from(self.sample_rate) * u64::from(self.classifier_window_ms)) / 1_000) as usize
    }

    /// Шаг сдвига окна классификатора в отсчётах (например, 1 280 при 80 мс @ 16 кГц).
    pub fn classifier_step_samples(&self) -> usize {
        ((u64::from(self.sample_rate) * u64::from(self.classifier_step_ms)) / 1_000) as usize
    }

    /// Число STFT-фреймов внутри одного окна классификатора.
    pub fn expected_frames_per_window(&self) -> usize {
        let win = self.classifier_window_samples();
        if win < self.stft_window_samples {
            return 0;
        }
        1 + (win - self.stft_window_samples) / self.stft_hop_samples
    }
}

/// Детерминированный экстрактор Log-Mel признаков с инкрементальным расчётом STFT-фреймов.
pub struct LogMelFeatureExtractor {
    config: FeatureConfigV1,
    hann_window: Vec<f32>,
    mel_filterbank: Vec<Vec<(usize, f32)>>,
    active_fft_bins: Vec<usize>,
    cos_table: Vec<f32>,
    sin_table: Vec<f32>,
    stft_sample_buffer: VecDeque<f32>,
    mel_frame_buffer: VecDeque<Vec<f32>>,
    total_samples_pushed: usize,
    samples_since_last_emit: usize,
}

impl LogMelFeatureExtractor {
    /// Создаёт экстрактор признаков по версионированной конфигурации.
    pub fn new(config: FeatureConfigV1) -> Result<Self, VoiceError> {
        config.validate().map_err(VoiceError::Features)?;
        let hann_window: Vec<f32> = (0..config.stft_window_samples)
            .map(|n| {
                0.5 * (1.0 - (2.0 * PI * (n as f32) / (config.stft_window_samples as f32)).cos())
            })
            .collect();

        let num_fft_bins = config.fft_size / 2 + 1;
        let mel_filterbank = build_mel_filterbank(
            config.sample_rate,
            config.fft_size,
            config.mel_bins,
            num_fft_bins,
        );

        let mut active_mask = vec![false; num_fft_bins];
        for weights in &mel_filterbank {
            for &(bin, _) in weights {
                active_mask[bin] = true;
            }
        }
        let active_fft_bins: Vec<usize> = active_mask
            .into_iter()
            .enumerate()
            .filter_map(|(k, used)| if used { Some(k) } else { None })
            .collect();

        let mut cos_table = Vec::with_capacity(num_fft_bins * config.stft_window_samples);
        let mut sin_table = Vec::with_capacity(num_fft_bins * config.stft_window_samples);
        for k in 0..num_fft_bins {
            for n in 0..config.stft_window_samples {
                let angle = 2.0 * PI * (k as f32) * (n as f32) / (config.fft_size as f32);
                cos_table.push(angle.cos());
                sin_table.push(angle.sin());
            }
        }

        let expected_frames = config.expected_frames_per_window();
        Ok(Self {
            config,
            hann_window,
            mel_filterbank,
            active_fft_bins,
            cos_table,
            sin_table,
            stft_sample_buffer: VecDeque::with_capacity(1024),
            mel_frame_buffer: VecDeque::with_capacity(expected_frames + 16),
            total_samples_pushed: 0,
            samples_since_last_emit: 0,
        })
    }

    pub fn config(&self) -> &FeatureConfigV1 {
        &self.config
    }

    /// Сбрасывает накопленное скользящее окно аудио и STFT-фреймов.
    pub fn reset(&mut self) {
        self.stft_sample_buffer.clear();
        self.mel_frame_buffer.clear();
        self.total_samples_pushed = 0;
        self.samples_since_last_emit = 0;
    }

    /// Инкрементально вычисляет новые STFT Log-Mel фреймы по мере поступления сэмплов
    /// и каждые `classifier_step_samples` возвращает окно `(start_sample, end_sample, features)`.
    pub fn push_samples_and_poll_window(
        &mut self,
        samples_16k: &[f32],
        end_sample_index: u64,
    ) -> Option<(u64, u64, Vec<f32>)> {
        let win_len = self.config.classifier_window_samples();
        let step_len = self.config.classifier_step_samples();
        let stft_win = self.config.stft_window_samples;
        let stft_hop = self.config.stft_hop_samples;
        let expected_frames = self.config.expected_frames_per_window();

        self.stft_sample_buffer.extend(samples_16k.iter().copied());
        self.total_samples_pushed = self.total_samples_pushed.saturating_add(samples_16k.len());
        self.samples_since_last_emit = self
            .samples_since_last_emit
            .saturating_add(samples_16k.len());

        let mut frame_scratch = vec![0.0f32; stft_win];
        let mut power_spectrum = vec![0.0f32; self.config.fft_size / 2 + 1];

        while self.stft_sample_buffer.len() >= stft_win {
            for (dst, &src) in frame_scratch
                .iter_mut()
                .zip(self.stft_sample_buffer.iter().take(stft_win))
            {
                *dst = src;
            }
            let mel_frame = self.compute_single_mel_frame(&mut frame_scratch, &mut power_spectrum);
            self.mel_frame_buffer.push_back(mel_frame);
            if self.mel_frame_buffer.len() > expected_frames {
                self.mel_frame_buffer.pop_front();
            }
            self.stft_sample_buffer.drain(..stft_hop);
        }

        if self.total_samples_pushed >= win_len
            && self.mel_frame_buffer.len() == expected_frames
            && self.samples_since_last_emit >= step_len
        {
            self.samples_since_last_emit = 0;
            let mut features = Vec::with_capacity(expected_frames * self.config.mel_bins);
            for frame in &self.mel_frame_buffer {
                features.extend_from_slice(frame);
            }
            apply_normalization(&mut features, self.config.normalization);
            let start_sample = end_sample_index.saturating_sub(win_len as u64);
            return Some((start_sample, end_sample_index, features));
        }
        None
    }

    /// Вычисляет вектор Log-Mel признаков для переданного целого окна `16 кГц mono`.
    pub fn compute_window_features(&self, window_16k: &[f32]) -> Result<Vec<f32>, VoiceError> {
        let expected_samples = self.config.classifier_window_samples();
        if window_16k.len() != expected_samples {
            return Err(VoiceError::Features(format!(
                "expected window of {expected_samples} samples, got {}",
                window_16k.len()
            )));
        }

        let num_frames = self.config.expected_frames_per_window();
        let mel_bins = self.config.mel_bins;
        let win_samples = self.config.stft_window_samples;
        let hop_samples = self.config.stft_hop_samples;
        let num_fft_bins = self.config.fft_size / 2 + 1;

        let mut features = Vec::with_capacity(num_frames * mel_bins);
        let mut power_spectrum = vec![0.0f32; num_fft_bins];
        let mut windowed = vec![0.0f32; win_samples];

        for frame_idx in 0..num_frames {
            let offset = frame_idx * hop_samples;
            windowed.copy_from_slice(&window_16k[offset..offset + win_samples]);
            let mel_frame = self.compute_single_mel_frame(&mut windowed, &mut power_spectrum);
            features.extend_from_slice(&mel_frame);
        }

        apply_normalization(&mut features, self.config.normalization);
        Ok(features)
    }

    fn compute_single_mel_frame(
        &self,
        windowed: &mut [f32],
        power_spectrum: &mut [f32],
    ) -> Vec<f32> {
        let win_samples = self.config.stft_window_samples;
        for i in 0..win_samples {
            windowed[i] *= self.hann_window[i];
        }

        let inv_fft = 1.0 / (self.config.fft_size as f32);
        for &k in &self.active_fft_bins {
            let row = k * win_samples;
            let cos_row = &self.cos_table[row..row + win_samples];
            let sin_row = &self.sin_table[row..row + win_samples];
            let mut re = 0.0f32;
            let mut im = 0.0f32;
            for n in 0..win_samples {
                let x = windowed[n];
                re += x * cos_row[n];
                im -= x * sin_row[n];
            }
            power_spectrum[k] = (re * re + im * im) * inv_fft;
        }

        let mut mel_frame = Vec::with_capacity(self.config.mel_bins);
        for weights in &self.mel_filterbank {
            let mut mel_energy = 0.0f32;
            for &(bin, w) in weights {
                mel_energy += power_spectrum[bin] * w;
            }
            mel_frame.push((mel_energy.max(1e-6)).ln());
        }
        mel_frame
    }
}

fn hz_to_mel(hz: f32) -> f32 {
    2595.0 * (1.0 + hz / 700.0).log10()
}

fn mel_to_hz(mel: f32) -> f32 {
    700.0 * (10.0f32.powf(mel / 2595.0) - 1.0)
}

fn build_mel_filterbank(
    sample_rate: u32,
    fft_size: usize,
    mel_bins: usize,
    num_fft_bins: usize,
) -> Vec<Vec<(usize, f32)>> {
    let low_mel = hz_to_mel(60.0);
    let high_mel = hz_to_mel((sample_rate as f32) * 0.5);
    let mel_points: Vec<f32> = (0..=mel_bins + 1)
        .map(|i| low_mel + (high_mel - low_mel) * (i as f32) / ((mel_bins + 1) as f32))
        .collect();
    let fft_bins: Vec<f32> = mel_points
        .iter()
        .map(|&m| (fft_size as f32 + 1.0) * mel_to_hz(m) / (sample_rate as f32))
        .collect();

    let mut bank = Vec::with_capacity(mel_bins);
    for m in 1..=mel_bins {
        let f_left = fft_bins[m - 1];
        let f_center = fft_bins[m];
        let f_right = fft_bins[m + 1];
        let mut weights = Vec::new();
        for k in 0..num_fft_bins {
            let kf = k as f32;
            let w = if kf >= f_left && kf <= f_center && f_center > f_left {
                (kf - f_left) / (f_center - f_left)
            } else if kf > f_center && kf <= f_right && f_right > f_center {
                (f_right - kf) / (f_right - f_center)
            } else {
                0.0
            };
            if w > 0.0 {
                weights.push((k, w));
            }
        }
        bank.push(weights);
    }
    bank
}

fn apply_normalization(features: &mut [f32], mode: FeatureNormalization) {
    if features.is_empty() {
        return;
    }
    match mode {
        FeatureNormalization::None => {}
        FeatureNormalization::OpenWakeWordScale => {
            for v in features.iter_mut() {
                *v = (*v / 10.0) + 2.0;
            }
        }
        FeatureNormalization::LogMelZeroMeanUnitVar => {
            let n = features.len() as f32;
            let mean = features.iter().sum::<f32>() / n;
            let var = features
                .iter()
                .map(|&x| {
                    let d = x - mean;
                    d * d
                })
                .sum::<f32>()
                / n;
            let std = (var + 1e-5).sqrt();
            for v in features.iter_mut() {
                *v = (*v - mean) / std;
            }
        }
    }
}

/// Параметры принятия решения о срабатывании KWS (п. 6 `7.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeDecisionConfig {
    pub threshold: f32,
    pub speaking_threshold: f32,
    pub consecutive_detections: u32,
    pub hysteresis_release_threshold: f32,
    pub cooldown_after_wake_ms: u32,
    pub cooldown_after_tts_ms: u32,
    pub score_is_calibrated_probability: bool,
}

impl Default for WakeDecisionConfig {
    fn default() -> Self {
        Self {
            threshold: 0.55,
            speaking_threshold: 0.78,
            consecutive_detections: 2,
            hysteresis_release_threshold: 0.35,
            cooldown_after_wake_ms: 1_800,
            cooldown_after_tts_ms: 600,
            score_is_calibrated_probability: false,
        }
    }
}

impl Eq for WakeDecisionConfig {}

impl WakeDecisionConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(0.0..=1.0).contains(&self.threshold) || self.threshold <= 0.0 {
            return Err("wake.decision.threshold must be in (0.0, 1.0]".to_string());
        }
        if !(0.0..=1.0).contains(&self.speaking_threshold)
            || self.speaking_threshold < self.threshold
        {
            return Err(
                "wake.decision.speaking_threshold must be in [threshold, 1.0]".to_string(),
            );
        }
        if self.consecutive_detections == 0 || self.consecutive_detections > 20 {
            return Err("wake.decision.consecutive_detections must be in 1..=20".to_string());
        }
        if !(0.0..=self.threshold).contains(&self.hysteresis_release_threshold) {
            return Err(
                "wake.decision.hysteresis_release_threshold must be in [0.0, threshold]"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// Результат оценки одного шага решателя `WakeDecisionGate`.
#[derive(Debug, Clone, PartialEq)]
pub struct WakeFrameDecision {
    pub triggered: bool,
    pub raw_score: f32,
    pub effective_threshold: f32,
    pub consecutive_hits: u32,
    pub suppressed_by_cooldown: bool,
    pub suppressed_by_hysteresis: bool,
}

/// Калибруемый решатель с гистерезисом, серией последовательных срабатываний и кулдаунами.
#[derive(Debug, Clone)]
pub struct WakeDecisionGate {
    config: WakeDecisionConfig,
    sample_rate: u32,
    consecutive_hits: u32,
    armed_by_hysteresis: bool,
    cooldown_until_sample: u64,
}

impl WakeDecisionGate {
    pub fn new(config: WakeDecisionConfig, sample_rate: u32) -> Self {
        Self {
            config,
            sample_rate,
            consecutive_hits: 0,
            armed_by_hysteresis: true,
            cooldown_until_sample: 0,
        }
    }

    pub fn config(&self) -> &WakeDecisionConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: WakeDecisionConfig) {
        self.config = config;
    }

    pub fn reset(&mut self) {
        self.consecutive_hits = 0;
        self.armed_by_hysteresis = true;
        self.cooldown_until_sample = 0;
    }

    pub fn notify_tts_finished(&mut self, at_sample_index: u64) {
        let delta = ((u64::from(self.sample_rate)
            * u64::from(self.config.cooldown_after_tts_ms))
            / 1_000)
            .max(1);
        self.cooldown_until_sample = self.cooldown_until_sample.max(at_sample_index + delta);
        self.consecutive_hits = 0;
    }

    pub fn notify_wake_confirmed(&mut self, at_sample_index: u64) {
        let delta = ((u64::from(self.sample_rate)
            * u64::from(self.config.cooldown_after_wake_ms))
            / 1_000)
            .max(1);
        self.cooldown_until_sample = self.cooldown_until_sample.max(at_sample_index + delta);
        self.consecutive_hits = 0;
        self.armed_by_hysteresis = false;
    }

    pub fn evaluate(
        &mut self,
        raw_score: f32,
        frame_end_sample: u64,
        is_speaking: bool,
    ) -> WakeFrameDecision {
        let effective_threshold = if is_speaking {
            self.config.speaking_threshold
        } else {
            self.config.threshold
        };

        if raw_score <= self.config.hysteresis_release_threshold {
            self.armed_by_hysteresis = true;
        }

        if frame_end_sample < self.cooldown_until_sample {
            self.consecutive_hits = 0;
            return WakeFrameDecision {
                triggered: false,
                raw_score,
                effective_threshold,
                consecutive_hits: 0,
                suppressed_by_cooldown: true,
                suppressed_by_hysteresis: false,
            };
        }

        if !self.armed_by_hysteresis {
            return WakeFrameDecision {
                triggered: false,
                raw_score,
                effective_threshold,
                consecutive_hits: self.consecutive_hits,
                suppressed_by_cooldown: false,
                suppressed_by_hysteresis: true,
            };
        }

        if raw_score >= effective_threshold {
            self.consecutive_hits = self.consecutive_hits.saturating_add(1);
        } else {
            self.consecutive_hits = 0;
        }

        let triggered = self.consecutive_hits >= self.config.consecutive_detections;
        if triggered {
            self.notify_wake_confirmed(frame_end_sample);
        }

        WakeFrameDecision {
            triggered,
            raw_score,
            effective_threshold,
            consecutive_hits: self.consecutive_hits,
            suppressed_by_cooldown: false,
            suppressed_by_hysteresis: false,
        }
    }
}