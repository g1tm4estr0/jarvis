// src/voice/training.rs
//! Режим Training: реальная запись с микрофона и сохранение калибровочных/обучающих
//! WAV-примеров («Джарвис» и фон) в `data/kws_samples/` с манифестом и проверкой SHA-256
//! (Этап 7B, п. 5 `7.md`).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::core::request::AudioFormat;
use crate::voice::callback::{
    process_callback_f32, process_callback_i16, process_callback_u16, OverflowPolicy,
    SpscAudioBridge,
};
use crate::voice::device::negotiate_input_format;
use crate::voice::dsp::AudioDspProcessor;
use crate::voice::{VoiceError, INTERNAL_CHANNELS, INTERNAL_SAMPLE_RATE};

/// Тип обучающего или калибровочного аудиосэмпла (п. 5 `7.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrainingSampleKind {
    /// Произнесение ключевого слова «Джарвис».
    Wake,
    /// Фоновая речь, ТВ, музыка, тишина, TTS Jarvis или похожие слова (негативный набор).
    Background,
}

impl TrainingSampleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wake => "wake",
            Self::Background => "background",
        }
    }
}

/// Метаданные записанного сэмпла в манифесте (диктор, сессия, дистанция, шум, дата, SHA-256).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrainingSampleMeta {
    pub sample_id: String,
    pub file_name: String,
    pub kind: TrainingSampleKind,
    pub speaker: String,
    pub session_id: String,
    pub distance_cm: u32,
    pub noise_condition: String,
    pub recorded_at: String,
    pub duration_secs: f32,
    pub sample_rate: u32,
    pub sha256: String,
}

/// Конфигурация сохранения тренировочных сэмплов (`[voice.training]` в `config/default.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrainingConfig {
    pub enabled: bool,
    pub output_dir: PathBuf,
    pub manifest_file_name: String,
    pub default_speaker: String,
    pub default_distance_cm: u32,
    pub default_noise: String,
    /// Длительность записи одного одиночного примера «Джарвис» по умолчанию (мс).
    #[serde(default = "default_wake_sample_duration_ms")]
    pub wake_sample_duration_ms: u32,
}

fn default_wake_sample_duration_ms() -> u32 {
    2_000
}

impl Default for TrainingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            output_dir: PathBuf::from("data/kws_samples"),
            manifest_file_name: "manifest.json".to_string(),
            default_speaker: "owner".to_string(),
            default_distance_cm: 50,
            default_noise: "quiet".to_string(),
            wake_sample_duration_ms: default_wake_sample_duration_ms(),
        }
    }
}

impl TrainingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.output_dir.as_os_str().is_empty() {
            return Err("voice.training.output_dir must not be empty".to_string());
        }
        if self.manifest_file_name.trim().is_empty() {
            return Err("voice.training.manifest_file_name must not be empty".to_string());
        }
        if self.default_speaker.trim().is_empty() {
            return Err("voice.training.default_speaker must not be empty".to_string());
        }
        if self.wake_sample_duration_ms < 500 || self.wake_sample_duration_ms > 10_000 {
            return Err(
                "voice.training.wake_sample_duration_ms must be in 500..=10000 ms".to_string(),
            );
        }
        Ok(())
    }
}

/// Манифест коллекции сэмплов `data/kws_samples/manifest.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrainingManifest {
    pub version: u32,
    #[serde(default)]
    pub samples: Vec<TrainingSampleMeta>,
}

impl Default for TrainingManifest {
    fn default() -> Self {
        Self {
            version: 1,
            samples: Vec::new(),
        }
    }
}

impl TrainingManifest {
    pub fn load_from_dir(dir: &Path, manifest_name: &str) -> Result<Self, VoiceError> {
        let manifest_path = dir.join(manifest_name);
        if !manifest_path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&manifest_path).map_err(|e| VoiceError::Training {
            path: manifest_path.display().to_string(),
            reason: e.to_string(),
        })?;
        serde_json::from_str(&raw).map_err(|e| VoiceError::Training {
            path: manifest_path.display().to_string(),
            reason: e.to_string(),
        })
    }

    pub fn save_to_dir(&self, dir: &Path, manifest_name: &str) -> Result<(), VoiceError> {
        fs::create_dir_all(dir).map_err(|e| VoiceError::Training {
            path: dir.display().to_string(),
            reason: e.to_string(),
        })?;
        let manifest_path = dir.join(manifest_name);
        let serialized =
            serde_json::to_string_pretty(self).map_err(|e| VoiceError::Training {
                path: manifest_path.display().to_string(),
                reason: e.to_string(),
            })?;
        let tmp_path = dir.join(format!("{manifest_name}.tmp.{}", Uuid::now_v7().simple()));
        let mut file = File::create(&tmp_path).map_err(|e| VoiceError::Training {
            path: tmp_path.display().to_string(),
            reason: e.to_string(),
        })?;
        file.write_all(serialized.as_bytes())
            .map_err(|e| VoiceError::Training {
                path: tmp_path.display().to_string(),
                reason: e.to_string(),
            })?;
        file.flush().map_err(|e| VoiceError::Training {
            path: tmp_path.display().to_string(),
            reason: e.to_string(),
        })?;
        fs::rename(&tmp_path, &manifest_path).map_err(|e| VoiceError::Training {
            path: manifest_path.display().to_string(),
            reason: e.to_string(),
        })?;
        Ok(())
    }

    pub fn add_sample(&mut self, sample: TrainingSampleMeta) {
        self.samples.retain(|s| s.sample_id != sample.sample_id);
        self.samples.push(sample);
    }
}

/// Сервис записи тренировочных WAV (с реального микрофона или из буфера) и чтения сэмплов.
#[derive(Debug, Clone)]
pub struct TrainingRecorder {
    config: TrainingConfig,
}

impl TrainingRecorder {
    pub fn new(config: TrainingConfig) -> Result<Self, VoiceError> {
        config.validate().map_err(|reason| VoiceError::Training {
            path: "TrainingConfig".to_string(),
            reason,
        })?;
        Ok(Self { config })
    }

    pub fn config(&self) -> &TrainingConfig {
        &self.config
    }

    /// Захватывает реальное аудио с микрофона через тракт этапа 7A
    /// (`negotiate_input_format -> SpscAudioBridge -> AudioDspProcessor -> 16 кГц mono`)
    /// и сохраняет его в `data/kws_samples/` с обновлением манифеста.
    pub fn record_from_microphone(
        &self,
        preferred_device: Option<&str>,
        kind: TrainingSampleKind,
        duration: Duration,
        speaker: Option<&str>,
        distance_cm: Option<u32>,
        noise: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<TrainingSampleMeta, VoiceError> {
        let target_samples = ((duration.as_secs_f64() * f64::from(INTERNAL_SAMPLE_RATE)).round()
            as usize)
            .max(INTERNAL_SAMPLE_RATE as usize / 2);

        let (device, negotiated) = negotiate_input_format(preferred_device)?;
        let ring_cap = (negotiated.sample_rate as usize)
            .saturating_mul(negotiated.channels as usize)
            .saturating_mul(2)
            .max(16_384);
        let (mut producer, mut consumer, telemetry) =
            SpscAudioBridge::new(ring_cap, negotiated.channels, OverflowPolicy::DropNewest);

        let mut dsp = AudioDspProcessor::new(negotiated.sample_rate, negotiated.channels, 1024)?;
        let stream_config = negotiated.to_cpal_stream_config();
        let started_at = Instant::now();
        let err_tel = telemetry.clone();
        let dev_name = negotiated.device_name.clone();

        let err_fn = move |err: cpal::StreamError| {
            let _ = err;
            err_tel.record_stream_error();
        };

        let stream = match negotiated.sample_format {
            AudioFormat::F32 | AudioFormat::F32Le => device
                .build_input_stream(
                    &stream_config,
                    move |data: &[f32], _: &cpal::InputCallbackInfo| {
                        let ts_ns = started_at.elapsed().as_nanos() as u64;
                        let _ = process_callback_f32(&mut producer, data, ts_ns);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| VoiceError::StreamError {
                    device: dev_name.clone(),
                    reason: e.to_string(),
                })?,
            AudioFormat::I16 | AudioFormat::Pcm16Le => device
                .build_input_stream(
                    &stream_config,
                    move |data: &[i16], _: &cpal::InputCallbackInfo| {
                        let ts_ns = started_at.elapsed().as_nanos() as u64;
                        let _ = process_callback_i16(&mut producer, data, ts_ns);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| VoiceError::StreamError {
                    device: dev_name.clone(),
                    reason: e.to_string(),
                })?,
            AudioFormat::U16 => device
                .build_input_stream(
                    &stream_config,
                    move |data: &[u16], _: &cpal::InputCallbackInfo| {
                        let ts_ns = started_at.elapsed().as_nanos() as u64;
                        let _ = process_callback_u16(&mut producer, data, ts_ns);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| VoiceError::StreamError {
                    device: dev_name.clone(),
                    reason: e.to_string(),
                })?,
        };

        stream.play().map_err(|e| VoiceError::StreamError {
            device: negotiated.device_name.clone(),
            reason: e.to_string(),
        })?;

        let mut collected_16k = Vec::with_capacity(target_samples + 2048);
        let hard_deadline = Instant::now() + duration + Duration::from_secs(3);

        while collected_16k.len() < target_samples && Instant::now() < hard_deadline {
            let mut progressed = false;
            while let Some(chunk) = dsp.poll_from_consumer(&mut consumer)? {
                collected_16k.extend_from_slice(&chunk.samples);
                progressed = true;
                if collected_16k.len() >= target_samples {
                    break;
                }
            }
            if !progressed {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        drop(stream);

        if collected_16k.is_empty() {
            return Err(VoiceError::Training {
                path: negotiated.device_name,
                reason: "no audio samples arrived from input device before deadline".to_string(),
            });
        }
        collected_16k.truncate(target_samples);

        self.save_sample(
            kind,
            &collected_16k,
            speaker,
            distance_cm,
            noise,
            session_id,
        )
    }

    /// Сохраняет аудиосэмпл `16 кГц mono f32` в 16-бит PCM WAV и атомарно обновляет манифест.
    pub fn save_sample(
        &self,
        kind: TrainingSampleKind,
        samples_16k: &[f32],
        speaker: Option<&str>,
        distance_cm: Option<u32>,
        noise: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<TrainingSampleMeta, VoiceError> {
        if samples_16k.is_empty() {
            return Err(VoiceError::Training {
                path: self.config.output_dir.display().to_string(),
                reason: "cannot save empty audio sample".to_string(),
            });
        }

        fs::create_dir_all(&self.config.output_dir).map_err(|e| VoiceError::Training {
            path: self.config.output_dir.display().to_string(),
            reason: e.to_string(),
        })?;

        let sample_id = format!("kws_{}_{}", kind.as_str(), Uuid::now_v7().simple());
        let file_name = format!("{sample_id}.wav");
        let wav_path = self.config.output_dir.join(&file_name);

        let spec = WavSpec {
            channels: INTERNAL_CHANNELS as u16,
            sample_rate: INTERNAL_SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };

        let mut writer = WavWriter::create(&wav_path, spec).map_err(|e| VoiceError::Training {
            path: wav_path.display().to_string(),
            reason: e.to_string(),
        })?;

        for &sample in samples_16k {
            let clamped = sample.clamp(-1.0, 1.0);
            let sample_i16 = (clamped * 32767.0).round() as i16;
            writer
                .write_sample(sample_i16)
                .map_err(|e| VoiceError::Training {
                    path: wav_path.display().to_string(),
                    reason: e.to_string(),
                })?;
        }

        writer.finalize().map_err(|e| VoiceError::Training {
            path: wav_path.display().to_string(),
            reason: e.to_string(),
        })?;

        let wav_bytes = fs::read(&wav_path).map_err(|e| VoiceError::Training {
            path: wav_path.display().to_string(),
            reason: e.to_string(),
        })?;
        let mut hasher = Sha256::new();
        hasher.update(&wav_bytes);
        let sha256 = format!("{:x}", hasher.finalize());

        let duration_secs = (samples_16k.len() as f32) / (INTERNAL_SAMPLE_RATE as f32);
        let meta = TrainingSampleMeta {
            sample_id,
            file_name,
            kind,
            speaker: speaker
                .unwrap_or(&self.config.default_speaker)
                .trim()
                .to_string(),
            session_id: session_id.unwrap_or("cli").trim().to_string(),
            distance_cm: distance_cm.unwrap_or(self.config.default_distance_cm),
            noise_condition: noise.unwrap_or(&self.config.default_noise).trim().to_string(),
            recorded_at: jiff::Timestamp::now().to_string(),
            duration_secs,
            sample_rate: INTERNAL_SAMPLE_RATE,
            sha256,
        };

        let mut manifest = TrainingManifest::load_from_dir(
            &self.config.output_dir,
            &self.config.manifest_file_name,
        )?;
        manifest.add_sample(meta.clone());
        manifest.save_to_dir(&self.config.output_dir, &self.config.manifest_file_name)?;

        Ok(meta)
    }

    /// Читает сохранённый WAV-файл из `data/kws_samples/`, проверяет его SHA-256 и формат 16 кГц mono,
    /// и возвращает отсчёты `f32` в диапазоне `[-1.0, 1.0]`.
    pub fn load_sample_wav_16k(&self, meta: &TrainingSampleMeta) -> Result<Vec<f32>, VoiceError> {
        let wav_path = self.config.output_dir.join(&meta.file_name);
        let raw_bytes = fs::read(&wav_path).map_err(|e| VoiceError::Training {
            path: wav_path.display().to_string(),
            reason: e.to_string(),
        })?;

        let mut hasher = Sha256::new();
        hasher.update(&raw_bytes);
        let actual_sha = format!("{:x}", hasher.finalize());
        if actual_sha != meta.sha256.trim().to_ascii_lowercase() {
            return Err(VoiceError::Training {
                path: wav_path.display().to_string(),
                reason: format!(
                    "SHA-256 mismatch: expected {}, got {actual_sha}",
                    meta.sha256
                ),
            });
        }

        let mut reader = WavReader::open(&wav_path).map_err(|e| VoiceError::Training {
            path: wav_path.display().to_string(),
            reason: e.to_string(),
        })?;
        let spec = reader.spec();
        if spec.sample_rate != INTERNAL_SAMPLE_RATE || spec.channels != INTERNAL_CHANNELS as u16 {
            return Err(VoiceError::Training {
                path: wav_path.display().to_string(),
                reason: format!(
                    "expected {} Hz {} ch WAV, got {} Hz {} ch",
                    INTERNAL_SAMPLE_RATE, INTERNAL_CHANNELS, spec.sample_rate, spec.channels
                ),
            });
        }

        let mut out = Vec::with_capacity(reader.len() as usize);
        match spec.sample_format {
            SampleFormat::Int => {
                for s in reader.samples::<i16>() {
                    let v = s.map_err(|e| VoiceError::Training {
                        path: wav_path.display().to_string(),
                        reason: e.to_string(),
                    })?;
                    out.push((v as f32) / 32768.0);
                }
            }
            SampleFormat::Float => {
                for s in reader.samples::<f32>() {
                    let v = s.map_err(|e| VoiceError::Training {
                        path: wav_path.display().to_string(),
                        reason: e.to_string(),
                    })?;
                    out.push(v.clamp(-1.0, 1.0));
                }
            }
        }
        Ok(out)
    }
}