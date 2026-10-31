// src/voice/vad.rs
//! Детекция голосовой активности (`voice::Vad`, Ядро §6):
//! - `SherpaSileroVad` (feature `voice`) — на базе `sherpa_onnx::VoiceActivityDetector` (`silero_vad.onnx`);
//! - `EnergyGateVad` — явно помеченный детерминированный test double для прогона тестов
//!   аудиотракта без внешних `.onnx` весов;
//! - `VoiceStateTracker` — реактивные переходы `VoiceState::Standby ↔ VoiceState::SpeechDetected`.

use serde::{Deserialize, Serialize};

use crate::core::events::{UiEvent, VoiceState};
#[cfg(feature = "voice")]
use crate::voice::{ModelsManifest, INTERNAL_SAMPLE_RATE};
use crate::voice::{VoiceError, VAD_FRAME_SAMPLES};

/// Ключ модели Silero VAD в `models/manifest.toml`.
pub const MANIFEST_KEY_SILERO_VAD: &str = "silero_vad";

/// Конфигурация Silero VAD (`[voice.vad]` в `config/default.toml`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SileroVadConfig {
    /// Ключ артефакта в `models/manifest.toml` (по умолчанию `"silero_vad"`).
    pub model_manifest_key: String,
    /// Порог срабатывания VAD `(0.0..1.0)`, по умолчанию `0.5`.
    pub threshold: f32,
    /// Минимальная длительность тишины для закрытия сегмента речи (в секундах).
    pub min_silence_duration_secs: f32,
    /// Минимальная длительность речи для подтверждения начала сегмента (в секундах).
    pub min_speech_duration_secs: f32,
    /// Максимальная длительность одного непрерывного сегмента речи (в секундах).
    pub max_speech_duration_secs: f32,
    /// Размер окна фрейма в отсчётах при 16 кГц (для Silero VAD v4/v5 равен `512`).
    pub window_size_samples: usize,
    /// Размер внутреннего буфера `VoiceActivityDetector` (в секундах).
    pub buffer_size_secs: f32,
    /// Число потоков CPU для ONNX-инференса VAD (по Ядру §4 — `1`).
    pub num_threads: u8,
}

impl Default for SileroVadConfig {
    fn default() -> Self {
        Self {
            model_manifest_key: MANIFEST_KEY_SILERO_VAD.to_string(),
            threshold: 0.5,
            min_silence_duration_secs: 0.25,
            min_speech_duration_secs: 0.15,
            max_speech_duration_secs: 15.0,
            window_size_samples: VAD_FRAME_SAMPLES,
            buffer_size_secs: 30.0,
            num_threads: 1,
        }
    }
}

impl Eq for SileroVadConfig {}

impl SileroVadConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.model_manifest_key.trim().is_empty() {
            return Err("voice.vad.model_manifest_key must not be empty".to_string());
        }
        if !(0.01..=0.99).contains(&self.threshold) {
            return Err("voice.vad.threshold must be in 0.01..=0.99".to_string());
        }
        if self.min_silence_duration_secs <= 0.0 || self.min_silence_duration_secs > 10.0 {
            return Err("voice.vad.min_silence_duration_secs must be in (0.0, 10.0]".to_string());
        }
        if self.min_speech_duration_secs <= 0.0 || self.min_speech_duration_secs > 5.0 {
            return Err("voice.vad.min_speech_duration_secs must be in (0.0, 5.0]".to_string());
        }
        if self.max_speech_duration_secs < 1.0 || self.max_speech_duration_secs > 120.0 {
            return Err("voice.vad.max_speech_duration_secs must be in [1.0, 120.0]".to_string());
        }
        if self.window_size_samples != VAD_FRAME_SAMPLES {
            return Err(format!(
                "voice.vad.window_size_samples must be {VAD_FRAME_SAMPLES} for 16 kHz Silero VAD"
            ));
        }
        if self.buffer_size_secs < 2.0 || self.buffer_size_secs > 300.0 {
            return Err("voice.vad.buffer_size_secs must be in [2.0, 300.0]".to_string());
        }
        if self.num_threads == 0 || self.num_threads > 4 {
            return Err("voice.vad.num_threads must be in 1..=4".to_string());
        }
        Ok(())
    }
}

/// Событие детектора голосовой активности (`voice::Vad`, Ядро §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VadEvent {
    /// Тишина / фоновый шум ниже порога речи.
    Silence { frame_end_sample: u64 },
    /// Начало речевого сегмента.
    SpeechStart {
        speech_start_sample: u64,
        frame_end_sample: u64,
    },
    /// Продолжение активного речевого сегмента.
    SpeechContinue {
        speech_start_sample: u64,
        frame_end_sample: u64,
    },
    /// Завершение речевого сегмента после `min_silence_duration`.
    SpeechEnd {
        speech_start_sample: u64,
        speech_end_sample: u64,
    },
}

impl VadEvent {
    /// Возвращает `true`, если в данный момент речь активна (`SpeechStart` или `SpeechContinue`).
    #[inline]
    pub fn is_speech_active(&self) -> bool {
        matches!(
            self,
            VadEvent::SpeechStart { .. } | VadEvent::SpeechContinue { .. }
        )
    }
}

/// Канонический трейт `voice::Vad` (Ядро §6: `accept(frame16k) -> VadEvent`).
pub trait Vad: Send {
    /// Принимает фрейм 16 кГц mono (обычно 512 отсчётов = 32 мс) с его начальным `sample_index`
    /// и возвращает событие `VadEvent`.
    fn accept(
        &mut self,
        frame_16k: &[f32],
        frame_start_sample: u64,
    ) -> Result<VadEvent, VoiceError>;

    /// Сбрасывает внутреннее состояние VAD.
    fn reset(&mut self);

    /// Признак того, находится ли детектор сейчас в фазе активной речи.
    fn is_in_speech(&self) -> bool;
}

/// Production-реализация Silero VAD через `sherpa-onnx` (доступна при `--features voice`).
#[cfg(feature = "voice")]
pub struct SherpaSileroVad {
    detector: sherpa_onnx::VoiceActivityDetector,
    window_size: usize,
    pending_samples: Vec<f32>,
    pending_start_sample: u64,
    in_speech: bool,
    active_speech_start_sample: u64,
}

#[cfg(feature = "voice")]
impl SherpaSileroVad {
    /// Загружает модель `silero_vad.onnx` после обязательной проверки SHA-256 по `models/manifest.toml`.
    pub fn from_manifest(
        config: &SileroVadConfig,
        manifest: &ModelsManifest,
    ) -> Result<Self, VoiceError> {
        let model_path = manifest.verify_model(&config.model_manifest_key)?;
        let model_path_str = model_path.to_str().ok_or_else(|| {
            VoiceError::Vad("silero_vad model path contains non-UTF8 characters".to_string())
        })?;

        let mut vad_cfg = sherpa_onnx::VadModelConfig::default();
        vad_cfg.silero_vad = sherpa_onnx::SileroVadModelConfig {
            model: Some(model_path_str.to_string()),
            threshold: config.threshold,
            min_silence_duration: config.min_silence_duration_secs,
            min_speech_duration: config.min_speech_duration_secs,
            max_speech_duration: config.max_speech_duration_secs,
            window_size: config.window_size_samples as i32,
        };
        vad_cfg.sample_rate = INTERNAL_SAMPLE_RATE as i32;
        vad_cfg.num_threads = i32::from(config.num_threads);
        vad_cfg.provider = Some("cpu".to_string());
        vad_cfg.debug = false;

        let detector =
            sherpa_onnx::VoiceActivityDetector::create(&vad_cfg, config.buffer_size_secs)
                .ok_or_else(|| {
                    VoiceError::Vad(format!(
                        "sherpa_onnx::VoiceActivityDetector::create failed for '{model_path_str}'"
                    ))
                })?;

        Ok(Self {
            detector,
            window_size: config.window_size_samples,
            pending_samples: Vec::with_capacity(config.window_size_samples * 2),
            pending_start_sample: 0,
            in_speech: false,
            active_speech_start_sample: 0,
        })
    }
}

#[cfg(feature = "voice")]
impl Vad for SherpaSileroVad {
    fn accept(
        &mut self,
        frame_16k: &[f32],
        frame_start_sample: u64,
    ) -> Result<VadEvent, VoiceError> {
        if frame_16k.is_empty() {
            return Err(VoiceError::Vad("VAD frame must not be empty".to_string()));
        }

        if self.pending_samples.is_empty() {
            self.pending_start_sample = frame_start_sample;
        }
        self.pending_samples.extend_from_slice(frame_16k);

        let frame_end_sample = frame_start_sample + (frame_16k.len() as u64);
        let mut last_event = if self.in_speech {
            VadEvent::SpeechContinue {
                speech_start_sample: self.active_speech_start_sample,
                frame_end_sample,
            }
        } else {
            VadEvent::Silence { frame_end_sample }
        };

        let mut offset = 0usize;
        while offset + self.window_size <= self.pending_samples.len() {
            let win_start_sample = self.pending_start_sample + (offset as u64);
            let win_end_sample = win_start_sample + (self.window_size as u64);
            let window = &self.pending_samples[offset..offset + self.window_size];
            self.detector.accept_waveform(window);
            offset += self.window_size;

            if !self.detector.is_empty() {
                while let Some(seg) = self.detector.front() {
                    let seg_start = (seg.start().max(0) as u64).max(self.active_speech_start_sample);
                    let seg_len = seg.samples().len() as u64;
                    let seg_end = (seg_start + seg_len).max(win_end_sample);
                    self.detector.pop();
                    self.in_speech = false;
                    last_event = VadEvent::SpeechEnd {
                        speech_start_sample: if self.active_speech_start_sample > 0 {
                            self.active_speech_start_sample
                        } else {
                            seg_start
                        },
                        speech_end_sample: seg_end,
                    };
                }
            } else if self.detector.detected() {
                if !self.in_speech {
                    self.in_speech = true;
                    self.active_speech_start_sample = win_start_sample;
                    last_event = VadEvent::SpeechStart {
                        speech_start_sample: win_start_sample,
                        frame_end_sample: win_end_sample,
                    };
                } else {
                    last_event = VadEvent::SpeechContinue {
                        speech_start_sample: self.active_speech_start_sample,
                        frame_end_sample: win_end_sample,
                    };
                }
            } else if self.in_speech {
                self.in_speech = false;
                last_event = VadEvent::SpeechEnd {
                    speech_start_sample: self.active_speech_start_sample,
                    speech_end_sample: win_end_sample,
                };
            } else {
                last_event = VadEvent::Silence {
                    frame_end_sample: win_end_sample,
                };
            }
        }

        if offset > 0 {
            self.pending_samples.drain(..offset);
            self.pending_start_sample += offset as u64;
        }

        Ok(last_event)
    }

    fn reset(&mut self) {
        self.detector.reset();
        self.pending_samples.clear();
        self.in_speech = false;
        self.active_speech_start_sample = 0;
    }

    fn is_in_speech(&self) -> bool {
        self.in_speech
    }
}

/// ЯВНАЯ ЗАГЛУШКА ДЛЯ ТЕСТОВ (Test Double, Ядро §2 п. 8):
/// Детерминированный энергетический VAD с гистерезисом по числу фреймов речи и тишины.
/// Используется в автоматических тестах аудиотракта (`cargo test` без внешних `.onnx`-файлов).
#[derive(Debug, Clone)]
pub struct EnergyGateVad {
    rms_threshold: f32,
    min_speech_frames: u32,
    min_silence_frames: u32,
    consecutive_speech_frames: u32,
    consecutive_silence_frames: u32,
    in_speech: bool,
    candidate_start_sample: u64,
    active_speech_start_sample: u64,
}

impl EnergyGateVad {
    /// Создаёт тестовый VAD:
    /// - `rms_threshold` — порог среднеквадратичной амплитуды фрейма;
    /// - `min_speech_frames` — сколько подряд громких фреймов нужно для `SpeechStart`;
    /// - `min_silence_frames` — сколько подряд тихих фреймов нужно для `SpeechEnd`.
    pub fn new_test_double(
        rms_threshold: f32,
        min_speech_frames: u32,
        min_silence_frames: u32,
    ) -> Self {
        Self {
            rms_threshold: rms_threshold.clamp(0.0001, 0.99),
            min_speech_frames: min_speech_frames.max(1),
            min_silence_frames: min_silence_frames.max(1),
            consecutive_speech_frames: 0,
            consecutive_silence_frames: 0,
            in_speech: false,
            candidate_start_sample: 0,
            active_speech_start_sample: 0,
        }
    }

    /// Вычисляет RMS-энергию фрейма.
    #[inline]
    pub fn compute_rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum_sq: f32 = samples.iter().map(|&x| x * x).sum();
        (sum_sq / (samples.len() as f32)).sqrt()
    }
}

impl Vad for EnergyGateVad {
    fn accept(
        &mut self,
        frame_16k: &[f32],
        frame_start_sample: u64,
    ) -> Result<VadEvent, VoiceError> {
        if frame_16k.is_empty() {
            return Err(VoiceError::Vad("VAD frame must not be empty".to_string()));
        }

        let frame_end_sample = frame_start_sample + (frame_16k.len() as u64);
        let rms = Self::compute_rms(frame_16k);
        let is_loud = rms >= self.rms_threshold;

        if !self.in_speech {
            if is_loud {
                if self.consecutive_speech_frames == 0 {
                    self.candidate_start_sample = frame_start_sample;
                }
                self.consecutive_speech_frames += 1;
                if self.consecutive_speech_frames >= self.min_speech_frames {
                    self.in_speech = true;
                    self.active_speech_start_sample = self.candidate_start_sample;
                    self.consecutive_silence_frames = 0;
                    return Ok(VadEvent::SpeechStart {
                        speech_start_sample: self.active_speech_start_sample,
                        frame_end_sample,
                    });
                }
            } else {
                self.consecutive_speech_frames = 0;
            }
            Ok(VadEvent::Silence { frame_end_sample })
        } else if is_loud {
            self.consecutive_silence_frames = 0;
            Ok(VadEvent::SpeechContinue {
                speech_start_sample: self.active_speech_start_sample,
                frame_end_sample,
            })
        } else {
            self.consecutive_silence_frames += 1;
            if self.consecutive_silence_frames >= self.min_silence_frames {
                self.in_speech = false;
                self.consecutive_speech_frames = 0;
                self.consecutive_silence_frames = 0;
                Ok(VadEvent::SpeechEnd {
                    speech_start_sample: self.active_speech_start_sample,
                    speech_end_sample: frame_end_sample,
                })
            } else {
                Ok(VadEvent::SpeechContinue {
                    speech_start_sample: self.active_speech_start_sample,
                    frame_end_sample,
                })
            }
        }
    }

    fn reset(&mut self) {
        self.consecutive_speech_frames = 0;
        self.consecutive_silence_frames = 0;
        self.in_speech = false;
        self.candidate_start_sample = 0;
        self.active_speech_start_sample = 0;
    }

    fn is_in_speech(&self) -> bool {
        self.in_speech
    }
}

/// Трекер переходов `VoiceState` на основе событий VAD и состояния аудиоустройства.
/// Генерирует `UiEvent::VoiceState` только при фактической смене состояния.
#[derive(Debug, Clone)]
pub struct VoiceStateTracker {
    state: VoiceState,
}

impl VoiceStateTracker {
    pub fn new(initial: VoiceState) -> Self {
        Self { state: initial }
    }

    #[inline]
    pub fn state(&self) -> VoiceState {
        self.state
    }

    /// Обновляет состояние по событию `VadEvent` (только в режимах `Standby` / `SpeechDetected`,
    /// не перебивая `Speaking`, `Thinking`, `CapturingQuery` или `Training`).
    pub fn on_vad_event(&mut self, event: &VadEvent) -> Option<UiEvent> {
        let next = match (self.state, event) {
            (VoiceState::Standby, VadEvent::SpeechStart { .. } | VadEvent::SpeechContinue { .. }) => {
                Some(VoiceState::SpeechDetected)
            }
            (VoiceState::SpeechDetected, VadEvent::SpeechEnd { .. } | VadEvent::Silence { .. }) => {
                Some(VoiceState::Standby)
            }
            _ => None,
        }?;

        self.state = next;
        Some(UiEvent::VoiceState {
            state: next,
            at: jiff::Timestamp::now(),
        })
    }

    /// Принудительный переход в новое состояние (например, `DeviceError` или возврат в `Standby`).
    pub fn transition_to(&mut self, next: VoiceState) -> Option<UiEvent> {
        if self.state == next {
            return None;
        }
        self.state = next;
        Some(UiEvent::VoiceState {
            state: next,
            at: jiff::Timestamp::now(),
        })
    }
}