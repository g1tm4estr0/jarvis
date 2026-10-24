// src/core/shutdown.rs
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::process::Child;
use std::sync::{Arc, Mutex as StdMutex};

use crate::error::{CoreError, StorageError};
use crate::storage::db::StorageDb;

/// Сводка результатов последовательного завершения работы `CoreHandle::shutdown` (п. 11 `1.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownReport {
    pub admission_closed: bool,
    pub cancelled_background_requests: usize,
    pub marked_incomplete_requests: usize,
    pub marked_incomplete_operations: usize,
    pub terminated_owned_processes: usize,
    pub writer_closed: bool,
}

/// Реестр дочерних процессов, которыми `jarvis.exe` действительно владеет.
/// Внешний `llama-server.exe` сюда НЕ добавляется и не убивается по умолчанию (п. 11 `1.md`, Ядро §4).
#[derive(Clone, Default)]
pub struct OwnedChildRegistry {
    children: Arc<StdMutex<Vec<(String, Child)>>>,
}

impl OwnedChildRegistry {
    pub fn new() -> Self {
        Self {
            children: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    pub fn register_owned_child(&self, name: impl Into<String>, child: Child) {
        let mut guard = self
            .children
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.push((name.into(), child));
    }

    pub fn terminate_all_owned(&self) -> usize {
        let mut guard = self
            .children
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut count = 0usize;
        for (_name, mut child) in guard.drain(..) {
            let _ = child.kill();
            let _ = child.wait();
            count += 1;
        }
        count
    }
}

/// Помечает все незавершённые запросы и операции в БД перед закрытием SQLite writer (п. 11 `1.md`, инвариант N11).
pub async fn mark_incomplete_records_on_shutdown(
    storage: &StorageDb,
) -> Result<(usize, usize), CoreError> {
    storage
        .execute_write(|tx| {
            let now_str = jiff::Timestamp::now().to_string();

            // 1. Помечаем все незавершённые операции как unknown_outcome (инвариант N11: неопределённый исход не отображается как успех).
            let mut stmt = tx.prepare(
                "SELECT operation_id FROM operations WHERE outcome IS NULL",
            )?;
            let op_ids: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            for op_id in &op_ids {
                tx.execute(
                    "UPDATE operations
                     SET outcome = 'unknown_outcome',
                         updated_at = ?2,
                         completed_at = COALESCE(completed_at, ?2),
                         revision = revision + 1
                     WHERE operation_id = ?1 AND outcome IS NULL",
                    params![op_id, now_str],
                )?;
                tx.execute(
                    "INSERT INTO operation_events (operation_id, event_kind, details_json, created_at)
                     VALUES (?1, 'shutdown_incomplete', '{\"reason\":\"graceful_shutdown\"}', ?2)",
                    params![op_id, now_str],
                )?;
            }

            // 2. Помечаем незавершённые запросы как cancelled с явной пометкой graceful shutdown.
            let marked_requests = tx.execute(
                "UPDATE requests
                 SET state = 'cancelled',
                     error_message = COALESCE(error_message, 'cancelled during graceful shutdown'),
                     updated_at = ?1,
                     completed_at = COALESCE(completed_at, ?1),
                     revision = revision + 1
                 WHERE state NOT IN ('completed', 'cancelled', 'failed', 'expired')",
                params![now_str],
            )?;

            Ok::<(usize, usize), StorageError>((marked_requests, op_ids.len()))
        })
        .await
        .map_err(|e| CoreError::Storage(e.to_string()))
}