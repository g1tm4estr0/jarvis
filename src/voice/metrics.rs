// src/voice/metrics.rs
//! Метрики производительности, реальный прогон корпуса WAV через `WakePipeline`
//! и отчёт качества KWS (FAR/час, FRR, латентность, CPU/RAM; Этап 7B, п. 7 `7.md`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::telemetry::metrics::sample_current_process_rss_bytes;
use crate::voice::history::AudioHistory;
use crate::voice::vad::Vad;
use crate::voice::wake::{WakeMode, WakePipeline, WakePipelineStepOutcome};
use crate::voice::{
     DEFAULT_HISTORY_DURATION_SECS, DEFAULT_PRE_ROLL_MS, INTERNAL_SAMPLE_RATE, VAD_FRAME_SAMPLES,
    VoiceError,
};

/// Минимальная рекомендуемая длительность негативного теста для оценки FAR (1 час).
pub const MIN_RECOMMENDED_NEGATIVE_HOURS: f64 = 1.0;

/// Сводка перцентилей задержки обнаружения wake-слова (мс).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatencySummaryMs {
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

/// Атомарные счётчики работы wake-конвейера (п. 7 `7.md`).
#[derive(Debug, Default)]
pub struct WakeRuntimeMetrics {
    duty_cycle_throttled_count: AtomicU64,
    rejected_pre_wake_count: AtomicU64,
    echo_rejected_count: AtomicU64,
    cooldown_suppressed_count: AtomicU64,
    audio_overruns: AtomicU64,
    asr_seconds_per_minute_bits: AtomicU64,
}

impl WakeRuntimeMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn inc_duty_cycle_throttled(&self) {
        self.duty_cycle_throttled_count
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_rejected_pre_wake(&self) {
        self.rejected_pre_wake_count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_echo_rejected(&self) {
        self.echo_rejected_count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_cooldown_suppressed(&self) {
        self.cooldown_suppressed_count
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_audio_overruns(&self) {
        self.audio_overruns.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_asr_seconds_per_minute(&self, seconds: f64) {
        self.asr_seconds_per_minute_bits
            .store(seconds.to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> WakeRuntimeMetricsSnapshot {
        WakeRuntimeMetricsSnapshot {
            duty_cycle_throttled_count: self.duty_cycle_throttled_count.load(Ordering::Relaxed),
            rejected_pre_wake_count: self.rejected_pre_wake_count.load(Ordering::Relaxed),
            echo_rejected_count: self.echo_rejected_count.load(Ordering::Relaxed),
            cooldown_suppressed_count: self.cooldown_suppressed_count.load(Ordering::Relaxed),
            audio_overruns: self.audio_overruns.load(Ordering::Relaxed),
            asr_seconds_per_minute: f64::from_bits(
                self.asr_seconds_per_minute_bits.load(Ordering::Relaxed),
            ),
        }
    }
}

/// Снимок runtime-метрик wake-конвейера.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WakeRuntimeMetricsSnapshot {
    pub duty_cycle_throttled_count: u64,
    pub rejected_pre_wake_count: u64,
    pub echo_rejected_count: u64,
    pub cooldown_suppressed_count: u64,
    pub audio_overruns: u64,
    pub asr_seconds_per_minute: f64,
}

/// Один аудиопример (позитивный с ожидаемым концом wake-слова или негативный фон) для прогона оценки.
#[derive(Debug, Clone, PartialEq)]
pub enum WakeEvaluationCase {
    Positive {
        name: String,
        samples_16k: Vec<f32>,
        expected_wake_end_sample_offset: u64,
    },
    Negative {
        name: String,
        samples_16k: Vec<f32>,
    },
}

/// Итоговый отчёт качества KWS (FAR/час, FRR, задержка, CPU/RAM) для включённого режима (п. 7 `7.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeQualityReport {
    pub mode: WakeMode,
    pub is_calibrated_probability: bool,
    pub positive_trials_count: usize,
    pub false_rejections_count: usize,
    pub false_rejection_rate: f64,
    pub negative_audio_duration_secs: f64,
    pub false_activations_count: usize,
    pub false_activations_per_hour: f64,
    pub short_negative_test_warning: Option<String>,
    pub latency_ms: LatencySummaryMs,
    pub cpu_processing_time_ms: f64,
    pub peak_ram_delta_bytes: u64,
    pub audio_overruns: u64,
    pub asr_seconds_per_minute: f64,
}

impl WakeQualityReport {
    /// Реально прогоняет набор позитивных и негативных аудиозаписей через `WakePipeline`
    /// фреймами по `VAD_FRAME_SAMPLES` (512 отсчётов @ 16 кГц) и измеряет FAR/FRR/latency/CPU/RAM.
    pub fn evaluate_cases<V: Vad>(
        pipeline: &mut WakePipeline,
        vad: &mut V,
        cases: &[WakeEvaluationCase],
        is_calibrated_probability: bool,
    ) -> Result<Self, VoiceError> {
        let mut history =
            AudioHistory::from_durations(DEFAULT_HISTORY_DURATION_SECS, DEFAULT_PRE_ROLL_MS)?;
        let rss_before = sample_current_process_rss_bytes().unwrap_or(0);
        let mut peak_rss = rss_before;
        let start_cpu = Instant::now();

        let mut positive_trials_count = 0usize;
        let mut false_rejections_count = 0usize;
        let mut negative_samples_total = 0u64;
        let mut false_activations_count = 0usize;
        let mut latencies_ms = Vec::new();
        let mut ui_events = Vec::new();

        // Пауза тишины между испытаниями (2.5 с > cooldown_after_wake_ms), чтобы сбросить кулдаун
        let cooldown_pad = vec![0.0f32; (INTERNAL_SAMPLE_RATE as usize) * 3];

        for case in cases {
            vad.reset();
            match case {
                WakeEvaluationCase::Positive {
                    samples_16k,
                    expected_wake_end_sample_offset,
                    ..
                } => {
                    positive_trials_count += 1;
                    let case_base_sample = history.latest_sample_index();
                    let expected_wake_end =
                        case_base_sample + (*expected_wake_end_sample_offset);
                    let mut detected_at_sample: Option<u64> = None;

                    for frame in samples_16k.chunks(VAD_FRAME_SAMPLES) {
                        let (start_idx, end_idx) = history.push_samples(frame, None)?;
                        let outcome = pipeline.process_16k_chunk(
                            frame,
                            start_idx,
                            &mut history,
                            vad,
                            &mut ui_events,
                        )?;
                        if matches!(
                            outcome,
                            WakePipelineStepOutcome::WakeConfirmed(_)
                                | WakePipelineStepOutcome::QueryCaptured(_)
                        ) && detected_at_sample.is_none()
                        {
                            detected_at_sample = Some(end_idx);
                        }
                    }

                    if let Some(det_sample) = detected_at_sample {
                        let delta_samples = det_sample.saturating_sub(expected_wake_end);
                        let latency =
                            (delta_samples as f64 * 1000.0) / f64::from(INTERNAL_SAMPLE_RATE);
                        latencies_ms.push(latency);
                    } else {
                        false_rejections_count += 1;
                    }
                }
                WakeEvaluationCase::Negative { samples_16k, .. } => {
                    negative_samples_total += samples_16k.len() as u64;
                    for frame in samples_16k.chunks(VAD_FRAME_SAMPLES) {
                        let (start_idx, _) = history.push_samples(frame, None)?;
                        let outcome = pipeline.process_16k_chunk(
                            frame,
                            start_idx,
                            &mut history,
                            vad,
                            &mut ui_events,
                        )?;
                        if matches!(outcome, WakePipelineStepOutcome::WakeConfirmed(_)) {
                            false_activations_count += 1;
                        }
                    }
                }
            }

            // Прогоняем разделительную тишину между кейсами
            for frame in cooldown_pad.chunks(VAD_FRAME_SAMPLES) {
                let (start_idx, _) = history.push_samples(frame, None)?;
                let _ = pipeline.process_16k_chunk(
                    frame,
                    start_idx,
                    &mut history,
                    vad,
                    &mut ui_events,
                )?;
            }

            if let Some(curr_rss) = sample_current_process_rss_bytes() {
                peak_rss = peak_rss.max(curr_rss);
            }
            ui_events.clear();
        }

        let cpu_time = start_cpu.elapsed();
        let ram_delta_bytes = peak_rss.saturating_sub(rss_before);
        let negative_duration_secs =
            (negative_samples_total as f64) / f64::from(INTERNAL_SAMPLE_RATE);
        let snap = pipeline.metrics().snapshot();

        Ok(Self::compute(
            pipeline.mode(),
            is_calibrated_probability,
            positive_trials_count,
            false_rejections_count,
            negative_duration_secs,
            false_activations_count,
            latencies_ms,
            cpu_time,
            ram_delta_bytes,
            &snap,
        ))
    }

    /// Вычисляет сводные показатели FAR/FRR/latency по измеренным величинам.
    pub fn compute(
        mode: WakeMode,
        is_calibrated: bool,
        positive_trials_count: usize,
        false_rejections_count: usize,
        negative_duration_secs: f64,
        false_activations_count: usize,
        mut latencies_ms: Vec<f64>,
        cpu_time: Duration,
        ram_delta_bytes: u64,
        metrics: &WakeRuntimeMetricsSnapshot,
    ) -> Self {
        let false_rejection_rate = if positive_trials_count > 0 {
            (false_rejections_count as f64) / (positive_trials_count as f64)
        } else {
            0.0
        };

        let hours = negative_duration_secs / 3600.0;
        let false_activations_per_hour = if hours > 0.0 {
            (false_activations_count as f64) / hours
        } else {
            0.0
        };

        let short_negative_test_warning = if hours < MIN_RECOMMENDED_NEGATIVE_HOURS {
            Some(format!(
                "Длительность негативного аудио ({:.2} ч / {:.1} с) меньше 1 часа. Ноль ложных активаций на коротком тесте не доказывает нулевую частоту в реальной эксплуатации.",
                hours, negative_duration_secs
            ))
        } else {
            None
        };

        latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let latency_summary = if latencies_ms.is_empty() {
            LatencySummaryMs {
                p50: 0.0,
                p95: 0.0,
                max: 0.0,
            }
        } else {
            let n = latencies_ms.len();
            let p50 = latencies_ms[((n as f64 * 0.50).floor() as usize).min(n - 1)];
            let p95 = latencies_ms[((n as f64 * 0.95).floor() as usize).min(n - 1)];
            let max = *latencies_ms.last().unwrap_or(&0.0);
            LatencySummaryMs { p50, p95, max }
        };

        Self {
            mode,
            is_calibrated_probability: is_calibrated,
            positive_trials_count,
            false_rejections_count,
            false_rejection_rate,
            negative_audio_duration_secs: negative_duration_secs,
            false_activations_count,
            false_activations_per_hour,
            short_negative_test_warning,
            latency_ms: latency_summary,
            cpu_processing_time_ms: cpu_time.as_secs_f64() * 1000.0,
            peak_ram_delta_bytes: ram_delta_bytes,
            audio_overruns: metrics.audio_overruns,
            asr_seconds_per_minute: metrics.asr_seconds_per_minute,
        }
    }

    /// Форматирует Markdown-отчёт качества для каждого включённого режима.
    pub fn format_markdown(&self) -> String {
        let warning_line = self
            .short_negative_test_warning
            .as_deref()
            .map(|w| format!("\n> **Примечание о длительности:** {w}\n"))
            .unwrap_or_default();

        format!(
            "### Отчёт качества KWS (режим: `{}`)\n\
            {}\
            | Метрика | Значение |\n\
            | :--- | :--- |\n\
            | Шкала оценки | `{}` |\n\
            | Позитивные примеры (`wake`) | `{}` |\n\
            | Ложные отказы (False Rejections) | `{}` |\n\
            | **FRR (False Rejection Rate)** | **{:.2}%** |\n\
            | Длительность негативного аудио (`background`) | `{:.1} с ({:.3} ч)` |\n\
            | Ложные срабатывания (False Activations) | `{}` |\n\
            | **FAR (False Activations / Hour)** | **{:.3} / ч** |\n\
            | Задержка обнаружения p50 / p95 / max | `{:.1} / {:.1} / {:.1} мс` |\n\
            | Время CPU на прогон | `{:.1} мс` |\n\
            | Дельта RAM (пик) | `{:.2} МБ` |\n\
            | Потери аудио (Overruns) | `{}` |\n\
            | Нагрузка ASR | `{:.2} с/мин` |\n",
            self.mode.as_str(),
            warning_line,
            if self.is_calibrated_probability {
                "откалиброванная вероятность"
            } else {
                "сырой raw_score (не вероятность)"
            },
            self.positive_trials_count,
            self.false_rejections_count,
            self.false_rejection_rate * 100.0,
            self.negative_audio_duration_secs,
            self.negative_audio_duration_secs / 3600.0,
            self.false_activations_count,
            self.false_activations_per_hour,
            self.latency_ms.p50,
            self.latency_ms.p95,
            self.latency_ms.max,
            self.cpu_processing_time_ms,
            (self.peak_ram_delta_bytes as f64) / (1024.0 * 1024.0),
            self.audio_overruns,
            self.asr_seconds_per_minute,
        )
    }
}