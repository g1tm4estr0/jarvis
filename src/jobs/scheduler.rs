// src/jobs/scheduler.rs
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::core::request::{Channel, JobId, UserId};
use crate::error::StorageError;
use crate::jobs::repository::{
    complete_job_run_tx, get_job, insert_job_tx, is_delivered, list_due_jobs, list_jobs_for_user,
    list_runs_for_job, mark_run_executing_tx, record_delivery_tx, recover_expired_leases_tx,
    try_acquire_job_run_lease_tx, update_job_schedule_and_status_tx, update_job_timezone_tx,
};
use crate::jobs::time::{
    compute_initial_next_run_utc, evaluate_misfire, ClockJumpDetector, ClockJumpEvent,
};
use crate::jobs::types::{
    DeliveryDedupKey, DeliveryRecord, Job, JobActionSpec, JobApprovalPolicy, JobError, JobRun,
    JobRunId, JobRunState, JobStatus, JobsConfig,
};
use crate::storage::db::StorageDb;

fn to_storage_err(err: JobError) -> StorageError {
    match err {
        JobError::Storage(s) => s,
        other => StorageError::Conflict(other.to_string()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobDeliveryOutcome {
    Delivered { provider_ref: Option<String> },
    Failed { reason: String },
    UnknownOutcome { reason: String },
}

pub trait JobNotificationSink: Send + Sync {
    fn deliver<'a>(
        &'a self,
        job: &'a Job,
        run_id: JobRunId,
        scheduled_for_utc: i64,
        channel: Channel,
        message: &'a str,
    ) -> Pin<Box<dyn Future<Output = JobDeliveryOutcome> + Send + 'a>>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub expired_runs_recovered: usize,
    pub unknown_outcome_runs: Vec<JobRunId>,
    pub failed_leased_runs: Vec<JobRunId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    pub clock_jump: Option<ClockJumpEvent>,
    pub expired_runs_recovered: usize,
    pub runs_succeeded: Vec<JobRunId>,
    pub runs_awaiting_approval: Vec<JobRunId>,
    pub runs_unknown_outcome: Vec<JobRunId>,
    pub runs_failed: Vec<JobRunId>,
    pub misfire_skipped_slots: u32,
}

/// Автономный планировщик задач и напоминаний (п. 4–8 `6.md`).
/// Не зависит от `llama-server` (Qwen) после создания задачи и никогда не держит транзакцию SQLite во время доставки (инвариант N8).
pub struct JobScheduler {
    storage: StorageDb,
    config: JobsConfig,
    worker_id: String,
    sink: Option<Arc<dyn JobNotificationSink>>,
    proactive_external_enabled: AtomicBool,
    clock_detector: StdMutex<ClockJumpDetector>,
}

impl JobScheduler {
    pub fn new(
        storage: StorageDb,
        config: JobsConfig,
        worker_id: impl Into<String>,
        sink: Option<Arc<dyn JobNotificationSink>>,
        proactive_external_enabled: bool,
    ) -> Self {
        let now_utc = jiff::Timestamp::now().as_second();
        let detector = ClockJumpDetector::new(
            now_utc,
            Instant::now(),
            config.clock_jump_threshold_secs,
        );
        Self {
            storage,
            config,
            worker_id: worker_id.into(),
            sink,
            proactive_external_enabled: AtomicBool::new(proactive_external_enabled),
            clock_detector: StdMutex::new(detector),
        }
    }

    pub fn set_proactive_external_enabled(&self, enabled: bool) {
        self.proactive_external_enabled
            .store(enabled, Ordering::SeqCst);
    }

    pub fn is_proactive_external_enabled(&self) -> bool {
        self.proactive_external_enabled.load(Ordering::SeqCst)
    }

    /// Создаёт новую задачу с проверкой часового пояса и расчётом `next_run_at_utc`.
    pub async fn create_job(&self, mut job: Job) -> Result<Job, JobError> {
        if job.next_run_at_utc.is_none() {
            job.next_run_at_utc = compute_initial_next_run_utc(
                &job.recurrence,
                &job.timezone_iana,
                job.created_at_utc,
            )?;
        }
        let job_for_db = job.clone();
        self.storage
            .execute_write(move |tx| insert_job_tx(tx, &job_for_db).map_err(to_storage_err))
            .await?;
        Ok(job)
    }

    pub async fn get_job(&self, job_id: JobId) -> Result<Option<Job>, JobError> {
        self.storage
            .execute_read(move |conn| get_job(conn, job_id).map_err(to_storage_err))
            .await
            .map_err(JobError::from)
    }

    pub async fn list_jobs(
        &self,
        owner: Option<UserId>,
        status_filter: Option<JobStatus>,
        limit: usize,
    ) -> Result<Vec<Job>, JobError> {
        self.storage
            .execute_read(move |conn| {
                list_jobs_for_user(conn, owner, status_filter, limit).map_err(to_storage_err)
            })
            .await
            .map_err(JobError::from)
    }

    pub async fn list_job_runs(&self, job_id: JobId) -> Result<Vec<JobRun>, JobError> {
        self.storage
            .execute_read(move |conn| list_runs_for_job(conn, job_id).map_err(to_storage_err))
            .await
            .map_err(JobError::from)
    }

    /// Изменяет IANA timezone существующей задачи с детерминированным пересчётом `next_run_at_utc`.
    pub async fn change_job_timezone(
        &self,
        job_id: JobId,
        new_timezone_iana: &str,
        now_utc: i64,
    ) -> Result<Job, JobError> {
        let tz_owned = new_timezone_iana.to_string();
        self.storage
            .execute_write(move |tx| {
                update_job_timezone_tx(tx, job_id, &tz_owned, now_utc).map_err(to_storage_err)
            })
            .await
            .map_err(JobError::from)
    }

    pub async fn cancel_job(&self, job_id: JobId, now_utc: i64) -> Result<(), JobError> {
        self.storage
            .execute_write(move |tx| {
                let Some(job) = get_job(tx, job_id).map_err(to_storage_err)? else {
                    return Err(StorageError::NotFound {
                        entity: "job",
                        id: job_id.to_string(),
                    });
                };
                update_job_schedule_and_status_tx(
                    tx,
                    job_id,
                    None,
                    JobStatus::Cancelled,
                    &job.approval_policy,
                    now_utc,
                )
                .map_err(to_storage_err)
            })
            .await
            .map_err(JobError::from)
    }

    /// Startup / Post-Sleep Recovery (п. 6 `6.md`):
    /// Разбирает просроченные leases, переводя прерванные внешние вызовы в `UnknownOutcome` без слепого повтора.
    pub async fn recover_on_startup(&self, now_utc: i64) -> Result<RecoveryReport, JobError> {
        let recovered = self
            .storage
            .execute_write(move |tx| recover_expired_leases_tx(tx, now_utc).map_err(to_storage_err))
            .await?;

        let mut report = RecoveryReport {
            expired_runs_recovered: recovered.len(),
            unknown_outcome_runs: Vec::new(),
            failed_leased_runs: Vec::new(),
        };

        for run in recovered {
            if run.execution_state == JobRunState::UnknownOutcome {
                warn!(
                    run_id = %run.run_id,
                    job_id = %run.job_id,
                    "recovered expired executing run with external side effect as UnknownOutcome (no blind retry)"
                );
                report.unknown_outcome_runs.push(run.run_id);
            } else {
                report.failed_leased_runs.push(run.run_id);
            }
        }
        Ok(report)
    }

    /// Один детерминированный шаг планировщика в момент `(now_utc, now_monotonic)`.
    pub async fn tick_at(
        &self,
        now_utc: i64,
        now_monotonic: Instant,
    ) -> Result<TickReport, JobError> {
        let mut report = TickReport::default();

        let jump = {
            let mut guard = self
                .clock_detector
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.observe(now_utc, now_monotonic)
        };

        if let Some(ev) = jump {
            info!(
                expected_wall_utc = ev.expected_wall_utc,
                observed_wall_utc = ev.observed_wall_utc,
                drift_secs = ev.drift_secs,
                "system clock jump or wake-from-sleep detected; running lease recovery"
            );
            report.clock_jump = Some(ev);
        }

        let rec = self.recover_on_startup(now_utc).await?;
        report.expired_runs_recovered = rec.expired_runs_recovered;
        report
            .runs_unknown_outcome
            .extend(rec.unknown_outcome_runs.iter().copied());

        let due_jobs = self
            .storage
            .execute_read(move |conn| list_due_jobs(conn, now_utc, 64).map_err(to_storage_err))
            .await?;

        for job in due_jobs {
            self.process_due_job(job, now_utc, &mut report).await?;
        }

        Ok(report)
    }

    async fn process_due_job(
        &self,
        mut job: Job,
        now_utc: i64,
        report: &mut TickReport,
    ) -> Result<(), JobError> {
        let Some(first_due_utc) = job.next_run_at_utc else {
            return Ok(());
        };

        // Если предыдущий запуск этой задачи с внешним эффектом завершился в `UnknownOutcome`,
        // не повторяем слепо периодическое внешнее действие (п. 6 `6.md`).
        let job_id = job.job_id;
        let has_unresolved_unknown = self
            .storage
            .execute_read(move |conn| {
                let runs = list_runs_for_job(conn, job_id).map_err(to_storage_err)?;
                Ok(runs.iter().any(|r| {
                    r.execution_state == JobRunState::UnknownOutcome && r.has_external_side_effect
                }))
            })
            .await?;

        if has_unresolved_unknown {
            let policy_clone = job.approval_policy.clone();
            self.storage
                .execute_write(move |tx| {
                    update_job_schedule_and_status_tx(
                        tx,
                        job_id,
                        job.next_run_at_utc,
                        JobStatus::Paused,
                        &policy_clone,
                        now_utc,
                    )
                    .map_err(to_storage_err)
                })
                .await?;
            return Ok(());
        }

        let decision = evaluate_misfire(
            &job.recurrence,
            &job.timezone_iana,
            first_due_utc,
            now_utc,
            &job.misfire_policy,
            self.config.max_catchup_runs_limit,
        )?;
        report.misfire_skipped_slots = report
            .misfire_skipped_slots
            .saturating_add(decision.skipped_slots_count);

        for scheduled_for_utc in &decision.runs_to_fire_now {
            let slot_utc = *scheduled_for_utc;
            let worker = self.worker_id.clone();
            let lease_ttl = self.config.lease_ttl_secs;
            let has_ext = job.action.has_external_side_effect();

            // Короткая транзакция 1: захват lease (инвариант N8).
            let acquired_run = self
                .storage
                .execute_write(move |tx| {
                    try_acquire_job_run_lease_tx(
                        tx, job_id, slot_utc, &worker, lease_ttl, has_ext, now_utc,
                    )
                    .map_err(to_storage_err)
                })
                .await?;

            let Some(run) = acquired_run else {
                continue;
            };

            // Проверка политики подтверждения перед запуском (п. 8 `6.md`).
            let approval_ok = self.check_and_consume_approval_policy(&mut job, now_utc);
            if !approval_ok {
                let run_id = run.run_id;
                self.storage
                    .execute_write(move |tx| {
                        complete_job_run_tx(
                            tx,
                            run_id,
                            JobRunState::AwaitingApproval,
                            None,
                            Some("approval required before executing scheduled action"),
                            now_utc,
                        )
                        .map_err(to_storage_err)
                    })
                    .await?;
                report.runs_awaiting_approval.push(run.run_id);
                continue;
            }

            // Короткая транзакция 2: перевод в `executing` перед внешним эффектом.
            let run_id = run.run_id;
            let worker2 = self.worker_id.clone();
            let marked = self
                .storage
                .execute_write(move |tx| {
                    mark_run_executing_tx(tx, run_id, &worker2, now_utc).map_err(to_storage_err)
                })
                .await?;

            if !marked {
                continue;
            }

            // Выполнение ВНЕ транзакции SQLite и БЕЗ участия Qwen!
            let (final_state, result_ref, err_msg) =
                self.execute_job_action(&job, run_id, slot_utc, now_utc).await?;

            let res_ref_owned = result_ref.clone();
            let err_msg_owned = err_msg.clone();
            self.storage
                .execute_write(move |tx| {
                    complete_job_run_tx(
                        tx,
                        run_id,
                        final_state,
                        res_ref_owned.as_deref(),
                        err_msg_owned.as_deref(),
                        now_utc,
                    )
                    .map_err(to_storage_err)
                })
                .await?;

            match final_state {
                JobRunState::Succeeded => report.runs_succeeded.push(run_id),
                JobRunState::UnknownOutcome => report.runs_unknown_outcome.push(run_id),
                JobRunState::AwaitingApproval => report.runs_awaiting_approval.push(run_id),
                _ => report.runs_failed.push(run_id),
            }
        }

        let next_status = if decision.next_future_run_utc.is_some() {
            JobStatus::Active
        } else {
            JobStatus::Completed
        };
        let next_utc = decision.next_future_run_utc;
        let updated_policy = job.approval_policy.clone();

        self.storage
            .execute_write(move |tx| {
                update_job_schedule_and_status_tx(
                    tx,
                    job_id,
                    next_utc,
                    next_status,
                    &updated_policy,
                    now_utc,
                )
                .map_err(to_storage_err)
            })
            .await?;

        Ok(())
    }

    fn check_and_consume_approval_policy(&self, job: &mut Job, now_utc: i64) -> bool {
        let is_dangerous_action = matches!(
            job.action,
            JobActionSpec::NotifyOwner { .. }
                | JobActionSpec::SkillCall {
                    has_external_side_effect: true,
                    ..
                }
        );

        match &mut job.approval_policy {
            JobApprovalPolicy::PreApprovedLowRisk => !is_dangerous_action,
            JobApprovalPolicy::RequireApprovalEveryRun => false,
            JobApprovalPolicy::ScopedStandingGrant { scope } => {
                if scope.remaining_runs == 0
                    || scope.expires_at_utc <= now_utc
                    || scope.allowed_action_kind != job.action.action_kind_str()
                    || scope.allowed_action_version != job.action_version
                {
                    false
                } else {
                    scope.remaining_runs -= 1;
                    true
                }
            }
        }
    }

    async fn execute_job_action(
        &self,
        job: &Job,
        run_id: JobRunId,
        scheduled_for_utc: i64,
        now_utc: i64,
    ) -> Result<(JobRunState, Option<String>, Option<String>), JobError> {
        let (text, wants_telegram) = match &job.action {
            JobActionSpec::Reminder {
                message,
                deliver_via_telegram,
                ..
            } => (message.clone(), *deliver_via_telegram),
            JobActionSpec::NotifyOwner { message, .. } => (message.clone(), true),
            JobActionSpec::SkillCall { skill_id, .. } => (format!("skill:{skill_id}"), false),
        };

        // 1. Всегда фиксируем локальное срабатывание по ключу `job_id + scheduled_for + Scheduler`.
        let local_key = DeliveryDedupKey {
            job_id: job.job_id,
            scheduled_for_utc,
            channel: Channel::Scheduler,
        };
        let local_rec = DeliveryRecord {
            key: local_key,
            run_id,
            provider_message_ref: Some("local_fired".to_string()),
            delivered_at_utc: now_utc,
        };
        self.storage
            .execute_write(move |tx| record_delivery_tx(tx, &local_rec).map_err(to_storage_err))
            .await?;

        // 2. Если требуется внешняя отправка в Telegram и включён пост-5B режим.
        if wants_telegram && self.is_proactive_external_enabled() {
            let tg_key = DeliveryDedupKey {
                job_id: job.job_id,
                scheduled_for_utc,
                channel: Channel::Telegram,
            };
            let tg_key_check = tg_key.clone();
            let already_sent = self
                .storage
                .execute_read(move |conn| is_delivered(conn, &tg_key_check).map_err(to_storage_err))
                .await?;

            if already_sent {
                return Ok((
                    JobRunState::Succeeded,
                    Some("deduplicated_already_delivered".to_string()),
                    None,
                ));
            }

            if let Some(sink) = &self.sink {
                match sink
                    .deliver(job, run_id, scheduled_for_utc, Channel::Telegram, &text)
                    .await
                {
                    JobDeliveryOutcome::Delivered { provider_ref } => {
                        let rec = DeliveryRecord {
                            key: tg_key,
                            run_id,
                            provider_message_ref: provider_ref.clone(),
                            delivered_at_utc: now_utc,
                        };
                        self.storage
                            .execute_write(move |tx| {
                                record_delivery_tx(tx, &rec).map_err(to_storage_err)
                            })
                            .await?;
                        return Ok((JobRunState::Succeeded, provider_ref, None));
                    }
                    JobDeliveryOutcome::Failed { reason } => {
                        return Ok((JobRunState::Failed, None, Some(reason)));
                    }
                    JobDeliveryOutcome::UnknownOutcome { reason } => {
                        return Ok((JobRunState::UnknownOutcome, None, Some(reason)));
                    }
                }
            }
        }

        Ok((
            JobRunState::Succeeded,
            Some("local_reminder_recorded".to_string()),
            None,
        ))
    }

    pub async fn run_loop(self: Arc<Self>, cancel: CancellationToken) {
        let _ = self
            .recover_on_startup(jiff::Timestamp::now().as_second())
            .await;
        let interval = Duration::from_millis(self.config.tick_interval_ms.max(100));
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(interval) => {
                    let now_utc = jiff::Timestamp::now().as_second();
                    let _ = self.tick_at(now_utc, Instant::now()).await;
                }
            }
        }
    }
}