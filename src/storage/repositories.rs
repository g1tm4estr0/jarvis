// src/storage/repositories.rs
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::core::request::{
    JobId, OperationId, OperationOutcome, RequestContext, RequestId, RequestState, SessionId,
    TextSource, UserId,
};
use crate::error::StorageError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_id: String,
    pub user_id: String,
    pub channel: String,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestRecord {
    pub request_id: String,
    pub session_id: String,
    pub user_id: String,
    pub channel: String,
    pub priority: String,
    pub state: String,
    pub source_kind: String,
    pub input_text: String,
    pub raw_text: Option<String>,
    pub response_text: Option<String>,
    pub error_message: Option<String>,
    pub revision: i64,
    pub received_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationRecord {
    pub operation_id: String,
    pub request_id: String,
    pub user_id: String,
    pub skill_name: String,
    pub args_json: String,
    pub args_hash: String,
    pub outcome: Option<String>,
    pub requires_approval: bool,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationEventRecord {
    pub event_id: i64,
    pub operation_id: String,
    pub event_kind: String,
    pub details_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub operation_id: String,
    pub user_id: String,
    pub nonce: String,
    pub summary: String,
    pub args_hash: String,
    pub status: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableJobStubRecord {
    pub job_id: String,
    pub owner: String,
    pub next_run_at: String,
    pub status: String,
    pub payload: String,
}

pub fn upsert_session_tx(
    tx: &mut Transaction<'_>,
    session_id: SessionId,
    user_id: UserId,
    channel: &str,
    now_rfc3339: &str,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO sessions (session_id, user_id, channel, revision, created_at, updated_at)
         VALUES (?1, ?2, ?3, 1, ?4, ?4)
         ON CONFLICT(session_id) DO UPDATE SET
            updated_at = excluded.updated_at,
            revision = sessions.revision + 1",
        params![
            session_id.to_string(),
            user_id.to_string(),
            channel,
            now_rfc3339
        ],
    )?;
    Ok(())
}

pub fn insert_request_from_context_tx(
    tx: &mut Transaction<'_>,
    ctx: &RequestContext,
) -> Result<(), StorageError> {
    let now_str = jiff::Timestamp::now().to_string();
    let received_str = ctx.received_at.to_string();

    upsert_session_tx(
        tx,
        ctx.session_id,
        ctx.user_id,
        ctx.channel.as_str(),
        &now_str,
    )?;

    let (source_kind, input_text, raw_text) = match &ctx.source {
        TextSource::DirectText { text } => ("direct_text", text.as_str(), None),
        TextSource::VoiceTranscript {
            text, raw_text, ..
        } => ("voice_transcript", text.as_str(), raw_text.as_deref()),
    };

    tx.execute(
        "INSERT INTO requests (
            request_id, session_id, user_id, channel, priority, state,
            source_kind, input_text, raw_text, response_text, error_message,
            revision, received_at, updated_at, completed_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, 1, ?10, ?11, NULL)",
        params![
            ctx.request_id.to_string(),
            ctx.session_id.to_string(),
            ctx.user_id.to_string(),
            ctx.channel.as_str(),
            ctx.priority.as_str(),
            ctx.state.as_str(),
            source_kind,
            input_text,
            raw_text,
            received_str,
            now_str,
        ],
    )?;
    Ok(())
}

pub fn update_request_state_tx(
    tx: &mut Transaction<'_>,
    request_id: RequestId,
    new_state: RequestState,
    response_text: Option<&str>,
    error_message: Option<&str>,
    expected_revision: Option<i64>,
) -> Result<i64, StorageError> {
    let now_str = jiff::Timestamp::now().to_string();
    let completed_at = if new_state.is_terminal() {
        Some(now_str.as_str())
    } else {
        None
    };

    let rows = if let Some(exp_rev) = expected_revision {
        tx.execute(
            "UPDATE requests
             SET state = ?2,
                 response_text = COALESCE(?3, response_text),
                 error_message = COALESCE(?4, error_message),
                 updated_at = ?5,
                 completed_at = COALESCE(?6, completed_at),
                 revision = revision + 1
             WHERE request_id = ?1 AND revision = ?7",
            params![
                request_id.to_string(),
                new_state.as_str(),
                response_text,
                error_message,
                now_str,
                completed_at,
                exp_rev
            ],
        )?
    } else {
        tx.execute(
            "UPDATE requests
             SET state = ?2,
                 response_text = COALESCE(?3, response_text),
                 error_message = COALESCE(?4, error_message),
                 updated_at = ?5,
                 completed_at = COALESCE(?6, completed_at),
                 revision = revision + 1
             WHERE request_id = ?1",
            params![
                request_id.to_string(),
                new_state.as_str(),
                response_text,
                error_message,
                now_str,
                completed_at
            ],
        )?
    };

    if rows == 0 {
        return Err(StorageError::Conflict(format!(
            "request {} missing or revision mismatch (expected {:?})",
            request_id, expected_revision
        )));
    }

    let new_rev: i64 = tx.query_row(
        "SELECT revision FROM requests WHERE request_id = ?1",
        [request_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(new_rev)
}

pub fn get_request_by_id(
    conn: &Connection,
    request_id: RequestId,
) -> Result<Option<RequestRecord>, StorageError> {
    conn.query_row(
        "SELECT request_id, session_id, user_id, channel, priority, state,
                source_kind, input_text, raw_text, response_text, error_message,
                revision, received_at, updated_at, completed_at
         FROM requests
         WHERE request_id = ?1",
        [request_id.to_string()],
        |r| {
            Ok(RequestRecord {
                request_id: r.get(0)?,
                session_id: r.get(1)?,
                user_id: r.get(2)?,
                channel: r.get(3)?,
                priority: r.get(4)?,
                state: r.get(5)?,
                source_kind: r.get(6)?,
                input_text: r.get(7)?,
                raw_text: r.get(8)?,
                response_text: r.get(9)?,
                error_message: r.get(10)?,
                revision: r.get(11)?,
                received_at: r.get(12)?,
                updated_at: r.get(13)?,
                completed_at: r.get(14)?,
            })
        },
    )
    .optional()
    .map_err(StorageError::from)
}

#[allow(clippy::too_many_arguments)]
pub fn insert_operation_tx(
    tx: &mut Transaction<'_>,
    operation_id: OperationId,
    request_id: RequestId,
    user_id: UserId,
    skill_name: &str,
    args_json: &str,
    args_hash: &str,
    requires_approval: bool,
) -> Result<(), StorageError> {
    if operation_id.as_uuid() == request_id.as_uuid() {
        return Err(StorageError::Conflict(
            "operation_id must never equal request_id".to_string(),
        ));
    }

    let now_str = jiff::Timestamp::now().to_string();
    tx.execute(
        "INSERT INTO operations (
            operation_id, request_id, user_id, skill_name, args_json, args_hash,
            outcome, requires_approval, revision, created_at, updated_at, completed_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, 1, ?8, ?8, NULL)",
        params![
            operation_id.to_string(),
            request_id.to_string(),
            user_id.to_string(),
            skill_name,
            args_json,
            args_hash,
            if requires_approval { 1i32 } else { 0i32 },
            now_str,
        ],
    )?;

    append_operation_event_tx(tx, operation_id, "created", args_json)?;
    Ok(())
}

pub fn append_operation_event_tx(
    tx: &mut Transaction<'_>,
    operation_id: OperationId,
    event_kind: &str,
    details_json: &str,
) -> Result<(), StorageError> {
    let now_str = jiff::Timestamp::now().to_string();
    tx.execute(
        "INSERT INTO operation_events (operation_id, event_kind, details_json, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![operation_id.to_string(), event_kind, details_json, now_str],
    )?;
    Ok(())
}

pub fn complete_operation_tx(
    tx: &mut Transaction<'_>,
    operation_id: OperationId,
    outcome: OperationOutcome,
    details_json: &str,
    expected_revision: Option<i64>,
) -> Result<i64, StorageError> {
    // Инвариант N4 (п. 4 `5.md`): если операция уже зафиксирована как Succeeded,
    // поздняя отмена ответа не может переписать её исход на Failed/Cancelled.
    let existing_outcome: Option<String> = tx
        .query_row(
            "SELECT outcome FROM operations WHERE operation_id = ?1",
            [operation_id.to_string()],
            |r| r.get(0),
        )
        .optional()?
        .flatten();

    if existing_outcome.as_deref() == Some("succeeded") && outcome != OperationOutcome::Succeeded {
        append_operation_event_tx(
            tx,
            operation_id,
            "ignored_post_commit_overwrite",
            details_json,
        )?;
        let current_rev: i64 = tx.query_row(
            "SELECT revision FROM operations WHERE operation_id = ?1",
            [operation_id.to_string()],
            |r| r.get(0),
        )?;
        return Ok(current_rev);
    }

    let now_str = jiff::Timestamp::now().to_string();
    let rows = if let Some(exp_rev) = expected_revision {
        tx.execute(
            "UPDATE operations
             SET outcome = ?2,
                 updated_at = ?3,
                 completed_at = ?3,
                 revision = revision + 1
             WHERE operation_id = ?1 AND revision = ?4",
            params![operation_id.to_string(), outcome.as_str(), now_str, exp_rev],
        )?
    } else {
        tx.execute(
            "UPDATE operations
             SET outcome = ?2,
                 updated_at = ?3,
                 completed_at = ?3,
                 revision = revision + 1
             WHERE operation_id = ?1",
            params![operation_id.to_string(), outcome.as_str(), now_str],
        )?
    };

    if rows == 0 {
        return Err(StorageError::Conflict(format!(
            "operation {} missing or revision mismatch (expected {:?})",
            operation_id, expected_revision
        )));
    }

    append_operation_event_tx(tx, operation_id, outcome.as_str(), details_json)?;

    let new_rev: i64 = tx.query_row(
        "SELECT revision FROM operations WHERE operation_id = ?1",
        [operation_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(new_rev)
}

pub fn get_operation_by_id(
    conn: &Connection,
    operation_id: OperationId,
) -> Result<Option<OperationRecord>, StorageError> {
    conn.query_row(
        "SELECT operation_id, request_id, user_id, skill_name, args_json, args_hash,
                outcome, requires_approval, revision, created_at, updated_at, completed_at
         FROM operations
         WHERE operation_id = ?1",
        [operation_id.to_string()],
        |r| {
            let req_app: i32 = r.get(7)?;
            Ok(OperationRecord {
                operation_id: r.get(0)?,
                request_id: r.get(1)?,
                user_id: r.get(2)?,
                skill_name: r.get(3)?,
                args_json: r.get(4)?,
                args_hash: r.get(5)?,
                outcome: r.get(6)?,
                requires_approval: req_app != 0,
                revision: r.get(8)?,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
                completed_at: r.get(11)?,
            })
        },
    )
    .optional()
    .map_err(StorageError::from)
}

pub fn list_operation_events(
    conn: &Connection,
    operation_id: OperationId,
) -> Result<Vec<OperationEventRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT event_id, operation_id, event_kind, details_json, created_at
         FROM operation_events
         WHERE operation_id = ?1
         ORDER BY event_id ASC",
    )?;
    let rows = stmt.query_map([operation_id.to_string()], |r| {
        Ok(OperationEventRecord {
            event_id: r.get(0)?,
            operation_id: r.get(1)?,
            event_kind: r.get(2)?,
            details_json: r.get(3)?,
            created_at: r.get(4)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn insert_approval_tx(
    tx: &mut Transaction<'_>,
    record: &ApprovalRecord,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO approvals (
            operation_id, user_id, nonce, summary, args_hash, status,
            expires_at, decided_at, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            record.operation_id,
            record.user_id,
            record.nonce,
            record.summary,
            record.args_hash,
            record.status,
            record.expires_at,
            record.decided_at,
            record.created_at,
        ],
    )?;
    Ok(())
}

pub fn update_approval_status_tx(
    tx: &mut Transaction<'_>,
    operation_id: OperationId,
    status: &str,
    decided_at: Option<&str>,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE approvals
         SET status = ?2,
             decided_at = COALESCE(?3, decided_at)
         WHERE operation_id = ?1",
        params![operation_id.to_string(), status, decided_at],
    )?;
    Ok(())
}

pub fn get_approval_by_operation_id(
    conn: &Connection,
    operation_id: OperationId,
) -> Result<Option<ApprovalRecord>, StorageError> {
    conn.query_row(
        "SELECT operation_id, user_id, nonce, summary, args_hash, status,
                expires_at, decided_at, created_at
         FROM approvals
         WHERE operation_id = ?1",
        [operation_id.to_string()],
        |r| {
            Ok(ApprovalRecord {
                operation_id: r.get(0)?,
                user_id: r.get(1)?,
                nonce: r.get(2)?,
                summary: r.get(3)?,
                args_hash: r.get(4)?,
                status: r.get(5)?,
                expires_at: r.get(6)?,
                decided_at: r.get(7)?,
                created_at: r.get(8)?,
            })
        },
    )
    .optional()
    .map_err(StorageError::from)
}

pub fn upsert_durable_job_stub_tx(
    tx: &mut Transaction<'_>,
    job_id: JobId,
    owner: &str,
    next_run_at: &str,
    status: &str,
    payload: &str,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO durable_jobs (job_id, owner, next_run_at, status, payload)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(job_id) DO UPDATE SET
            next_run_at = excluded.next_run_at,
            status = excluded.status,
            payload = excluded.payload",
        params![job_id.to_string(), owner, next_run_at, status, payload],
    )?;
    Ok(())
}

pub fn get_durable_job_stub(
    conn: &Connection,
    job_id: JobId,
) -> Result<Option<DurableJobStubRecord>, StorageError> {
    conn.query_row(
        "SELECT job_id, owner, next_run_at, status, payload
         FROM durable_jobs
         WHERE job_id = ?1",
        [job_id.to_string()],
        |r| {
            Ok(DurableJobStubRecord {
                job_id: r.get(0)?,
                owner: r.get(1)?,
                next_run_at: r.get(2)?,
                status: r.get(3)?,
                payload: r.get(4)?,
            })
        },
    )
    .optional()
    .map_err(StorageError::from)
}