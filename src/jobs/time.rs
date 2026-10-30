// src/jobs/time.rs
use std::time::Instant;

use jiff::civil::{DateTime, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::Timestamp;

use crate::jobs::types::{JobError, MisfirePolicy, RecurrenceSpec, WeekdaySpec};

fn parse_timezone(tz_iana: &str) -> Result<TimeZone, JobError> {
    TimeZone::get(tz_iana.trim()).map_err(|e| JobError::InvalidTimezone {
        tz: tz_iana.to_string(),
        reason: e.to_string(),
    })
}

fn validate_hms(hour: u8, minute: u8, second: u8) -> Result<Time, JobError> {
    if hour > 23 || minute > 59 || second > 59 {
        return Err(JobError::Validation(format!(
            "invalid local time {hour:02}:{minute:02}:{second:02}"
        )));
    }
    Time::new(hour as i8, minute as i8, second as i8, 0)
        .map_err(|e| JobError::Validation(format!("invalid civil Time: {e}")))
}

fn map_weekday(day: WeekdaySpec) -> Weekday {
    match day {
        WeekdaySpec::Mon => Weekday::Monday,
        WeekdaySpec::Tue => Weekday::Tuesday,
        WeekdaySpec::Wed => Weekday::Wednesday,
        WeekdaySpec::Thu => Weekday::Thursday,
        WeekdaySpec::Fri => Weekday::Friday,
        WeekdaySpec::Sat => Weekday::Saturday,
        WeekdaySpec::Sun => Weekday::Sunday,
    }
}

/// Разрешает локальное `DateTime` в `TimeZone` по стратегии `Disambiguation::Compatible` (ADR-0003):
/// - **DST gap** (весенний прыжок вперёд): выбирает первый валидный момент после разрыва;
/// - **DST fold** (осенний возврат назад): выбирает первое вхождение.
fn resolve_civil_to_utc_secs(tz: &TimeZone, dt: DateTime) -> Result<i64, JobError> {
    let zoned = tz
        .to_zoned(dt)
        .map_err(|e| JobError::Validation(format!("failed to resolve local datetime {dt}: {e}")))?;
    Ok(zoned.timestamp().as_second())
}

/// Вычисляет первый `next_run_at_utc` при создании задачи или смене часового пояса.
pub fn compute_initial_next_run_utc(
    recurrence: &RecurrenceSpec,
    tz_iana: &str,
    now_utc: i64,
) -> Result<Option<i64>, JobError> {
    let tz = parse_timezone(tz_iana)?;
    match recurrence {
        RecurrenceSpec::Once { local_datetime } => {
            let dt: DateTime = local_datetime.trim().parse().map_err(|e| {
                JobError::Validation(format!(
                    "invalid Once local_datetime '{local_datetime}': {e}"
                ))
            })?;
            let target_utc = resolve_civil_to_utc_secs(&tz, dt)?;
            Ok(Some(target_utc))
        }
        RecurrenceSpec::EveryInterval { every_seconds } => {
            if *every_seconds < 60 {
                return Err(JobError::Validation(
                    "EveryInterval.every_seconds must be >= 60".to_string(),
                ));
            }
            Ok(Some(now_utc.saturating_add(*every_seconds as i64)))
        }
        RecurrenceSpec::Daily { .. } | RecurrenceSpec::Weekly { .. } => {
            compute_next_run_after_utc(recurrence, tz_iana, now_utc)
        }
    }
}

/// Вычисляет строго следующий `next_run_at_utc > reference_utc`.
/// Защищено от повторного срабатывания в тот же календарный день при DST fold.
pub fn compute_next_run_after_utc(
    recurrence: &RecurrenceSpec,
    tz_iana: &str,
    reference_utc: i64,
) -> Result<Option<i64>, JobError> {
    let tz = parse_timezone(tz_iana)?;
    let ref_ts = Timestamp::from_second(reference_utc)
        .map_err(|e| JobError::Validation(format!("invalid reference_utc {reference_utc}: {e}")))?;
    let ref_zoned = ref_ts.to_zoned(tz.clone());

    match recurrence {
        RecurrenceSpec::Once { local_datetime } => {
            let dt: DateTime = local_datetime.trim().parse().map_err(|e| {
                JobError::Validation(format!(
                    "invalid Once local_datetime '{local_datetime}': {e}"
                ))
            })?;
            let target_utc = resolve_civil_to_utc_secs(&tz, dt)?;
            if target_utc > reference_utc {
                Ok(Some(target_utc))
            } else {
                Ok(None)
            }
        }
        RecurrenceSpec::EveryInterval { every_seconds } => {
            if *every_seconds < 60 {
                return Err(JobError::Validation(
                    "EveryInterval.every_seconds must be >= 60".to_string(),
                ));
            }
            Ok(Some(reference_utc.saturating_add(*every_seconds as i64)))
        }
        RecurrenceSpec::Daily {
            hour,
            minute,
            second,
        } => {
            let target_time = validate_hms(*hour, *minute, *second)?;
            let mut cur_date = ref_zoned.date();
            for _ in 0..8 {
                let candidate_dt = DateTime::from_parts(cur_date, target_time);
                let candidate_utc = resolve_civil_to_utc_secs(&tz, candidate_dt)?;
                if candidate_utc > reference_utc {
                    return Ok(Some(candidate_utc));
                }
                cur_date = cur_date
                    .tomorrow()
                    .map_err(|e| JobError::Validation(format!("date overflow: {e}")))?;
            }
            Err(JobError::Validation(
                "failed to find next daily occurrence within 8 days".to_string(),
            ))
        }
        RecurrenceSpec::Weekly {
            days,
            hour,
            minute,
            second,
        } => {
            if days.is_empty() {
                return Err(JobError::Validation(
                    "Weekly.days must not be empty".to_string(),
                ));
            }
            let target_time = validate_hms(*hour, *minute, *second)?;
            let allowed_weekdays: Vec<Weekday> = days.iter().copied().map(map_weekday).collect();
            let mut cur_date = ref_zoned.date();
            for _ in 0..15 {
                if allowed_weekdays.contains(&cur_date.weekday()) {
                    let candidate_dt = DateTime::from_parts(cur_date, target_time);
                    let candidate_utc = resolve_civil_to_utc_secs(&tz, candidate_dt)?;
                    if candidate_utc > reference_utc {
                        return Ok(Some(candidate_utc));
                    }
                }
                cur_date = cur_date
                    .tomorrow()
                    .map_err(|e| JobError::Validation(format!("date overflow: {e}")))?;
            }
            Err(JobError::Validation(
                "failed to find next weekly occurrence within 15 days".to_string(),
            ))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisfireDecision {
    /// Список `scheduled_for_utc`, которые нужно исполнить сейчас (0, 1 или `<= max_catchup_runs`).
    pub runs_to_fire_now: Vec<i64>,
    /// Число пропущенных слотов, которые были свёрнуты/пропущены политикой.
    pub skipped_slots_count: u32,
    /// Следующий будущий момент запуска (`> now_utc`), либо `None`, если `Once`-задача завершилась.
    pub next_future_run_utc: Option<i64>,
}

/// Применяет `MisfirePolicy` для задачи, чей `scheduled_for_utc <= now_utc` (п. 5, 6 `6.md`).
/// Защищает от лавины накопившихся запусков после долгого выключения или сна ПК.
pub fn evaluate_misfire(
    recurrence: &RecurrenceSpec,
    tz_iana: &str,
    first_due_utc: i64,
    now_utc: i64,
    policy: &MisfirePolicy,
    hard_catchup_cap: u32,
) -> Result<MisfireDecision, JobError> {
    if first_due_utc > now_utc {
        return Ok(MisfireDecision {
            runs_to_fire_now: Vec::new(),
            skipped_slots_count: 0,
            next_future_run_utc: Some(first_due_utc),
        });
    }

    let cap_limit = hard_catchup_cap.clamp(1, 100) as usize;

    let (tail_slots, total_due, next_future) = match recurrence {
        RecurrenceSpec::EveryInterval { every_seconds } => {
            if *every_seconds < 60 {
                return Err(JobError::Validation(
                    "EveryInterval.every_seconds must be >= 60".to_string(),
                ));
            }
            let step = *every_seconds as i64;
            let elapsed = now_utc.saturating_sub(first_due_utc);
            let extra_steps = elapsed / step;
            let total_count_u64 = (extra_steps as u64).saturating_add(1);
            let total_due_u32 = total_count_u64.min(u32::MAX as u64) as u32;
            let last_due = first_due_utc.saturating_add(extra_steps.saturating_mul(step));
            let next_fut = Some(last_due.saturating_add(step));

            let tail_len = (total_count_u64 as usize).min(cap_limit);
            let mut tail = Vec::with_capacity(tail_len);
            for i in (0..tail_len).rev() {
                tail.push(last_due.saturating_sub((i as i64).saturating_mul(step)));
            }
            (tail, total_due_u32, next_fut)
        }
        _ => {
            let max_scan: u32 = 512;
            let mut due_slots = vec![first_due_utc];
            let mut cursor = first_due_utc;
            let mut next_fut: Option<i64> = None;

            for _ in 0..max_scan {
                match compute_next_run_after_utc(recurrence, tz_iana, cursor)? {
                    Some(next_slot) if next_slot <= now_utc => {
                        due_slots.push(next_slot);
                        cursor = next_slot;
                    }
                    Some(future_slot) => {
                        next_fut = Some(future_slot);
                        break;
                    }
                    None => {
                        next_fut = None;
                        break;
                    }
                }
            }

            // Если за время многолетнего простоя накопилось > 512 дневных/недельных слотов,
            // подтягиваем хвост за последние 14 суток перед `now_utc`.
            if next_fut.is_none() && !matches!(recurrence, RecurrenceSpec::Once { .. }) {
                let mut catchup_cursor = now_utc.saturating_sub(14 * 86_400).max(cursor);
                while let Some(slot) =
                    compute_next_run_after_utc(recurrence, tz_iana, catchup_cursor)?
                {
                    if slot <= now_utc {
                        due_slots.push(slot);
                        catchup_cursor = slot;
                    } else {
                        next_fut = Some(slot);
                        break;
                    }
                }
            }

            let total = due_slots.len() as u32;
            let start = due_slots.len().saturating_sub(cap_limit);
            (due_slots[start..].to_vec(), total, next_fut)
        }
    };

    let last_due = *tail_slots.last().unwrap_or(&first_due_utc);
    let lateness_secs = now_utc.saturating_sub(last_due);

    match policy {
        MisfirePolicy::Skip => {
            if lateness_secs == 0 {
                Ok(MisfireDecision {
                    runs_to_fire_now: vec![last_due],
                    skipped_slots_count: total_due.saturating_sub(1),
                    next_future_run_utc: next_future,
                })
            } else {
                Ok(MisfireDecision {
                    runs_to_fire_now: Vec::new(),
                    skipped_slots_count: total_due,
                    next_future_run_utc: next_future,
                })
            }
        }
        MisfirePolicy::FireOnceNow { max_lateness_secs } => {
            if lateness_secs <= *max_lateness_secs as i64 {
                Ok(MisfireDecision {
                    runs_to_fire_now: vec![last_due],
                    skipped_slots_count: total_due.saturating_sub(1),
                    next_future_run_utc: next_future,
                })
            } else {
                Ok(MisfireDecision {
                    runs_to_fire_now: Vec::new(),
                    skipped_slots_count: total_due,
                    next_future_run_utc: next_future,
                })
            }
        }
        MisfirePolicy::CatchUpBounded { max_catchup_runs } => {
            let cap = (*max_catchup_runs).clamp(1, hard_catchup_cap.max(1)) as usize;
            let take_from = tail_slots.len().saturating_sub(cap);
            let runs_to_fire_now = tail_slots[take_from..].to_vec();
            let fired_count = runs_to_fire_now.len() as u32;
            Ok(MisfireDecision {
                runs_to_fire_now,
                skipped_slots_count: total_due.saturating_sub(fired_count),
                next_future_run_utc: next_future,
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockJumpEvent {
    pub expected_wall_utc: i64,
    pub observed_wall_utc: i64,
    pub drift_secs: i64,
}

/// Детектор скачков системных часов (перевод времени вручную или выход из Windows sleep/hibernate).
#[derive(Debug, Clone)]
pub struct ClockJumpDetector {
    last_wall_utc: i64,
    last_monotonic: Instant,
    threshold_secs: i64,
}

impl ClockJumpDetector {
    pub fn new(initial_wall_utc: i64, initial_monotonic: Instant, threshold_secs: i64) -> Self {
        Self {
            last_wall_utc: initial_wall_utc,
            last_monotonic: initial_monotonic,
            threshold_secs: threshold_secs.max(1),
        }
    }

    pub fn observe(
        &mut self,
        now_wall_utc: i64,
        now_monotonic: Instant,
    ) -> Option<ClockJumpEvent> {
        let mono_elapsed_secs = now_monotonic
            .checked_duration_since(self.last_monotonic)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let expected_wall = self.last_wall_utc.saturating_add(mono_elapsed_secs);
        let drift_secs = now_wall_utc.saturating_sub(expected_wall);

        self.last_wall_utc = now_wall_utc;
        self.last_monotonic = now_monotonic;

        if drift_secs.abs() > self.threshold_secs {
            Some(ClockJumpEvent {
                expected_wall_utc: expected_wall,
                observed_wall_utc: now_wall_utc,
                drift_secs,
            })
        } else {
            None
        }
    }
}