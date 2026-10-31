// src/voice/dsp.rs
//! Обработка сигнала в выделенном `audio-dsp` потоке:
//! `capture format (N ch, native Hz) → downmix (1 ch) → stateful resampler (rubato) → 16 кГц mono`
//! с присвоением абсолютного монотонного `sample_index`.

use rubato::{FftFixedIn, Resampler};
use serde::{Deserialize, Serialize};

use crate::voice::callback::SpscAudioConsumer;
use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};

/// Выходной блок 16 кГц mono с точной привязкой к глобальной шкале `sample_index`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDspChunk {
    /// Абсолютный индекс первого отсчёта чанка (в отсчётах 16 кГц со старта потока).
    pub start_sample_index: u64,
    /// Абсолютный индекс конца чанка (`start_sample_index + samples.len() as u64`).
    pub end_sample_index: u64,
    /// Монотонная метка последовательности callback, породившая этот блок.
    pub source_sequence_number: u64,
    /// Отсчёты 16 кГц mono в диапазоне `[-1.0, 1.0]`.
    pub samples: Vec<f32>,
}

impl AudioDspChunk {
    #[inline]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Свёртка многоканального чередующегося (interleaved) аудио в 1 канал (mono).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Downmixer {
    channels: usize,
    inv_channels: f32,
}

impl Downmixer {
    pub fn new(channels: u16) -> Self {
        let ch = usize::from(channels.max(1));
        Self {
            channels: ch,
            inv_channels: 1.0 / (ch as f32),
        }
    }

    #[inline]
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Преобразует чередующиеся сэмплы `interleaved_input` (длина кратна `channels`)
    /// в моно-кадры внутри предварительно выделенного буфера `mono_out`.
    pub fn downmix_into(&self, interleaved_input: &[f32], mono_out: &mut Vec<f32>) {
        mono_out.clear();
        if self.channels == 1 {
            mono_out.extend_from_slice(interleaved_input);
            return;
        }

        let frames = interleaved_input.len() / self.channels;
        if mono_out.capacity() < frames {
            mono_out.reserve(frames - mono_out.capacity());
        }

        for frame in interleaved_input.chunks_exact(self.channels) {
            let mut sum = 0.0f32;
            for &sample in frame {
                sum += sample;
            }
            mono_out.push((sum * self.inv_channels).clamp(-1.0, 1.0));
        }
    }
}

/// Stateful-ресемплер в канонические 16 кГц mono на базе `rubato::FftFixedIn`.
pub struct StatefulResampler16k {
    input_sample_rate: u32,
    output_sample_rate: u32,
    chunk_size_in: usize,
    resampler: Option<FftFixedIn<f32>>,
    pending_mono_in: Vec<f32>,
    input_channel_buf: Vec<Vec<f32>>,
    output_channel_buf: Vec<Vec<f32>>,
}

impl StatefulResampler16k {
    /// Создаёт stateful-ресемплер `input_sample_rate -> 16000 Гц` (либо настраиваемый `target_rate`,
    /// например 8 000 Гц для T-one на этапе 8).
    pub fn new_with_target(
        input_sample_rate: u32,
        target_sample_rate: u32,
        chunk_size_in: usize,
    ) -> Result<Self, VoiceError> {
        if input_sample_rate < 8_000 || target_sample_rate < 8_000 {
            return Err(VoiceError::Resampler(format!(
                "invalid sample rates: in={input_sample_rate}, out={target_sample_rate}"
            )));
        }
        let chunk_in = chunk_size_in.clamp(64, 16_384);

        if input_sample_rate == target_sample_rate {
            return Ok(Self {
                input_sample_rate,
                output_sample_rate: target_sample_rate,
                chunk_size_in: chunk_in,
                resampler: None,
                pending_mono_in: Vec::with_capacity(chunk_in * 2),
                input_channel_buf: Vec::new(),
                output_channel_buf: Vec::new(),
            });
        }

        let mut fft = FftFixedIn::<f32>::new(
            input_sample_rate as usize,
            target_sample_rate as usize,
            chunk_in,
            2,
            1,
        )
        .map_err(|e| VoiceError::Resampler(e.to_string()))?;

        let input_channel_buf = vec![vec![0.0f32; chunk_in]; 1];
        let max_out = fft.output_frames_max();
        let output_channel_buf = vec![vec![0.0f32; max_out]; 1];
        let _ = &mut fft;

        Ok(Self {
            input_sample_rate,
            output_sample_rate: target_sample_rate,
            chunk_size_in: chunk_in,
            resampler: Some(fft),
            pending_mono_in: Vec::with_capacity(chunk_in * 4),
            input_channel_buf,
            output_channel_buf,
        })
    }

    /// Создаёт stateful-ресемплер в канонические 16 000 Гц mono.
    pub fn new(input_sample_rate: u32, chunk_size_in: usize) -> Result<Self, VoiceError> {
        Self::new_with_target(input_sample_rate, INTERNAL_SAMPLE_RATE, chunk_size_in)
    }

    #[inline]
    pub fn input_sample_rate(&self) -> u32 {
        self.input_sample_rate
    }

    #[inline]
    pub fn output_sample_rate(&self) -> u32 {
        self.output_sample_rate
    }

    #[inline]
    pub fn is_passthrough(&self) -> bool {
        self.resampler.is_none()
    }

    /// Сбрасывает накопленный буфер и внутреннее состояние фильтра (например, при смене устройства).
    pub fn reset(&mut self) {
        self.pending_mono_in.clear();
        if let Some(ref mut r) = self.resampler {
            r.reset();
        }
    }

    /// Подаёт новые моно-отсчёты входной частоты и дописывает готовые отсчёты
    /// целевой частоты (16 кГц) в `out_16k` без аллокаций в самом `rubato`.
    pub fn process_mono_into(
        &mut self,
        mono_input: &[f32],
        out_16k: &mut Vec<f32>,
    ) -> Result<usize, VoiceError> {
        let initial_out_len = out_16k.len();

        let Some(ref mut resampler) = self.resampler else {
            out_16k.extend_from_slice(mono_input);
            return Ok(mono_input.len());
        };

        self.pending_mono_in.extend_from_slice(mono_input);

        let mut consumed = 0usize;
        loop {
            let needed = resampler.input_frames_next();
            if self.pending_mono_in.len() - consumed < needed {
                break;
            }

            let slice = &self.pending_mono_in[consumed..consumed + needed];
            if self.input_channel_buf[0].len() != needed {
                self.input_channel_buf[0].resize(needed, 0.0);
            }
            self.input_channel_buf[0].copy_from_slice(slice);
            consumed += needed;

            let (_, produced_frames) = resampler
                .process_into_buffer(&self.input_channel_buf, &mut self.output_channel_buf, None)
                .map_err(|e| VoiceError::Resampler(e.to_string()))?;

            out_16k.extend_from_slice(&self.output_channel_buf[0][..produced_frames]);
        }

        if consumed > 0 {
            self.pending_mono_in.drain(..consumed);
        }

        Ok(out_16k.len() - initial_out_len)
    }
}

/// Конвейер `audio-dsp`: читает из SPSC `rtrb`, делает downmix + `rubato` resample
/// и выдаёт `AudioDspChunk` с монотонным `sample_index` (16 кГц).
pub struct AudioDspProcessor {
    downmixer: Downmixer,
    resampler: StatefulResampler16k,
    interleaved_scratch: Vec<f32>,
    mono_scratch: Vec<f32>,
    resampled_scratch: Vec<f32>,
    next_sample_index: u64,
}

impl AudioDspProcessor {
    pub fn new(
        input_sample_rate: u32,
        input_channels: u16,
        dsp_chunk_frames: usize,
    ) -> Result<Self, VoiceError> {
        let ch = usize::from(input_channels.max(1));
        let frames = dsp_chunk_frames.clamp(64, 16_384);
        let downmixer = Downmixer::new(input_channels);
        let resampler = StatefulResampler16k::new(input_sample_rate, frames)?;

        Ok(Self {
            downmixer,
            resampler,
            interleaved_scratch: vec![0.0f32; frames * ch * 2],
            mono_scratch: Vec::with_capacity(frames * 2),
            resampled_scratch: Vec::with_capacity(frames * 2),
            next_sample_index: 0,
        })
    }

    /// Текущий абсолютный `sample_index` (число выданных отсчётов 16 кГц со старта).
    #[inline]
    pub fn next_sample_index(&self) -> u64 {
        self.next_sample_index
    }

    /// Обрабатывает срез чередующихся входных отсчётов напрямую (удобно для детерминированных тестов).
    pub fn process_interleaved_slice(
        &mut self,
        interleaved: &[f32],
        sequence_number: u64,
    ) -> Result<Option<AudioDspChunk>, VoiceError> {
        if interleaved.is_empty() {
            return Ok(None);
        }

        self.downmixer
            .downmix_into(interleaved, &mut self.mono_scratch);
        self.resampled_scratch.clear();
        let produced = self
            .resampler
            .process_mono_into(&self.mono_scratch, &mut self.resampled_scratch)?;

        if produced == 0 {
            return Ok(None);
        }

        let start = self.next_sample_index;
        let end = start + (produced as u64);
        self.next_sample_index = end;

        Ok(Some(AudioDspChunk {
            start_sample_index: start,
            end_sample_index: end,
            source_sequence_number: sequence_number,
            samples: self.resampled_scratch.clone(),
        }))
    }

    /// Вычитывает накопившиеся сэмплы из `SpscAudioConsumer` и возвращает готовый `AudioDspChunk` 16 кГц.
    pub fn poll_from_consumer(
        &mut self,
        consumer: &mut SpscAudioConsumer,
    ) -> Result<Option<AudioDspChunk>, VoiceError> {
        let read_samples = consumer.pop_into_slice(&mut self.interleaved_scratch);
        if read_samples == 0 {
            return Ok(None);
        }

        let seq = consumer.telemetry().snapshot().sequence_number;
        let raw_slice = &self.interleaved_scratch[..read_samples];
        self.downmixer
            .downmix_into(raw_slice, &mut self.mono_scratch);

        self.resampled_scratch.clear();
        let produced = self
            .resampler
            .process_mono_into(&self.mono_scratch, &mut self.resampled_scratch)?;

        if produced == 0 {
            return Ok(None);
        }

        let start = self.next_sample_index;
        let end = start + (produced as u64);
        self.next_sample_index = end;

        Ok(Some(AudioDspChunk {
            start_sample_index: start,
            end_sample_index: end,
            source_sequence_number: seq,
            samples: self.resampled_scratch.clone(),
        }))
    }

    /// Сбрасывает состояние ресемплера (при переподключении устройства) без сброса монотонного `sample_index`.
    pub fn reset_filter_state(&mut self) {
        self.resampler.reset();
    }
}