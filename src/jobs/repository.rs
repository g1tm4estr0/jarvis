// src/jobs/repository.rs
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use uuid::Uuid;

use crate::core::request::{JobId, UserId};
use crate::error::StorageError;
use crate::jobs::time::compute_initial_next_run_utc;
use crate::jobs::types::{
    DeliveryDedupKey, DeliveryRecord, Job, JobActionSpec, JobApprovalPolicy, JobError, JobLease,
    JobRun, JobRunId, JobRunState, JobStatus, MisfirePolicy, RecurrenceSpec,
};
use crate::storage::StorageDb;

#[derive(Clone)]
pub struct JobRepository {
    db: StorageDb,
}

impl JobRepository {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    pub fn db(&self) -> &StorageDb {
        &self.db
    }
}

pub fn get_adapter_checkpoint(
    conn: &Connection,
    adapter_name: &str,
    key: &str,
) -> Result<Option<String>, StorageError> {
    conn.query_row(
        "SELECT value FROM adapter_checkpoints WHERE adapter_name = ?1 AND key = ?2",
        params![adapter_name, key],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(StorageError::from)
}

pub fn upsert_adapter_checkpoint_tx(
    tx: &Transaction<'_>,
    adapter_name: &str,
    key: &str,
    value: &str,
    updated_at_utc: i64,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO adapter_checkpoints (adapter_name, key, value, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(adapter_name, key) DO UPDATE SET
             value = excluded.value,
             updated_at = excluded.updated_at",
        params![adapter_name, key, value, updated_at_utc],
    )?;
    Ok(())
}

fn map_job_row(row: &Row<'_>) -> Result<Job, JobError> {
    let job_id_str: String = row.get(0).map_err(StorageError::from)?;
    let owner_str: String = row.get(1).map_err(StorageError::from)?;
    let title: String = row.get(2).map_err(StorageError::from)?;
    let action_version: u32 = row.get(4).map_err(StorageError::from)?;
    let action_json: String = row.get(5).map_err(StorageError::from)?;
    let timezone_iana: String = row.get(6).map_err(StorageError::from)?;
    let local_rule_text: String = row.get(7).map_err(StorageError::from)?;
    let recurrence_json: String = row.get(8).map_err(StorageError::from)?;
    let next_run_at_utc: Option<i64> = row.get(9).map_err(StorageError::from)?;
    let misfire_json: String = row.get(10).map_err(StorageError::from)?;
    let status_str: String = row.get(11).map_err(StorageError::from)?;
    let approval_json: String = row.get(12).map_err(StorageError::from)?;
    let created_at_utc: i64 = row.get(13).map_err(StorageError::from)?;
    let updated_at_utc: i64 = row.get(14).map_err(StorageError::from)?;

    let job_uuid = Uuid::parse_str(&job_id_str)
        .map_err(|e| JobError::Validation(format!("invalid job_id UUID '{job_id_str}': {e}")))?;
    let owner_uuid = Uuid::parse_str(&owner_str)
        .map_err(|e| JobError::Validation(format!("invalid owner UUID '{owner_str}': {e}")))?;

    let action: JobActionSpec = serde_json::from_str(&action_json)
        .map_err(|e| JobError::Validation(format!("invalid action_payload_json: {e}")))?;
    let recurrence: RecurrenceSpec = serde_json::from_str(&recurrence_json)
        .map_err(|e| JobError::Validation(format!("invalid recurrence_json: {e}")))?;
    let misfire_policy: MisfirePolicy = serde_json::from_str(&misfire_json)
        .map_err(|e| JobError::Validation(format!("invalid misfire_policy_json: {e}")))?;
    let approval_policy: JobApprovalPolicy = serde_json::from_str(&approval_json)
        .map_err(|e| JobError::Validation(format!("invalid approval_policy_json: {e}")))?;
    let status = JobStatus::parse_db(&status_str)?;

    Ok(Job {
        job_id: JobId::from_uuid(job_uuid),
        owner: UserId::from_uuid(owner_uuid),
        title,
        action,
        action_version,
        timezone_iana,
        local_rule_text,
        recurrence,
        next_run_at_utc,
        misfire_policy,
        status,
        approval_policy,
        created_at_utc,
        updated_at_utc,
    })
}

fn map_job_run_row(row: &Row<'_>) -> Result<JobRun, JobError> {
    let run_id_str: String = row.get(0).map_err(StorageError::from)?;
    let job_id_str: String = row.get(1).map_err(StorageError::from)?;
    let scheduled_for_utc: i64 = row.get(2).map_err(StorageError::from)?;
    let attempt: u32 = row.get(3).map_err(StorageError::from)?;
    let lease_owner: Option<String> = row.get(4).map_err(StorageError::from)?;
    let lease_expires_at_utc: Option<i64> = row.get(5).map_err(StorageError::from)?;
    let state_str: String = row.get(6).map_err(StorageError::from)?;
    let has_ext: i64 = row.get(7).map_err(StorageError::from)?;
    let result_reference: Option<String> = row.get(8).map_err(StorageError::from)?;
    let error_message: Option<String> = row.get(9).map_err(StorageError::from)?;
    let started_at_utc: i64 = row.get(10).map_err(StorageError::from)?;
    let finished_at_utc: Option<i64> = row.get(11).map_err(StorageError::from)?;

    let run_id = JobRunId::parse_str(&run_id_str)
        .map_err(|e| JobError::Validation(format!("invalid run_id '{run_id_str}': {e}")))?;
    let job_uuid = Uuid::parse_str(&job_id_str)
        .map_err(|e| JobError::Validation(format!("invalid job_id '{job_id_str}': {e}")))?;
    let lease = match (lease_owner, lease_expires_at_utc) {
        (Some(owner), Some(exp)) => Some(JobLease {
            lease_owner: owner,
            lease_expires_at_utc: exp,
        }),
        _ => None,
    };

    Ok(JobRun {
        run_id,
        job_id: JobId::from_uuid(job_uuid),
        scheduled_for_utc,
        attempt,
        lease,
        execution_state: JobRunState::parse_db(&state_str)?,
        has_external_side_effect: has_ext != 0,
        result_reference,
        error_message,
        started_at_utc,
        finished_at_utc,
    })
}

pub fn insert_job_tx(tx: &Transaction<'_>, job: &Job) -> Result<(), JobError> {
    let action_json = serde_json::to_string(&job.action)
        .map_err(|e| JobError::Validation(format!("serialize action: {e}")))?;
    let recurrence_json = serde_json::to_string(&job.recurrence)
        .map_err(|e| JobError::Validation(format!("serialize recurrence: {e}")))?;
    let misfire_json = serde_json::to_string(&job.misfire_policy)
        .map_err(|e| JobError::Validation(format!("serialize misfire_policy: {e}")))?;
    let approval_json = serde_json::to_string(&job.approval_policy)
        .map_err(|e| JobError::Validation(format!("serialize approval_policy: {e}")))?;

    tx.execute(
        "INSERT INTO jobs (
            job_id, owner_user_id, title, action_kind, action_version,
            action_payload_json, timezone_iana, local_rule_text, recurrence_json,
            next_run_at_utc, misfire_policy_json, status, approval_policy_json,
            created_at_utc, updated_at_utc
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            job.job_id.to_string(),
            job.owner.to_string(),
            job.title,
            job.action.action_kind_str(),
            job.action_version,
            action_json,
            job.timezone_iana,
            job.local_rule_text,
            recurrence_json,
            job.next_run_at_utc,
            misfire_json,
            job.status.as_str(),
            approval_json,
            job.created_at_utc,
            job.updated_at_utc,
        ],
    )
    .map_err(StorageError::from)?;
    Ok(())
}

pub fn get_job(conn: &Connection, job_id: JobId) -> Result<Option<Job>, JobError> {
    let mut stmt = conn
        .prepare(
            "SELECT job_id, owner_user_id, title, action_kind, action_version,
                    action_payload_json, timezone_iana, local_rule_text, recurrence_json,
                    next_run_at_utc, misfire_policy_json, status, approval_policy_json,
                    created_at_utc, updated_at_utc
             FROM jobs WHERE job_id = ?1",
        )
        .map_err(StorageError::from)?;
    let mut rows = stmt
        .query(params![job_id.to_string()])
        .map_err(StorageError::from)?;
    if let Some(row) = rows.next().map_err(StorageError::from)? {
        Ok(Some(map_job_row(row)?))
    } else {
        Ok(None)
    }
}

pub fn list_jobs_for_user(
    conn: &Connection,
    owner: Option<UserId>,
    status_filter: Option<JobStatus>,
    limit: usize,
) -> Result<Vec<Job>, JobError> {
    let mut stmt = conn
        .prepare(
            "SELECT job_id, owner_user_id, title, action_kind, action_version,
                    action_payload_json, timezone_iana, local_rule_text, recurrence_json,
                    next_run_at_utc, misfire_policy_json, status, approval_policy_json,
                    created_at_utc, updated_at_utc
             FROM jobs
             WHERE (?1 IS NULL OR owner_user_id = ?1)
               AND (?2 IS NULL OR status = ?2)
             ORDER BY COALESCE(next_run_at_utc, 9223372036854775807) ASC, created_at_utc DESC
             LIMIT ?3",
        )
        .map_err(StorageError::from)?;
    let owner_param = owner.map(|u| u.to_string());
    let status_param = status_filter.map(|s| s.as_str().to_string());
    let mut rows = stmt
        .query(params![owner_param, status_param, limit as i64])
        .map_err(StorageError::from)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(StorageError::from)? {
        out.push(map_job_row(row)?);
    }
    Ok(out)
}

pub fn list_due_jobs(conn: &Connection, now_utc: i64, limit: usize) -> Result<Vec<Job>, JobError> {
    let mut stmt = conn
        .prepare(
            "SELECT job_id, owner_user_id, title, action_kind, action_version,
                    action_payload_json, timezone_iana, local_rule_text, recurrence_json,
                    next_run_at_utc, misfire_policy_json, status, approval_policy_json,
                    created_at_utc, updated_at_utc
             FROM jobs
             WHERE status = 'active'
               AND next_run_at_utc IS NOT NULL
               AND next_run_at_utc <= ?1
             ORDER BY next_run_at_utc ASC
             LIMIT ?2",
        )
        .map_err(StorageError::from)?;
    let mut rows = stmt
        .query(params![now_utc, limit as i64])
        .map_err(StorageError::from)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(StorageError::from)? {
        out.push(map_job_row(row)?);
    }
    Ok(out)
}

pub fn update_job_schedule_and_status_tx(
    tx: &Transaction<'_>,
    job_id: JobId,
    next_run_at_utc: Option<i64>,
    status: JobStatus,
    approval_policy: &JobApprovalPolicy,
    now_utc: i64,
) -> Result<(), JobError> {
    let approval_json = serde_json::to_string(approval_policy)
        .map_err(|e| JobError::Validation(format!("serialize approval_policy: {e}")))?;
    tx.execute(
        "UPDATE jobs
         SET next_run_at_utc = ?2,
             status = ?3,
             approval_policy_json = ?4,
             updated_at_utc = ?5
         WHERE job_id = ?1",
        params![
            job_id.to_string(),
            next_run_at_utc,
            status.as_str(),
            approval_json,
            now_utc
        ],
    )
    .map_err(StorageError::from)?;
    Ok(())
}

pub fn update_job_timezone_tx(
    tx: &Transaction<'_>,
    job_id: JobId,
    new_timezone_iana: &str,
    now_utc: i64,
) -> Result<Job, JobError> {
    let job = get_job(tx, job_id)?.ok_or_else(|| JobError::NotFound(job_id.to_string()))?;
    let next_run = compute_initial_next_run_utc(&job.recurrence, new_timezone_iana, now_utc)?;
    tx.execute(
        "UPDATE jobs
         SET timezone_iana = ?2,
             next_run_at_utc = ?3,
             updated_at_utc = ?4
         WHERE job_id = ?1",
        params![
            job_id.to_string(),
            new_timezone_iana.trim(),
            next_run,
            now_utc
        ],
    )
    .map_err(StorageError::from)?;
    get_job(tx, job_id)?.ok_or_else(|| JobError::NotFound(job_id.to_string()))
}

/// Транзакционный захват lease для конкретного слота `(job_id, scheduled_for_utc)`.
/// Если слот уже захвачен, выполнен или помечен `UnknownOutcome`, возвращает `Ok(None)`.
pub fn try_acquire_job_run_lease_tx(
    tx: &Transaction<'_>,
    job_id: JobId,
    scheduled_for_utc: i64,
    lease_owner: &str,
    lease_ttl_secs: u64,
    has_external_side_effect: bool,
    now_utc: i64,
) -> Result<Option<JobRun>, JobError> {
    let blocking_exists: Option<String> = tx
        .query_row(
            "SELECT execution_state FROM job_runs
             WHERE job_id = ?1 AND scheduled_for_utc = ?2
               AND execution_state IN ('leased', 'executing', 'awaiting_approval', 'succeeded', 'unknown_outcome', 'skipped_misfire')
             LIMIT 1",
            params![job_id.to_string(), scheduled_for_utc],
            |r| r.get(0),
        )
        .optional()
        .map_err(StorageError::from)?;

    if blocking_exists.is_some() {
        return Ok(None);
    }

    let prev_attempts: u32 = tx
        .query_row(
            "SELECT COUNT(*) FROM job_runs WHERE job_id = ?1 AND scheduled_for_utc = ?2",
            params![job_id.to_string(), scheduled_for_utc],
            |r| r.get(0),
        )
        .map_err(StorageError::from)?;

    let run_id = JobRunId::new_v7();
    let attempt = prev_attempts.saturating_add(1);
    let lease_expires_at_utc = now_utc.saturating_add(lease_ttl_secs as i64);

    tx.execute(
        "INSERT INTO job_runs (
            run_id, job_id, scheduled_for_utc, attempt, lease_owner, lease_expires_at_utc,
            execution_state, has_external_side_effect, result_reference, error_message,
            started_at_utc, finished_at_utc
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'leased', ?7, NULL, NULL, ?8, NULL)",
        params![
            run_id.to_string(),
            job_id.to_string(),
            scheduled_for_utc,
            attempt,
            lease_owner,
            lease_expires_at_utc,
            i64::from(has_external_side_effect),
            now_utc,
        ],
    )
    .map_err(StorageError::from)?;

    Ok(Some(JobRun {
        run_id,
        job_id,
        scheduled_for_utc,
        attempt,
        lease: Some(JobLease {
            lease_owner: lease_owner.to_string(),
            lease_expires_at_utc,
        }),
        execution_state: JobRunState::Leased,
        has_external_side_effect,
        result_reference: None,
        error_message: None,
        started_at_utc: now_utc,
        finished_at_utc: None,
    }))
}

pub fn mark_run_executing_tx(
    tx: &Transaction<'_>,
    run_id: JobRunId,
    lease_owner: &str,
    now_utc: i64,
) -> Result<bool, JobError> {
    let changed = tx
        .execute(
            "UPDATE job_runs
             SET execution_state = 'executing'
             WHERE run_id = ?1 AND lease_owner = ?2 AND execution_state = 'leased'
               AND (lease_expires_at_utc IS NULL OR lease_expires_at_utc > ?3)",
            params![run_id.to_string(), lease_owner, now_utc],
        )
        .map_err(StorageError::from)?;
    Ok(changed > 0)
}

/// Завершает `JobRun`, соблюдая инвариант N4 (уже `succeeded` никогда не переписывается в ошибку/отмену).
pub fn complete_job_run_tx(
    tx: &Transaction<'_>,
    run_id: JobRunId,
    final_state: JobRunState,
    result_reference: Option<&str>,
    error_message: Option<&str>,
    now_utc: i64,
) -> Result<(), JobError> {
    tx.execute(
        "UPDATE job_runs
         SET execution_state = CASE
                 WHEN execution_state = 'succeeded' THEN 'succeeded'
                 ELSE ?2
             END,
             lease_owner = NULL,
             lease_expires_at_utc = NULL,
             result_reference = COALESCE(?3, result_reference),
             error_message = CASE
                 WHEN execution_state = 'succeeded' THEN error_message
                 ELSE ?4
             END,
             finished_at_utc = COALESCE(finished_at_utc, ?5)
         WHERE run_id = ?1",
        params![
            run_id.to_string(),
            final_state.as_str(),
            result_reference,
            error_message,
            now_utc
        ],
    )
    .map_err(StorageError::from)?;
    Ok(())
}

/// Recovery просроченных leases после старта или скачка часов (п. 6 `6.md`, инвариант N11):
/// - если задача была в `executing` с внешним side effect — переводится в `UnknownOutcome` (без слепого повтора!);
/// - если задача застряла в `leased` ДО начала исполнения (или без внешнего эффекта) — переводится в `Failed`,
///   позволяя применить `MisfirePolicy`.
pub fn recover_expired_leases_tx(
    tx: &Transaction<'_>,
    now_utc: i64,
) -> Result<Vec<JobRun>, JobError> {
    let mut stmt = tx
        .prepare(
            "SELECT run_id, job_id, scheduled_for_utc, attempt, lease_owner, lease_expires_at_utc,
                    execution_state, has_external_side_effect, result_reference, error_message,
                    started_at_utc, finished_at_utc
             FROM job_runs
             WHERE execution_state IN ('leased', 'executing')
               AND lease_expires_at_utc IS NOT NULL
               AND lease_expires_at_utc <= ?1",
        )
        .map_err(StorageError::from)?;
    let mut rows = stmt.query(params![now_utc]).map_err(StorageError::from)?;
    let mut expired = Vec::new();
    while let Some(r) = rows.next().map_err(StorageError::from)? {
        expired.push(map_job_run_row(r)?);
    }
    drop(rows);
    drop(stmt);

    let mut updated = Vec::new();
    for mut run in expired {
        let (target_state, msg) =
            if run.execution_state == JobRunState::Executing && run.has_external_side_effect {
                (
                    JobRunState::UnknownOutcome,
                    "lease expired during external side-effect execution; outcome unknown (no blind retry)",
                )
            } else {
                (
                    JobRunState::Failed,
                    "lease expired before external side effect was committed",
                )
            };
        complete_job_run_tx(tx, run.run_id, target_state, None, Some(msg), now_utc)?;
        run.execution_state = target_state;
        run.lease = None;
        run.error_message = Some(msg.to_string());
        run.finished_at_utc = Some(now_utc);
        updated.push(run);
    }
    Ok(updated)
}

pub fn list_runs_for_job(conn: &Connection, job_id: JobId) -> Result<Vec<JobRun>, JobError> {
    let mut stmt = conn
        .prepare(
            "SELECT run_id, job_id, scheduled_for_utc, attempt, lease_owner, lease_expires_at_utc,
                    execution_state, has_external_side_effect, result_reference, error_message,
                    started_at_utc, finished_at_utc
             FROM job_runs
             WHERE job_id = ?1
             ORDER BY scheduled_for_utc ASC, attempt ASC",
        )
        .map_err(StorageError::from)?;
    let mut rows = stmt
        .query(params![job_id.to_string()])
        .map_err(StorageError::from)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(StorageError::from)? {
        out.push(map_job_run_row(r)?);
    }
    Ok(out)
}

pub fn is_delivered(conn: &Connection, key: &DeliveryDedupKey) -> Result<bool, JobError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM job_deliveries
             WHERE job_id = ?1 AND scheduled_for_utc = ?2 AND channel = ?3",
            params![
                key.job_id.to_string(),
                key.scheduled_for_utc,
                key.channel.as_str()
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(StorageError::from)?;
    Ok(found.is_some())
}

pub fn record_delivery_tx(
    tx: &Transaction<'_>,
    record: &DeliveryRecord,
) -> Result<bool, JobError> {
    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO job_deliveries (
                job_id, scheduled_for_utc, channel, run_id, provider_message_ref, delivered_at_utc
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                record.key.job_id.to_string(),
                record.key.scheduled_for_utc,
                record.key.channel.as_str(),
                record.run_id.to_string(),
                record.provider_message_ref,
                record.delivered_at_utc,
            ],
        )
        .map_err(StorageError::from)?;
    Ok(inserted > 0)
}