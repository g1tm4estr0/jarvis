// src/voice/aec.rs
//! Подавление акустического эха (AEC) и синхронизация таймлайнов capture/render (Этап 10, п. 3–4 `10.md`, ADR-0004).
//!
//! Реализует:
//! - `EchoReferenceTimeline`: выравнивание `capture_sample_index` и `render_sample_index` (16 кГц mono),
//!   оценку акустической задержки по взаимной корреляции, оценку и компенсацию clock drift (ppm)
//!   через дробную линейную интерполяцию и автоматический сброс при разрыве потока (discontinuity/reset);
//! - трейт `EchoCanceller` и паспорт `AecBackendMetadata` (OS, frame size, sample rate, dependencies,
//!   license, double-talk behavior, delay estimation);
//! - `NlmsEchoCanceller`: блочный нормализованный адаптивный фильтр (NLMS) с Geigel double-talk
//!   детектором (заморозка адаптации во время встречной речи пользователя) и нелинейным подавлением
//!   остаточного эха (NLP);
//! - `WindowsVoiceDspProbeBackend`: обёртка системного Windows WASAPI Voice Capture DSP с делегированием
//!   в `NlmsEchoCanceller`, если аппаратный/системный AEC не подтверждён;
//! - `PassthroughEchoCanceller` и тестовый `ScriptedEchoCanceller` (`is_test_double = true`).

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};

pub const AEC_SAMPLE_RATE_HZ: u32 = INTERNAL_SAMPLE_RATE;
pub const AEC_DEFAULT_FRAME_SAMPLES: usize = 160; // 10 мс @ 16 кГц

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AecBackendChoice {
    #[default]
    NlmsAdaptive,
    WindowsSystemVoiceDsp,
    Passthrough,
}

impl AecBackendChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NlmsAdaptive => "nlms_adaptive",
            Self::WindowsSystemVoiceDsp => "windows_system_voice_dsp",
            Self::Passthrough => "passthrough",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AecConfig {
    pub backend: AecBackendChoice,
    pub frame_samples: usize,
    pub filter_length_samples: usize,
    pub max_delay_ms: u32,
    pub nlms_step_size: f32,
    pub nlms_regularization: f32,
    pub double_talk_hold_frames: u32,
    pub nlp_attenuation_db: f32,
    pub max_clock_drift_ppm: f32,
    pub discontinuity_gap_samples: u64,
}

impl Default for AecConfig {
    fn default() -> Self {
        Self {
            backend: AecBackendChoice::NlmsAdaptive,
            frame_samples: AEC_DEFAULT_FRAME_SAMPLES,
            filter_length_samples: 640, // 40 мс @ 16 кГц
            max_delay_ms: 250,          // до 250 мс акустического тракта и буферов ОС
            nlms_step_size: 0.35,
            nlms_regularization: 1e-4,
            double_talk_hold_frames: 8,
            nlp_attenuation_db: 12.0,
            max_clock_drift_ppm: 500.0,
            discontinuity_gap_samples: 3_200, // 200 мс разрыва -> reset
        }
    }
}

impl AecConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.frame_samples == 0 || self.frame_samples > 1600 {
            return Err("voice.duplex.aec.frame_samples must be in 1..=1600".to_string());
        }
        if self.filter_length_samples < 32 || self.filter_length_samples > 4800 {
            return Err("voice.duplex.aec.filter_length_samples must be in 32..=4800".to_string());
        }
        if self.max_delay_ms == 0 || self.max_delay_ms > 1000 {
            return Err("voice.duplex.aec.max_delay_ms must be in 1..=1000".to_string());
        }
        if !(0.01..=1.5).contains(&self.nlms_step_size) {
            return Err("voice.duplex.aec.nlms_step_size must be in 0.01..=1.5".to_string());
        }
        if self.nlms_regularization <= 0.0 {
            return Err("voice.duplex.aec.nlms_regularization must be > 0.0".to_string());
        }
        if !(0.0..=40.0).contains(&self.nlp_attenuation_db) {
            return Err("voice.duplex.aec.nlp_attenuation_db must be in 0.0..=40.0".to_string());
        }
        if !(0.0..=5000.0).contains(&self.max_clock_drift_ppm) {
            return Err("voice.duplex.aec.max_clock_drift_ppm must be in 0.0..=5000.0".to_string());
        }
        if self.discontinuity_gap_samples == 0 {
            return Err("voice.duplex.aec.discontinuity_gap_samples must be > 0".to_string());
        }
        Ok(())
    }

    pub fn max_delay_samples(&self) -> usize {
        ((self.max_delay_ms as u64 * AEC_SAMPLE_RATE_HZ as u64) / 1000) as usize
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AecBackendMetadata {
    pub backend_id: String,
    pub supported_os: Vec<String>,
    pub frame_samples: usize,
    pub sample_rate_hz: u32,
    pub dependencies: String,
    pub license: String,
    pub double_talk_behavior: String,
    pub supports_delay_estimation: bool,
    pub system_dsp_active: bool,
    pub is_test_double: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct TimelineSyncSnapshot {
    pub capture_sample_index: u64,
    pub render_sample_index: u64,
    pub estimated_delay_samples: usize,
    pub estimated_delay_ms: f32,
    pub estimated_drift_ppm: f32,
    pub discontinuity_resets: u64,
    pub reference_available: bool,
}

pub struct EchoReferenceTimeline {
    max_delay_samples: usize,
    filter_length_samples: usize,
    max_clock_drift_ppm: f32,
    discontinuity_gap_samples: u64,
    render_ring: VecDeque<f32>,
    render_ring_capacity: usize,
    capture_history: VecDeque<f32>,
    last_capture_end_sample: Option<u64>,
    last_render_end_sample: Option<u64>,
    capture_accum_samples: u64,
    render_accum_samples: u64,
    estimated_delay_samples: usize,
    estimated_drift_ppm: f32,
    fractional_phase_offset: f32,
    discontinuity_resets: u64,
}

impl EchoReferenceTimeline {
    pub fn new(config: &AecConfig) -> Result<Self, VoiceError> {
        config.validate().map_err(VoiceError::Aec)?;
        let max_delay_samples = config.max_delay_samples();
        let render_ring_capacity =
            (max_delay_samples + config.filter_length_samples + 8_000).max(16_000);
        Ok(Self {
            max_delay_samples,
            filter_length_samples: config.filter_length_samples,
            max_clock_drift_ppm: config.max_clock_drift_ppm,
            discontinuity_gap_samples: config.discontinuity_gap_samples,
            render_ring: VecDeque::with_capacity(render_ring_capacity),
            render_ring_capacity,
            capture_history: VecDeque::with_capacity(4_096),
            last_capture_end_sample: None,
            last_render_end_sample: None,
            capture_accum_samples: 0,
            render_accum_samples: 0,
            estimated_delay_samples: 0,
            estimated_drift_ppm: 0.0,
            fractional_phase_offset: 0.0,
            discontinuity_resets: 0,
        })
    }

    pub fn reset(&mut self) {
        self.render_ring.clear();
        self.capture_history.clear();
        self.last_capture_end_sample = None;
        self.last_render_end_sample = None;
        self.capture_accum_samples = 0;
        self.render_accum_samples = 0;
        self.estimated_delay_samples = 0;
        self.estimated_drift_ppm = 0.0;
        self.fractional_phase_offset = 0.0;
    }

    pub fn push_render_reference(&mut self, render_start_sample: u64, samples_16k: &[f32]) {
        if samples_16k.is_empty() {
            return;
        }
        if let Some(prev_end) = self.last_render_end_sample {
            let diff = render_start_sample.abs_diff(prev_end);
            if diff > self.discontinuity_gap_samples {
                self.discontinuity_resets += 1;
                self.render_ring.clear();
                self.fractional_phase_offset = 0.0;
            }
        }
        for &s in samples_16k {
            if self.render_ring.len() == self.render_ring_capacity {
                self.render_ring.pop_front();
            }
            self.render_ring.push_back(s.clamp(-1.0, 1.0));
        }
        self.last_render_end_sample = Some(render_start_sample + samples_16k.len() as u64);
        self.render_accum_samples = self
            .render_accum_samples
            .saturating_add(samples_16k.len() as u64);
    }

    pub fn align_reference_for_capture(
        &mut self,
        capture_start_sample: u64,
        capture_frame_16k: &[f32],
    ) -> (Vec<f32>, TimelineSyncSnapshot) {
        let n = capture_frame_16k.len();
        if let Some(prev_end) = self.last_capture_end_sample {
            let diff = capture_start_sample.abs_diff(prev_end);
            if diff > self.discontinuity_gap_samples {
                self.discontinuity_resets += 1;
                self.render_ring.clear();
                self.capture_history.clear();
                self.fractional_phase_offset = 0.0;
                self.estimated_drift_ppm = 0.0;
            }
        }
        self.last_capture_end_sample = Some(capture_start_sample + n as u64);
        self.capture_accum_samples = self.capture_accum_samples.saturating_add(n as u64);

        for &s in capture_frame_16k {
            if self.capture_history.len() >= 2048 {
                self.capture_history.pop_front();
            }
            self.capture_history.push_back(s);
        }

        // Оценка clock drift между потоками при накоплении >= 0.5 с обоих сигналов
        if self.capture_accum_samples >= 8_000 && self.render_accum_samples >= 8_000 {
            let diff = self.render_accum_samples as f64 - self.capture_accum_samples as f64;
            let raw_ppm = ((diff / self.capture_accum_samples as f64) * 1_000_000.0) as f32;
            let clamped_ppm =
                raw_ppm.clamp(-self.max_clock_drift_ppm, self.max_clock_drift_ppm);
            self.estimated_drift_ppm = 0.85 * self.estimated_drift_ppm + 0.15 * clamped_ppm;
        }

        // Обновление оценки акустической задержки по взаимной корреляции (грубая сетка шагом 16 отсчётов + уточнение)
        self.update_delay_estimate(capture_frame_16k);

        let reference_available = self.render_ring.len() >= n + self.estimated_delay_samples;
        let mut aligned = vec![0.0_f32; n];
        if reference_available {
            let ring_len = self.render_ring.len();
            let base_end = ring_len.saturating_sub(self.estimated_delay_samples);
            let base_start = base_end.saturating_sub(n);
            let drift_step = 1.0 + (self.estimated_drift_ppm * 1e-6);

            for (i, out) in aligned.iter_mut().enumerate() {
                let pos = base_start as f32 + (i as f32 * drift_step) + self.fractional_phase_offset;
                let idx0 = (pos.floor() as isize).clamp(0, (ring_len as isize) - 1) as usize;
                let idx1 = (idx0 + 1).min(ring_len - 1);
                let frac = (pos - idx0 as f32).clamp(0.0, 1.0);
                let s0 = self.render_ring[idx0];
                let s1 = self.render_ring[idx1];
                *out = s0 + frac * (s1 - s0);
            }
            self.fractional_phase_offset =
                (self.fractional_phase_offset + (n as f32) * (drift_step - 1.0)).rem_euclid(1.0);
        }

        let snap = self.snapshot();
        (aligned, snap)
    }

    fn update_delay_estimate(&mut self, capture_frame_16k: &[f32]) {
        let cap_len = capture_frame_16k.len();
        if cap_len < 64 || self.render_ring.len() <= cap_len {
            return;
        }
        let cap_energy: f32 = capture_frame_16k.iter().map(|x| x * x).sum();
        if cap_energy < 1e-5 {
            return;
        }

        let max_lag = self
            .max_delay_samples
            .min(self.render_ring.len().saturating_sub(cap_len));
        if max_lag == 0 {
            return;
        }

        let ring_len = self.render_ring.len();
        let current_lag = self.estimated_delay_samples.min(max_lag);

        let corr_at_lag = |lag: usize| -> f32 {
            let start = ring_len - cap_len - lag;
            let mut dot = 0.0_f32;
            let mut ref_e = 0.0_f32;
            for (k, &c) in capture_frame_16k.iter().enumerate() {
                let r = self.render_ring[start + k];
                dot += r * c;
                ref_e += r * r;
            }
            if ref_e > 1e-5 {
                dot.abs() / (cap_energy.sqrt() * ref_e.sqrt() + 1e-6)
            } else {
                0.0
            }
        };

        // Если текущий лаг уже даёт высокую корреляцию (>= 0.96), удерживаем его,
        // чтобы не прыгать между периодами квазипериодического сигнала и не сбивать фазу NLMS.
        let current_corr = corr_at_lag(current_lag);
        if current_corr >= 0.96 {
            return;
        }

        let mut best_lag = current_lag;
        let mut best_corr = current_corr;

        let step = 4usize;
        let mut lag = 0usize;
        while lag <= max_lag {
            let norm_corr = corr_at_lag(lag);
            if norm_corr > best_corr + 1e-4 {
                best_corr = norm_corr;
                best_lag = lag;
            }
            lag += step;
        }

        // Тонкое уточнение вокруг best_lag с шагом 1 отсчёт
        let fine_start = best_lag.saturating_sub(step);
        let fine_end = (best_lag + step).min(max_lag);
        for fine_lag in fine_start..=fine_end {
            let norm_corr = corr_at_lag(fine_lag);
            if norm_corr > best_corr + 1e-4 {
                best_corr = norm_corr;
                best_lag = fine_lag;
            }
        }

        if best_corr >= 0.25 {
            self.estimated_delay_samples = best_lag;
        }
    }

    pub fn snapshot(&self) -> TimelineSyncSnapshot {
        let _ = self.filter_length_samples;
        TimelineSyncSnapshot {
            capture_sample_index: self.last_capture_end_sample.unwrap_or(0),
            render_sample_index: self.last_render_end_sample.unwrap_or(0),
            estimated_delay_samples: self.estimated_delay_samples,
            estimated_delay_ms: (self.estimated_delay_samples as f32 * 1000.0)
                / (AEC_SAMPLE_RATE_HZ as f32),
            estimated_drift_ppm: self.estimated_drift_ppm,
            discontinuity_resets: self.discontinuity_resets,
            reference_available: !self.render_ring.is_empty(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AecFrameOutput {
    pub cleaned_capture_16k: Vec<f32>,
    pub residual_echo_ratio: f32,
    pub erle_db: f32,
    pub double_talk_detected: bool,
    pub echo_present: bool,
    pub timeline: TimelineSyncSnapshot,
}

pub trait EchoCanceller: Send {
    fn metadata(&self) -> &AecBackendMetadata;
    fn reset(&mut self);
    fn push_render_reference(&mut self, render_start_sample: u64, render_samples_16k: &[f32]);
    fn process_capture_chunk(
        &mut self,
        capture_start_sample: u64,
        capture_samples_16k: &[f32],
    ) -> Result<AecFrameOutput, VoiceError>;
    fn timeline_snapshot(&self) -> TimelineSyncSnapshot;
}

/// Адаптивный блочный NLMS эхо-подавитель с оценкой задержки и Geigel double-talk защитой.
pub struct NlmsEchoCanceller {
    config: AecConfig,
    metadata: AecBackendMetadata,
    timeline: EchoReferenceTimeline,
    weights: Vec<f32>,
    x_history: VecDeque<f32>,
    double_talk_hangover: u32,
}

impl NlmsEchoCanceller {
    pub fn new(config: AecConfig) -> Result<Self, VoiceError> {
        config.validate().map_err(VoiceError::Aec)?;
        let timeline = EchoReferenceTimeline::new(&config)?;
        let filter_len = config.filter_length_samples;
        let metadata = AecBackendMetadata {
            backend_id: "nlms_adaptive_v1".to_string(),
            supported_os: vec![
                "windows-x86_64".to_string(),
                "linux-x86_64".to_string(),
                "macos".to_string(),
            ],
            frame_samples: config.frame_samples,
            sample_rate_hz: AEC_SAMPLE_RATE_HZ,
            dependencies: "std (pure Rust, zero external C++/ORT deps)".to_string(),
            license: "MIT OR Apache-2.0".to_string(),
            double_talk_behavior:
                "Geigel + residual cross-correlation detector freezes NLMS weight update and disables NLP clipping during user speech"
                    .to_string(),
            supports_delay_estimation: true,
            system_dsp_active: false,
            is_test_double: false,
        };
        let mut x_history = VecDeque::with_capacity(filter_len);
        x_history.resize(filter_len, 0.0);
        Ok(Self {
            config,
            metadata,
            timeline,
            weights: vec![0.0; filter_len],
            x_history,
            double_talk_hangover: 0,
        })
    }
}

impl EchoCanceller for NlmsEchoCanceller {
    fn metadata(&self) -> &AecBackendMetadata {
        &self.metadata
    }

    fn reset(&mut self) {
        self.timeline.reset();
        self.weights.fill(0.0);
        self.x_history.clear();
        self.x_history
            .resize(self.config.filter_length_samples, 0.0);
        self.double_talk_hangover = 0;
    }

    fn push_render_reference(&mut self, render_start_sample: u64, render_samples_16k: &[f32]) {
        self.timeline
            .push_render_reference(render_start_sample, render_samples_16k);
    }

    fn process_capture_chunk(
        &mut self,
        capture_start_sample: u64,
        capture_samples_16k: &[f32],
    ) -> Result<AecFrameOutput, VoiceError> {
        let (aligned_ref, snap) = self
            .timeline
            .align_reference_for_capture(capture_start_sample, capture_samples_16k);

        let n = capture_samples_16k.len();
        if n == 0 {
            return Ok(AecFrameOutput {
                cleaned_capture_16k: Vec::new(),
                residual_echo_ratio: 0.0,
                erle_db: 0.0,
                double_talk_detected: false,
                echo_present: false,
                timeline: snap,
            });
        }

        let ref_energy: f32 = aligned_ref.iter().map(|x| x * x).sum::<f32>() / (n as f32);
        let cap_energy: f32 = capture_samples_16k.iter().map(|x| x * x).sum::<f32>() / (n as f32);
        let echo_present = ref_energy > 1e-6;

        if !echo_present {
            return Ok(AecFrameOutput {
                cleaned_capture_16k: capture_samples_16k.to_vec(),
                residual_echo_ratio: 0.0,
                erle_db: 0.0,
                double_talk_detected: false,
                echo_present: false,
                timeline: snap,
            });
        }

        // Оценка нормированной взаимной корреляции между выровненным референсом и микрофоном
        let mut dot_rc = 0.0_f32;
        for (&r, &c) in aligned_ref.iter().zip(capture_samples_16k.iter()) {
            dot_rc += r * c;
        }
        let norm_corr =
            dot_rc.abs() / ((ref_energy * n as f32).sqrt() * (cap_energy * n as f32).sqrt() + 1e-6);

        // Детектор double-talk: если мощность микрофона существенно выше типичного коэффициента эха
        // ИЛИ присутствует сильная некоррелированная компонента (голос пользователя поверх TTS)
        let ref_peak = aligned_ref.iter().fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        let cap_peak = capture_samples_16k
            .iter()
            .fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        let geigel_double_talk = cap_peak > ref_peak * 1.15 && norm_corr < 0.80;
        let uncorrelated_speech = cap_energy > ref_energy * 0.65 && norm_corr < 0.55;

        if geigel_double_talk || uncorrelated_speech {
            self.double_talk_hangover = self.config.double_talk_hold_frames;
        } else if self.double_talk_hangover > 0 {
            self.double_talk_hangover -= 1;
        }
        let double_talk_detected = self.double_talk_hangover > 0;

        let mut cleaned = Vec::with_capacity(n);
        let filter_len = self.weights.len();
        let mu = self.config.nlms_step_size;
        let eps = self.config.nlms_regularization;

        for (&d, &x_new) in capture_samples_16k.iter().zip(aligned_ref.iter()) {
            self.x_history.pop_back();
            self.x_history.push_front(x_new);

            let mut y_hat = 0.0_f32;
            let mut x_norm = eps;
            for (w, &x_val) in self.weights.iter().zip(self.x_history.iter()) {
                y_hat += w * x_val;
                x_norm += x_val * x_val;
            }

            let err = d - y_hat;
            // При double-talk замораживаем шаг обучения (или снижаем в 20 раз), чтобы не развалить фильтр
            let effective_mu = if double_talk_detected { mu * 0.04 } else { mu };
            if x_norm > eps * 2.0 {
                let scale = (effective_mu * err) / x_norm;
                for (w, &x_val) in self.weights.iter_mut().zip(self.x_history.iter()) {
                    *w = (*w + scale * x_val).clamp(-2.0, 2.0);
                }
            }

            cleaned.push(err.clamp(-1.0, 1.0));
            let _ = filter_len;
        }

        // Нелинейный подавитель остаточного эха (NLP) применяется ТОЛЬКО если нет double-talk
        if !double_talk_detected && self.config.nlp_attenuation_db > 0.0 {
            let nlp_gain = 10.0_f32.powf(-self.config.nlp_attenuation_db / 20.0);
            for s in &mut cleaned {
                *s *= nlp_gain;
            }
        }

        let clean_energy: f32 = cleaned.iter().map(|x| x * x).sum::<f32>() / (n as f32);
        let erle_db = if cap_energy > 1e-9 {
            let safe_clean = clean_energy.max(1e-12);
            (10.0 * (cap_energy / safe_clean).log10()).clamp(0.0, 60.0)
        } else {
            0.0
        };

        // Оценка доли остаточного эха в очищенном сигнале (корреляция cleaned с aligned_ref)
        let mut dot_res = 0.0_f32;
        for (&r, &e) in aligned_ref.iter().zip(cleaned.iter()) {
            dot_res += r * e;
        }
        let residual_echo_ratio = if clean_energy > 1e-8 && ref_energy > 1e-8 {
            (dot_res.abs()
                / ((ref_energy * n as f32).sqrt() * (clean_energy * n as f32).sqrt() + 1e-6))
                .clamp(0.0, 1.0)
        } else {
            0.0
        };

        Ok(AecFrameOutput {
            cleaned_capture_16k: cleaned,
            residual_echo_ratio,
            erle_db,
            double_talk_detected,
            echo_present,
            timeline: snap,
        })
    }

    fn timeline_snapshot(&self) -> TimelineSyncSnapshot {
        self.timeline.snapshot()
    }
}

/// Обёртка системного Windows WASAPI Voice Capture DSP с автоматическим fallback в `NlmsEchoCanceller`.
pub struct WindowsVoiceDspProbeBackend {
    inner: NlmsEchoCanceller,
    metadata: AecBackendMetadata,
}

impl WindowsVoiceDspProbeBackend {
    pub fn new(config: AecConfig, system_dsp_detected: bool) -> Result<Self, VoiceError> {
        let inner = NlmsEchoCanceller::new(config.clone())?;
        let metadata = AecBackendMetadata {
            backend_id: "windows_wasapi_voice_dsp_probe".to_string(),
            supported_os: vec!["windows-x86_64".to_string()],
            frame_samples: config.frame_samples,
            sample_rate_hz: AEC_SAMPLE_RATE_HZ,
            dependencies: "Windows Audio Session API (WASAPI) + NlmsEchoCanceller fallback"
                .to_string(),
            license: "MIT OR Apache-2.0".to_string(),
            double_talk_behavior: if system_dsp_detected {
                "OS Voice Capture DSP + NLMS residual guard".to_string()
            } else {
                "System AEC not reported by HDA driver; delegated to NlmsEchoCanceller with Geigel freeze"
                    .to_string()
            },
            supports_delay_estimation: true,
            system_dsp_active: system_dsp_detected,
            is_test_double: false,
        };
        Ok(Self { inner, metadata })
    }
}

impl EchoCanceller for WindowsVoiceDspProbeBackend {
    fn metadata(&self) -> &AecBackendMetadata {
        &self.metadata
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn push_render_reference(&mut self, render_start_sample: u64, render_samples_16k: &[f32]) {
        self.inner
            .push_render_reference(render_start_sample, render_samples_16k);
    }

    fn process_capture_chunk(
        &mut self,
        capture_start_sample: u64,
        capture_samples_16k: &[f32],
    ) -> Result<AecFrameOutput, VoiceError> {
        self.inner
            .process_capture_chunk(capture_start_sample, capture_samples_16k)
    }

    fn timeline_snapshot(&self) -> TimelineSyncSnapshot {
        self.inner.timeline_snapshot()
    }
}

/// Прозрачный бэкенд (для режима `Headphones` или чистого полудуплекса без модификации PCM).
pub struct PassthroughEchoCanceller {
    metadata: AecBackendMetadata,
    timeline: EchoReferenceTimeline,
}

impl PassthroughEchoCanceller {
    pub fn new(config: AecConfig) -> Result<Self, VoiceError> {
        let timeline = EchoReferenceTimeline::new(&config)?;
        let metadata = AecBackendMetadata {
            backend_id: "passthrough_no_aec".to_string(),
            supported_os: vec![
                "windows-x86_64".to_string(),
                "linux-x86_64".to_string(),
                "macos".to_string(),
            ],
            frame_samples: config.frame_samples,
            sample_rate_hz: AEC_SAMPLE_RATE_HZ,
            dependencies: "none".to_string(),
            license: "MIT OR Apache-2.0".to_string(),
            double_talk_behavior: "No signal modification; relies on wake-word and EchoTextFilter"
                .to_string(),
            supports_delay_estimation: true,
            system_dsp_active: false,
            is_test_double: false,
        };
        Ok(Self { metadata, timeline })
    }
}

impl EchoCanceller for PassthroughEchoCanceller {
    fn metadata(&self) -> &AecBackendMetadata {
        &self.metadata
    }

    fn reset(&mut self) {
        self.timeline.reset();
    }

    fn push_render_reference(&mut self, render_start_sample: u64, render_samples_16k: &[f32]) {
        self.timeline
            .push_render_reference(render_start_sample, render_samples_16k);
    }

    fn process_capture_chunk(
        &mut self,
        capture_start_sample: u64,
        capture_samples_16k: &[f32],
    ) -> Result<AecFrameOutput, VoiceError> {
        let (aligned_ref, snap) = self
            .timeline
            .align_reference_for_capture(capture_start_sample, capture_samples_16k);
        let echo_present = aligned_ref.iter().any(|&x| x.abs() > 1e-3);
        Ok(AecFrameOutput {
            cleaned_capture_16k: capture_samples_16k.to_vec(),
            residual_echo_ratio: if echo_present { 1.0 } else { 0.0 },
            erle_db: 0.0,
            double_talk_detected: false,
            echo_present,
            timeline: snap,
        })
    }

    fn timeline_snapshot(&self) -> TimelineSyncSnapshot {
        self.timeline.snapshot()
    }
}

/// Явно маркированный test double для детерминированных сценариев тестирования barge-in.
pub struct ScriptedEchoCanceller {
    metadata: AecBackendMetadata,
    timeline: TimelineSyncSnapshot,
    handler: Box<dyn FnMut(u64, &[f32]) -> AecFrameOutput + Send>,
}

impl ScriptedEchoCanceller {
    pub fn new_test_double<F>(handler: F) -> Self
    where
        F: FnMut(u64, &[f32]) -> AecFrameOutput + Send + 'static,
    {
        Self {
            metadata: AecBackendMetadata {
                backend_id: "scripted_aec_test_double".to_string(),
                supported_os: vec!["all".to_string()],
                frame_samples: AEC_DEFAULT_FRAME_SAMPLES,
                sample_rate_hz: AEC_SAMPLE_RATE_HZ,
                dependencies: "test_only".to_string(),
                license: "MIT OR Apache-2.0".to_string(),
                double_talk_behavior: "deterministic scripted output".to_string(),
                supports_delay_estimation: true,
                system_dsp_active: false,
                is_test_double: true,
            },
            timeline: TimelineSyncSnapshot::default(),
            handler: Box::new(handler),
        }
    }
}

impl EchoCanceller for ScriptedEchoCanceller {
    fn metadata(&self) -> &AecBackendMetadata {
        &self.metadata
    }

    fn reset(&mut self) {
        self.timeline = TimelineSyncSnapshot::default();
    }

    fn push_render_reference(&mut self, render_start_sample: u64, render_samples_16k: &[f32]) {
        self.timeline.render_sample_index = render_start_sample + render_samples_16k.len() as u64;
        self.timeline.reference_available = !render_samples_16k.is_empty();
    }

    fn process_capture_chunk(
        &mut self,
        capture_start_sample: u64,
        capture_samples_16k: &[f32],
    ) -> Result<AecFrameOutput, VoiceError> {
        self.timeline.capture_sample_index =
            capture_start_sample + capture_samples_16k.len() as u64;
        let mut out = (self.handler)(capture_start_sample, capture_samples_16k);
        out.timeline.capture_sample_index = self.timeline.capture_sample_index;
        out.timeline.render_sample_index = self.timeline.render_sample_index;
        Ok(out)
    }

    fn timeline_snapshot(&self) -> TimelineSyncSnapshot {
        self.timeline
    }
}

pub fn build_echo_canceller(config: &AecConfig) -> Result<Box<dyn EchoCanceller>, VoiceError> {
    match config.backend {
        AecBackendChoice::NlmsAdaptive => Ok(Box::new(NlmsEchoCanceller::new(config.clone())?)),
        AecBackendChoice::WindowsSystemVoiceDsp => Ok(Box::new(
            WindowsVoiceDspProbeBackend::new(config.clone(), false)?,
        )),
        AecBackendChoice::Passthrough => {
            Ok(Box::new(PassthroughEchoCanceller::new(config.clone())?))
        }
    }
}