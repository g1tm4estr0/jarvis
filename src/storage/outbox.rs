// src/storage/outbox.rs
use rusqlite::{params, Connection, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::StorageError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxMessage {
    pub outbox_id: String,
    pub topic: String,
    pub entity_id: String,
    pub payload_json: String,
    pub status: String,
    pub attempts: u32,
    pub next_attempt_at: String,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

pub fn enqueue_outbox_tx(
    tx: &mut Transaction<'_>,
    topic: &str,
    entity_id: &str,
    payload_json: &str,
) -> Result<String, StorageError> {
    let outbox_id = Uuid::now_v7().to_string();
    let now_str = jiff::Timestamp::now().to_string();
    tx.execute(
        "INSERT INTO outbox (
            outbox_id, topic, entity_id, payload_json, status,
            attempts, next_attempt_at, last_error, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, 'pending', 0, ?5, NULL, ?5, ?5)",
        params![outbox_id, topic, entity_id, payload_json, now_str],
    )?;
    Ok(outbox_id)
}

pub fn fetch_ready_outbox(
    conn: &Connection,
    now_rfc3339: &str,
    limit: usize,
) -> Result<Vec<OutboxMessage>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT outbox_id, topic, entity_id, payload_json, status,
                attempts, next_attempt_at, last_error, created_at, updated_at
         FROM outbox
         WHERE status = 'pending' AND next_attempt_at <= ?1
         ORDER BY next_attempt_at ASC, created_at ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![now_rfc3339, limit as i64], |r| {
        Ok(OutboxMessage {
            outbox_id: r.get(0)?,
            topic: r.get(1)?,
            entity_id: r.get(2)?,
            payload_json: r.get(3)?,
            status: r.get(4)?,
            attempts: r.get(5)?,
            next_attempt_at: r.get(6)?,
            last_error: r.get(7)?,
            created_at: r.get(8)?,
            updated_at: r.get(9)?,
        })
    })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn mark_outbox_published_tx(
    tx: &mut Transaction<'_>,
    outbox_id: &str,
) -> Result<(), StorageError> {
    let now_str = jiff::Timestamp::now().to_string();
    let rows = tx.execute(
        "UPDATE outbox
         SET status = 'published',
             updated_at = ?2
         WHERE outbox_id = ?1",
        params![outbox_id, now_str],
    )?;
    if rows == 0 {
        return Err(StorageError::NotFound {
            entity: "outbox",
            id: outbox_id.to_string(),
        });
    }
    Ok(())
}

pub fn mark_outbox_retry_tx(
    tx: &mut Transaction<'_>,
    outbox_id: &str,
    next_attempt_at_rfc3339: &str,
    error_message: &str,
) -> Result<u32, StorageError> {
    let now_str = jiff::Timestamp::now().to_string();
    let rows = tx.execute(
        "UPDATE outbox
         SET attempts = attempts + 1,
             next_attempt_at = ?2,
             last_error = ?3,
             updated_at = ?4
         WHERE outbox_id = ?1",
        params![outbox_id, next_attempt_at_rfc3339, error_message, now_str],
    )?;
    if rows == 0 {
        return Err(StorageError::NotFound {
            entity: "outbox",
            id: outbox_id.to_string(),
        });
    }
    let attempts: u32 = tx.query_row(
        "SELECT attempts FROM outbox WHERE outbox_id = ?1",
        [outbox_id],
        |r| r.get(0),
    )?;
    Ok(attempts)
}