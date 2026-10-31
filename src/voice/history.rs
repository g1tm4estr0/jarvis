// src/voice/history.rs
//! Кольцевой буфер истории аудио `AudioHistory` (16 кГц mono, по умолчанию 30 с).
//!
//! Гарантии п. 3 `7.md`:
//! - Хранит настраиваемый `pre-roll` перед точкой срабатывания wake-слова.
//! - Адресация по глобальному монотонному `sample_index: u64` (в отсчётах 16 кГц).
//! - Передаёт в STT ровно определённый полуинтервал `[start_sample..end_sample)`
//!   без дублирования и пропусков на границе активации и при многократном `wraparound`.
//! - Сохраняет точное время и границы `WakeAnchor` последнего события wake-word.

use serde::{Deserialize, Serialize};

use crate::core::request::VoiceSessionId;
use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};

/// Зафиксированная якорная метка события wake-word в `AudioHistory` (п. 3 `7.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeAnchor {
    pub voice_session: VoiceSessionId,
    /// Индекс первого отсчёта `pre-roll` (`wake_start_sample.saturating_sub(pre_roll_samples)`),
    /// ограниченный снизу самым старым доступным отсчётом в кольце.
    pub pre_roll_start_sample: u64,
    /// Индекс начала произнесения wake-слова («Джарвис»).
    pub wake_start_sample: u64,
    /// Индекс окончания wake-слова (граница, после которой начинается текст запроса для Этапа 8).
    pub wake_end_sample: u64,
    /// Точное время подтверждения wake-word event.
    pub detected_at: jiff::Timestamp,
}

/// Метаданные извлечённого непрерывного фрагмента 16 кГц mono из `AudioHistory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedAudioRange {
    pub start_sample_index: u64,
    pub end_sample_index: u64,
    pub sample_count: usize,
    /// Пересекал ли извлечённый диапазон физическую границу циклического массива (`wraparound`).
    pub crossed_wraparound_boundary: bool,
}

/// Курсор потоковой выдачи сэмплов из `AudioHistory` в STT без пропусков и дублирования
/// на границе активации (`[cursor_sample..latest_sample)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamRangeCursor {
    next_sample_to_read: u64,
    end_sample_limit: Option<u64>,
}

impl StreamRangeCursor {
    /// Создаёт курсор, начинающий чтение ровно с `start_sample` (например, `wake_anchor.pre_roll_start_sample`
    /// для подтверждения wake или `wake_anchor.wake_end_sample` для захвата тела запроса).
    pub fn new(start_sample: u64, end_sample_limit: Option<u64>) -> Self {
        Self {
            next_sample_to_read: start_sample,
            end_sample_limit,
        }
    }

    #[inline]
    pub fn next_sample_to_read(&self) -> u64 {
        self.next_sample_to_read
    }

    #[inline]
    pub fn end_sample_limit(&self) -> Option<u64> {
        self.end_sample_limit
    }
}

/// Кольцевой буфер 16 кГц mono с глобальной адресацией `sample_index` (по умолчанию 30 с = 480 000 отсчётов).
pub struct AudioHistory {
    ring: Vec<f32>,
    capacity: usize,
    pre_roll_samples: usize,
    /// Физический индекс записи следующего отсчёта в `ring` (`0..capacity`).
    write_pos: usize,
    /// Общее число записанных отсчётов со старта (равно глобальному `sample_index` конца буфера).
    latest_sample_index: u64,
    /// Число полных переходов указателя записи через конец кольца (`wraparound`).
    wraparound_count: u64,
    /// Последняя зафиксированная метка события wake-word.
    last_wake_anchor: Option<WakeAnchor>,
}

impl AudioHistory {
    /// Создаёт кольцевой буфер заданной ёмкости (в отсчётах 16 кГц) и длины `pre_roll` (в отсчётах 16 кГц).
    pub fn new(capacity_samples: usize, pre_roll_samples: usize) -> Result<Self, VoiceError> {
        if capacity_samples == 0 {
            return Err(VoiceError::InvalidHistoryRange {
                start_sample: 0,
                end_sample: 0,
                reason: "AudioHistory capacity_samples must be > 0".to_string(),
            });
        }
        if pre_roll_samples >= capacity_samples {
            return Err(VoiceError::InvalidHistoryRange {
                start_sample: 0,
                end_sample: pre_roll_samples as u64,
                reason: format!(
                    "pre_roll_samples ({pre_roll_samples}) must be < capacity_samples ({capacity_samples})"
                ),
            });
        }

        Ok(Self {
            ring: vec![0.0f32; capacity_samples],
            capacity: capacity_samples,
            pre_roll_samples,
            write_pos: 0,
            latest_sample_index: 0,
            wraparound_count: 0,
            last_wake_anchor: None,
        })
    }

    /// Создаёт `AudioHistory` по длительности в секундах (например, 30 с) и `pre_roll_ms` (например, 500 мс).
    pub fn from_durations(duration_secs: u32, pre_roll_ms: u32) -> Result<Self, VoiceError> {
        let cap = (INTERNAL_SAMPLE_RATE as usize).saturating_mul(duration_secs as usize);
        let pre = ((u64::from(INTERNAL_SAMPLE_RATE) * u64::from(pre_roll_ms)) / 1_000) as usize;
        Self::new(cap, pre)
    }

    #[inline]
    pub fn capacity_samples(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn pre_roll_samples(&self) -> usize {
        self.pre_roll_samples
    }

    /// Глобальный `sample_index` следующего ожидаемого отсчёта (верхняя граница `[oldest..latest)`).
    #[inline]
    pub fn latest_sample_index(&self) -> u64 {
        self.latest_sample_index
    }

    /// Самый старый `sample_index`, который всё ещё хранится в кольце и не был перезаписан.
    #[inline]
    pub fn oldest_available_sample_index(&self) -> u64 {
        self.latest_sample_index.saturating_sub(self.capacity as u64)
    }

    /// Сколько отсчётов сейчас реально доступно для чтения в кольце (`<= capacity`).
    #[inline]
    pub fn available_samples_count(&self) -> usize {
        (self.latest_sample_index - self.oldest_available_sample_index()) as usize
    }

    #[inline]
    pub fn wraparound_count(&self) -> u64 {
        self.wraparound_count
    }

    #[inline]
    pub fn last_wake_anchor(&self) -> Option<&WakeAnchor> {
        self.last_wake_anchor.as_ref()
    }

    /// Добавляет непрерывный блок 16 кГц mono в кольцо.
    /// Если `expected_start_sample` задан, проверяет непрерывность шкалы `sample_index`.
    pub fn push_samples(
        &mut self,
        samples: &[f32],
        expected_start_sample: Option<u64>,
    ) -> Result<(u64, u64), VoiceError> {
        if let Some(expected) = expected_start_sample {
            if expected != self.latest_sample_index {
                return Err(VoiceError::InvalidHistoryRange {
                    start_sample: expected,
                    end_sample: self.latest_sample_index,
                    reason: format!(
                        "non-contiguous sample_index on push: expected {}, got {expected}",
                        self.latest_sample_index
                    ),
                });
            }
        }

        let start_idx = self.latest_sample_index;
        if samples.is_empty() {
            return Ok((start_idx, start_idx));
        }

        // Если один входной блок длиннее всей ёмкости кольца, сдвигаем окно к последним `capacity` отсчётам,
        // корректно учитывая число пройдённых полных оборотов.
        let mut slice = samples;
        if slice.len() > self.capacity {
            let skipped = slice.len() - self.capacity;
            let total_pos = self.write_pos + skipped;
            self.wraparound_count += (total_pos / self.capacity) as u64;
            self.write_pos = total_pos % self.capacity;
            self.latest_sample_index += skipped as u64;
            slice = &slice[skipped..];
        }

        let first_part = (self.capacity - self.write_pos).min(slice.len());
        self.ring[self.write_pos..self.write_pos + first_part]
            .copy_from_slice(&slice[..first_part]);
        self.write_pos += first_part;

        if self.write_pos == self.capacity {
            self.write_pos = 0;
            self.wraparound_count += 1;
        }

        let second_part = slice.len() - first_part;
        if second_part > 0 {
            self.ring[..second_part].copy_from_slice(&slice[first_part..]);
            self.write_pos = second_part;
        }

        self.latest_sample_index += slice.len() as u64;
        Ok((start_idx, self.latest_sample_index))
    }

    /// Фиксирует событие обнаружения wake-word и вычисляет точную границу `pre_roll_start_sample`.
    pub fn record_wake_event(
        &mut self,
        voice_session: VoiceSessionId,
        wake_start_sample: u64,
        wake_end_sample: u64,
        detected_at: jiff::Timestamp,
    ) -> Result<WakeAnchor, VoiceError> {
        if wake_end_sample < wake_start_sample || wake_end_sample > self.latest_sample_index {
            return Err(VoiceError::InvalidHistoryRange {
                start_sample: wake_start_sample,
                end_sample: wake_end_sample,
                reason: format!(
                    "wake range [{wake_start_sample}..{wake_end_sample}) is outside latest sample {}",
                    self.latest_sample_index
                ),
            });
        }

        let oldest = self.oldest_available_sample_index();
        let ideal_pre_roll_start = wake_start_sample.saturating_sub(self.pre_roll_samples as u64);
        let pre_roll_start_sample = ideal_pre_roll_start.max(oldest);

        let anchor = WakeAnchor {
            voice_session,
            pre_roll_start_sample,
            wake_start_sample,
            wake_end_sample,
            detected_at,
        };
        self.last_wake_anchor = Some(anchor.clone());
        Ok(anchor)
    }

    /// Извлекает ровно полуинтервал `[start_sample..end_sample)` в буфер `out` (очищая `out` перед записью)
    /// без дублирования и пропусков, в том числе при переходе через границу кольца (`wraparound`).
    pub fn extract_exact_range(
        &self,
        start_sample: u64,
        end_sample: u64,
        out: &mut Vec<f32>,
    ) -> Result<ExtractedAudioRange, VoiceError> {
        if end_sample < start_sample {
            return Err(VoiceError::InvalidHistoryRange {
                start_sample,
                end_sample,
                reason: "end_sample must be >= start_sample".to_string(),
            });
        }
        if end_sample > self.latest_sample_index {
            return Err(VoiceError::InvalidHistoryRange {
                start_sample,
                end_sample,
                reason: format!(
                    "end_sample ({end_sample}) exceeds latest_sample_index ({})",
                    self.latest_sample_index
                ),
            });
        }

        let oldest = self.oldest_available_sample_index();
        if start_sample < oldest {
            return Err(VoiceError::HistoryRangeOverwritten {
                requested_start: start_sample,
                requested_end: end_sample,
                oldest_available: oldest,
            });
        }

        out.clear();
        let count = (end_sample - start_sample) as usize;
        if count == 0 {
            return Ok(ExtractedAudioRange {
                start_sample_index: start_sample,
                end_sample_index: end_sample,
                sample_count: 0,
                crossed_wraparound_boundary: false,
            });
        }

        if out.capacity() < count {
            out.reserve(count - out.capacity());
        }

        // Вычисляем физическое смещение `start_sample` относительно текущей головы записи `write_pos`:
        // `latest_sample_index` соответствует физическому индексу `write_pos`.
        let distance_from_latest = (self.latest_sample_index - start_sample) as usize;
        let phys_start = (self.capacity + self.write_pos - (distance_from_latest % self.capacity))
            % self.capacity;

        let first_chunk = (self.capacity - phys_start).min(count);
        out.extend_from_slice(&self.ring[phys_start..phys_start + first_chunk]);

        let second_chunk = count - first_chunk;
        let crossed = second_chunk > 0;
        if crossed {
            out.extend_from_slice(&self.ring[..second_chunk]);
        }

        Ok(ExtractedAudioRange {
            start_sample_index: start_sample,
            end_sample_index: end_sample,
            sample_count: count,
            crossed_wraparound_boundary: crossed,
        })
    }

    /// Вычитывает все новые отсчёты для потокового STT, начиная с `cursor.next_sample_to_read()`,
    /// и сдвигает курсор ровно на число прочитанных отсчётов (0 пропусков, 0 дубликатов).
    pub fn read_next_for_cursor(
        &self,
        cursor: &mut StreamRangeCursor,
        max_samples: usize,
        out: &mut Vec<f32>,
    ) -> Result<ExtractedAudioRange, VoiceError> {
        let available_end = match cursor.end_sample_limit {
            Some(limit) => self.latest_sample_index.min(limit),
            None => self.latest_sample_index,
        };

        if cursor.next_sample_to_read >= available_end || max_samples == 0 {
            out.clear();
            return Ok(ExtractedAudioRange {
                start_sample_index: cursor.next_sample_to_read,
                end_sample_index: cursor.next_sample_to_read,
                sample_count: 0,
                crossed_wraparound_boundary: false,
            });
        }

        let target_end = cursor
            .next_sample_to_read
            .saturating_add(max_samples as u64)
            .min(available_end);

        let extracted = self.extract_exact_range(cursor.next_sample_to_read, target_end, out)?;
        cursor.next_sample_to_read = extracted.end_sample_index;
        Ok(extracted)
    }

    /// Полный сброс буфера (используется только при явном перезапуске сессии).
    pub fn clear(&mut self) {
        self.ring.fill(0.0);
        self.write_pos = 0;
        self.latest_sample_index = 0;
        self.wraparound_count = 0;
        self.last_wake_anchor = None;
    }
}