// src/voice/callback.rs
//! Real-time safe (RT-safe) аудиоколбэк и lock-free SPSC мост на базе `rtrb`.
//!
//! Инварианты п. 2 `7.md`:
//! - Никаких аллокаций памяти (`Vec::new`, `Box::new`, `format!`) внутри callback.
//! - Никакого синхронного логирования (`tracing::info!`, `println!`, `eprintln!`).
//! - Никаких вызовов моделей, мьютексов (`Mutex`, `RwLock`) или блокирующих каналов.
//! - При переполнении очереди callback не ждёт consumer-поток: применяется
//!   `OverflowPolicy::DropNewest` с атомарным учётом потерь (`dropped_samples`, `overrun_events`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rtrb::{Consumer, Producer, RingBuffer};
use serde::{Deserialize, Serialize};

/// Политика поведения RT-callback при переполнении SPSC-очереди (п. 2 `7.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverflowPolicy {
    /// Записать столько целых аудиокадров (кратных `channels`), сколько свободно прямо сейчас,
    /// а не поместившийся хвост текущего callback-буфера отбросить и учёт вести в `dropped_samples`.
    DropNewest,
}

/// Снимок атомарных счётчиков RT-callback для чтения из `audio-dsp` потока и телеметрии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CallbackTelemetrySnapshot {
    pub callback_invocations: u64,
    pub captured_frames: u64,
    pub captured_samples: u64,
    pub dropped_samples: u64,
    pub overrun_events: u64,
    pub sequence_number: u64,
    pub last_callback_timestamp_ns: u64,
    pub stream_errors: u64,
}

/// Атомарные счётчики RT-callback (обновляются без блокировок через `Ordering::Relaxed`/`Release`).
#[derive(Debug, Default)]
pub struct CallbackTelemetry {
    callback_invocations: AtomicU64,
    captured_frames: AtomicU64,
    captured_samples: AtomicU64,
    dropped_samples: AtomicU64,
    overrun_events: AtomicU64,
    sequence_number: AtomicU64,
    last_callback_timestamp_ns: AtomicU64,
    stream_errors: AtomicU64,
}

impl CallbackTelemetry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Фиксирует успешную/частичную обработку callback-пакета (вызывается из RT-потока).
    #[inline]
    pub fn record_callback(
        &self,
        written_samples: usize,
        dropped_samples: usize,
        channels: usize,
        timestamp_ns: u64,
    ) {
        self.callback_invocations.fetch_add(1, Ordering::Relaxed);
        self.sequence_number.fetch_add(1, Ordering::Release);
        if timestamp_ns > 0 {
            self.last_callback_timestamp_ns
                .store(timestamp_ns, Ordering::Release);
        }
        if written_samples > 0 {
            self.captured_samples
                .fetch_add(written_samples as u64, Ordering::Relaxed);
            let ch = channels.max(1);
            self.captured_frames
                .fetch_add((written_samples / ch) as u64, Ordering::Relaxed);
        }
        if dropped_samples > 0 {
            self.dropped_samples
                .fetch_add(dropped_samples as u64, Ordering::Relaxed);
            self.overrun_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Фиксирует ошибку аудиопотока из error-callback `cpal` (без блокировок и аллокаций).
    #[inline]
    pub fn record_stream_error(&self) {
        self.stream_errors.fetch_add(1, Ordering::Release);
    }

    /// Читает согласованный снимок счётчиков в обычном потоке.
    pub fn snapshot(&self) -> CallbackTelemetrySnapshot {
        CallbackTelemetrySnapshot {
            callback_invocations: self.callback_invocations.load(Ordering::Relaxed),
            captured_frames: self.captured_frames.load(Ordering::Relaxed),
            captured_samples: self.captured_samples.load(Ordering::Relaxed),
            dropped_samples: self.dropped_samples.load(Ordering::Relaxed),
            overrun_events: self.overrun_events.load(Ordering::Relaxed),
            sequence_number: self.sequence_number.load(Ordering::Acquire),
            last_callback_timestamp_ns: self.last_callback_timestamp_ns.load(Ordering::Acquire),
            stream_errors: self.stream_errors.load(Ordering::Acquire),
        }
    }
}

/// Производитель аудиоотсчётов для RT-callback (`Send`, без аллокаций).
pub struct SpscAudioProducer {
    producer: Producer<f32>,
    channels: usize,
    policy: OverflowPolicy,
    telemetry: Arc<CallbackTelemetry>,
}

impl SpscAudioProducer {
    #[inline]
    pub fn channels(&self) -> usize {
        self.channels
    }

    #[inline]
    pub fn policy(&self) -> OverflowPolicy {
        self.policy
    }

    #[inline]
    pub fn telemetry(&self) -> &Arc<CallbackTelemetry> {
        &self.telemetry
    }

    #[inline]
    pub fn available_slots(&self) -> usize {
        self.producer.slots()
    }
}

/// Потребитель аудиоотсчётов для выделенного `audio-dsp` потока.
pub struct SpscAudioConsumer {
    consumer: Consumer<f32>,
    channels: usize,
    telemetry: Arc<CallbackTelemetry>,
}

impl SpscAudioConsumer {
    #[inline]
    pub fn channels(&self) -> usize {
        self.channels
    }

    #[inline]
    pub fn telemetry(&self) -> &Arc<CallbackTelemetry> {
        &self.telemetry
    }

    #[inline]
    pub fn available_samples(&self) -> usize {
        self.consumer.slots()
    }

    /// Читает до `out.len()` сэмплов (выровненных по числу каналов) в предварительно
    /// выделенный буфер `out` без аллокаций памяти. Возвращает число прочитанных сэмплов.
    pub fn pop_into_slice(&mut self, out: &mut [f32]) -> usize {
        let ch = self.channels.max(1);
        let available = self.consumer.slots();
        let max_aligned = (available.min(out.len()) / ch) * ch;
        if max_aligned == 0 {
            return 0;
        }

        if let Ok(chunk) = self.consumer.read_chunk(max_aligned) {
            let (first, second) = chunk.as_slices();
            let first_len = first.len();
            out[..first_len].copy_from_slice(first);
            if !second.is_empty() {
                out[first_len..first_len + second.len()].copy_from_slice(second);
            }
            chunk.commit_all();
            max_aligned
        } else {
            0
        }
    }
}

/// Фабрика lock-free SPSC моста между RT-callback и `audio-dsp` потоком.
pub struct SpscAudioBridge;

impl SpscAudioBridge {
    /// Выделяет кольцевой буфер `rtrb` один раз при инициализации потока.
    /// Ёмкость автоматически выравнивается вверх до кратности `channels`.
    pub fn new(
        capacity_samples: usize,
        channels: u16,
        policy: OverflowPolicy,
    ) -> (SpscAudioProducer, SpscAudioConsumer, Arc<CallbackTelemetry>) {
        let ch = usize::from(channels.max(1));
        let aligned_capacity = ((capacity_samples.max(ch * 64) + ch - 1) / ch) * ch;
        let (producer, consumer) = RingBuffer::<f32>::new(aligned_capacity);
        let telemetry = CallbackTelemetry::new();

        (
            SpscAudioProducer {
                producer,
                channels: ch,
                policy,
                telemetry: Arc::clone(&telemetry),
            },
            SpscAudioConsumer {
                consumer,
                channels: ch,
                telemetry: Arc::clone(&telemetry),
            },
            telemetry,
        )
    }
}

/// RT-safe обработка входного буфера `f32` внутри callback `cpal`.
/// Возвращает `(written_samples, dropped_samples)`.
#[inline]
pub fn process_callback_f32(
    producer: &mut SpscAudioProducer,
    input: &[f32],
    timestamp_ns: u64,
) -> (usize, usize) {
    let ch = producer.channels.max(1);
    let aligned_input_len = (input.len() / ch) * ch;
    let unaligned_tail = input.len() - aligned_input_len;

    if aligned_input_len == 0 {
        producer
            .telemetry
            .record_callback(0, unaligned_tail, ch, timestamp_ns);
        return (0, unaligned_tail);
    }

    let free_slots = (producer.producer.slots() / ch) * ch;
    let to_write = match producer.policy {
        OverflowPolicy::DropNewest => aligned_input_len.min(free_slots),
    };
    let dropped = (aligned_input_len - to_write) + unaligned_tail;

    if to_write > 0 {
        if let Ok(chunk) = producer.producer.write_chunk_uninit(to_write) {
            let src = &input[..to_write];
            chunk.fill_from_iter(src.iter().copied());
        } else {
            producer
                .telemetry
                .record_callback(0, input.len(), ch, timestamp_ns);
            return (0, input.len());
        }
    }

    producer
        .telemetry
        .record_callback(to_write, dropped, ch, timestamp_ns);
    (to_write, dropped)
}

/// RT-safe обработка входного буфера `i16` внутри callback `cpal` (конвертация на лету в `[-1.0, 1.0]`).
#[inline]
pub fn process_callback_i16(
    producer: &mut SpscAudioProducer,
    input: &[i16],
    timestamp_ns: u64,
) -> (usize, usize) {
    const SCALE_I16: f32 = 1.0 / 32768.0;
    let ch = producer.channels.max(1);
    let aligned_input_len = (input.len() / ch) * ch;
    let unaligned_tail = input.len() - aligned_input_len;

    if aligned_input_len == 0 {
        producer
            .telemetry
            .record_callback(0, unaligned_tail, ch, timestamp_ns);
        return (0, unaligned_tail);
    }

    let free_slots = (producer.producer.slots() / ch) * ch;
    let to_write = match producer.policy {
        OverflowPolicy::DropNewest => aligned_input_len.min(free_slots),
    };
    let dropped = (aligned_input_len - to_write) + unaligned_tail;

    if to_write > 0 {
        if let Ok(chunk) = producer.producer.write_chunk_uninit(to_write) {
            let src = &input[..to_write];
            chunk.fill_from_iter(src.iter().map(|&s| f32::from(s) * SCALE_I16));
        } else {
            producer
                .telemetry
                .record_callback(0, input.len(), ch, timestamp_ns);
            return (0, input.len());
        }
    }

    producer
        .telemetry
        .record_callback(to_write, dropped, ch, timestamp_ns);
    (to_write, dropped)
}

/// RT-safe обработка входного буфера `u16` внутри callback `cpal` (конвертация на лету в `[-1.0, 1.0]`).
#[inline]
pub fn process_callback_u16(
    producer: &mut SpscAudioProducer,
    input: &[u16],
    timestamp_ns: u64,
) -> (usize, usize) {
    const SCALE_U16: f32 = 1.0 / 32768.0;
    let ch = producer.channels.max(1);
    let aligned_input_len = (input.len() / ch) * ch;
    let unaligned_tail = input.len() - aligned_input_len;

    if aligned_input_len == 0 {
        producer
            .telemetry
            .record_callback(0, unaligned_tail, ch, timestamp_ns);
        return (0, unaligned_tail);
    }

    let free_slots = (producer.producer.slots() / ch) * ch;
    let to_write = match producer.policy {
        OverflowPolicy::DropNewest => aligned_input_len.min(free_slots),
    };
    let dropped = (aligned_input_len - to_write) + unaligned_tail;

    if to_write > 0 {
        if let Ok(chunk) = producer.producer.write_chunk_uninit(to_write) {
            let src = &input[..to_write];
            chunk.fill_from_iter(src.iter().map(|&s| (f32::from(s) - 32768.0) * SCALE_U16));
        } else {
            producer
                .telemetry
                .record_callback(0, input.len(), ch, timestamp_ns);
            return (0, input.len());
        }
    }

    producer
        .telemetry
        .record_callback(to_write, dropped, ch, timestamp_ns);
    (to_write, dropped)
}