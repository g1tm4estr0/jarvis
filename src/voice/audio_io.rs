// src/voice/audio_io.rs
//! Абстракция источника аудиовхода для голосового конвейера (п. 8 `8.md`):
//! реальное устройство захвата или детерминированный WAV-файл (test double с явной маркировкой)
//! для `jarvis voice replay <файл.wav>` и регрессионных тестов без микрофона.

use std::path::{Path, PathBuf};

use hound::{SampleFormat, WavReader};

use crate::core::request::{AudioFormat, VoiceMeta};
use crate::voice::dsp::{AudioDspChunk, Downmixer, StatefulResampler16k};
use crate::voice::{VoiceError, INTERNAL_CHANNELS, INTERNAL_SAMPLE_RATE, VAD_FRAME_SAMPLES};

/// Вид источника аудиовхода (п. 8 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSourceKind {
    /// Реальное аудиоустройство захвата (`cpal` + `rtrb` + `AudioDspProcessor`).
    RealtimeMicrophone { device_name: String },
    /// Детерминированный WAV-файл (`hound`), явно помеченный как test double / replay source.
    DeterministicWavTestDouble { path: PathBuf },
    /// Детерминированный буфер в памяти (16 кГц mono), явно помеченный как test double.
    InMemorySliceTestDouble { label: String },
}

/// Единый контракт источника аудио 16 кГц mono для голосового конвейера (п. 8 `8.md`).
pub trait AudioInputSource: Send {
    /// Паспорт источника (реальное устройство или test double).
    fn source_kind(&self) -> &AudioSourceKind;

    /// Явная проверка, является ли источник тестовым дублёром / replay-источником.
    fn is_test_double(&self) -> bool;

    /// Метаданные исходного аудиопотока для `InboundMessage.voice` (`VoiceMeta`).
    fn voice_meta(&self) -> VoiceMeta;

    /// Вычитывает следующий блок `16 кГц mono` с монотонным `sample_index`.
    /// Возвращает `Ok(None)`, когда детерминированный файл/буфер исчерпан.
    fn next_16k_chunk(&mut self) -> Result<Option<AudioDspChunk>, VoiceError>;

    /// Сбрасывает источник в начало (для повторных прогонов в тестах).
    fn reset(&mut self) -> Result<(), VoiceError>;
}

/// Источник аудио из WAV-файла (`hound`) с автоматическим downmix и stateful-ресемплингом в 16 кГц mono.
/// Явно помечен как `DeterministicWavTestDouble` (`is_test_double() == true`).
pub struct WavFileInputSource {
    kind: AudioSourceKind,
    meta: VoiceMeta,
    samples_16k: Vec<f32>,
    chunk_samples: usize,
    cursor: usize,
    sequence_number: u64,
}

impl WavFileInputSource {
    /// Открывает WAV-файл, проверяет заголовок, сводит каналы в моно и приводит к 16 кГц (`StatefulResampler16k` + `flush_into`).
    pub fn open_test_double(
        path: impl AsRef<Path>,
        chunk_samples_16k: usize,
    ) -> Result<Self, VoiceError> {
        let path_ref = path.as_ref();
        let display_path = path_ref.display().to_string();
        let mut reader = WavReader::open(path_ref).map_err(|e| VoiceError::AudioSource {
            path: display_path.clone(),
            reason: format!("hound open failed: {e}"),
        })?;

        let spec = reader.spec();
        if spec.channels == 0 {
            return Err(VoiceError::AudioSource {
                path: display_path,
                reason: "WAV file has 0 channels".into(),
            });
        }
        if spec.sample_rate < 8_000 {
            return Err(VoiceError::AudioSource {
                path: display_path,
                reason: format!(
                    "WAV sample_rate={} Hz is below minimum supported 8000 Hz",
                    spec.sample_rate
                ),
            });
        }

        let interleaved_f32: Vec<f32> = match spec.sample_format {
            SampleFormat::Float => reader
                .samples::<f32>()
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|e| VoiceError::AudioSource {
                    path: display_path.clone(),
                    reason: format!("WAV float decode error: {e}"),
                })?,
            SampleFormat::Int => {
                let bits = spec.bits_per_sample.clamp(8, 32);
                let scale = ((1i64 << (bits - 1)) as f32).max(1.0);
                reader
                    .samples::<i32>()
                    .map(|res| res.map(|v| (v as f32 / scale).clamp(-1.0, 1.0)))
                    .collect::<Result<Vec<f32>, _>>()
                    .map_err(|e| VoiceError::AudioSource {
                        path: display_path.clone(),
                        reason: format!("WAV int decode error: {e}"),
                    })?
            }
        };

        let downmixer = Downmixer::new(spec.channels);
        let mut mono_native = Vec::new();
        downmixer.downmix_into(&interleaved_f32, &mut mono_native);

        let mut samples_16k = Vec::new();
        if spec.sample_rate == INTERNAL_SAMPLE_RATE {
            samples_16k = mono_native;
        } else {
            let mut resampler = StatefulResampler16k::new(spec.sample_rate, 1024)?;
            resampler.process_mono_into(&mono_native, &mut samples_16k)?;
            resampler.flush_into(&mut samples_16k)?;
        }

        let audio_format = match (spec.sample_format, spec.bits_per_sample) {
            (SampleFormat::Float, _) => AudioFormat::F32Le,
            (SampleFormat::Int, 16) => AudioFormat::Pcm16Le,
            _ => AudioFormat::F32Le,
        };

        let meta = VoiceMeta {
            sample_rate: spec.sample_rate,
            channels: spec.channels.min(u16::from(u8::MAX)) as u8,
            device_name: Some(format!("wav_replay:{}", path_ref.display())),
            format: audio_format,
        };

        Ok(Self {
            kind: AudioSourceKind::DeterministicWavTestDouble {
                path: path_ref.to_path_buf(),
            },
            meta,
            samples_16k,
            chunk_samples: chunk_samples_16k.max(64),
            cursor: 0,
            sequence_number: 0,
        })
    }

    /// Общее число отсчётов @ 16 кГц mono в загруженном WAV-файле.
    pub fn total_samples_16k(&self) -> usize {
        self.samples_16k.len()
    }

    /// Длительность загруженного файла в секундах.
    pub fn duration_secs(&self) -> f32 {
        (self.samples_16k.len() as f32) / (INTERNAL_SAMPLE_RATE as f32)
    }
}

impl AudioInputSource for WavFileInputSource {
    fn source_kind(&self) -> &AudioSourceKind {
        &self.kind
    }

    fn is_test_double(&self) -> bool {
        true
    }

    fn voice_meta(&self) -> VoiceMeta {
        self.meta.clone()
    }

    fn next_16k_chunk(&mut self) -> Result<Option<AudioDspChunk>, VoiceError> {
        if self.cursor >= self.samples_16k.len() {
            return Ok(None);
        }
        let end = (self.cursor + self.chunk_samples).min(self.samples_16k.len());
        let slice = &self.samples_16k[self.cursor..end];
        let start_idx = self.cursor as u64;
        let end_idx = end as u64;
        self.cursor = end;
        self.sequence_number = self.sequence_number.saturating_add(1);

        Ok(Some(AudioDspChunk {
            start_sample_index: start_idx,
            end_sample_index: end_idx,
            source_sequence_number: self.sequence_number,
            samples: slice.to_vec(),
        }))
    }

    fn reset(&mut self) -> Result<(), VoiceError> {
        self.cursor = 0;
        self.sequence_number = 0;
        Ok(())
    }
}

/// Детерминированный источник аудио из буфера 16 кГц mono в памяти (явный test double).
pub struct InMemoryAudioInputSource {
    kind: AudioSourceKind,
    meta: VoiceMeta,
    samples_16k: Vec<f32>,
    chunk_samples: usize,
    cursor: usize,
    sequence_number: u64,
}

impl InMemoryAudioInputSource {
    pub fn new_test_double(
        label: impl Into<String>,
        samples_16k: Vec<f32>,
        chunk_samples_16k: usize,
    ) -> Self {
        let lbl = label.into();
        let meta = VoiceMeta {
            sample_rate: INTERNAL_SAMPLE_RATE,
            channels: INTERNAL_CHANNELS,
            device_name: Some(format!("memory_test_double:{lbl}")),
            format: AudioFormat::F32Le,
        };
        Self {
            kind: AudioSourceKind::InMemorySliceTestDouble { label: lbl },
            meta,
            samples_16k,
            chunk_samples: chunk_samples_16k.max(64),
            cursor: 0,
            sequence_number: 0,
        }
    }

    pub fn with_default_vad_frame(label: impl Into<String>, samples_16k: Vec<f32>) -> Self {
        Self::new_test_double(label, samples_16k, VAD_FRAME_SAMPLES)
    }

    pub fn total_samples_16k(&self) -> usize {
        self.samples_16k.len()
    }
}

impl AudioInputSource for InMemoryAudioInputSource {
    fn source_kind(&self) -> &AudioSourceKind {
        &self.kind
    }

    fn is_test_double(&self) -> bool {
        true
    }

    fn voice_meta(&self) -> VoiceMeta {
        self.meta.clone()
    }

    fn next_16k_chunk(&mut self) -> Result<Option<AudioDspChunk>, VoiceError> {
        if self.cursor >= self.samples_16k.len() {
            return Ok(None);
        }
        let end = (self.cursor + self.chunk_samples).min(self.samples_16k.len());
        let slice = &self.samples_16k[self.cursor..end];
        let start_idx = self.cursor as u64;
        let end_idx = end as u64;
        self.cursor = end;
        self.sequence_number = self.sequence_number.saturating_add(1);

        Ok(Some(AudioDspChunk {
            start_sample_index: start_idx,
            end_sample_index: end_idx,
            source_sequence_number: self.sequence_number,
            samples: slice.to_vec(),
        }))
    }

    fn reset(&mut self) -> Result<(), VoiceError> {
        self.cursor = 0;
        self.sequence_number = 0;
        Ok(())
    }
}