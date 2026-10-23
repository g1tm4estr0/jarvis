// src/storage/db.rs
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use rusqlite::{Connection, OpenFlags, Transaction};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tracing::{debug, info, warn};

use crate::config::StorageConfig;
use crate::error::StorageError;
use crate::storage::migrations::{apply_migrations, MigrationReport};

type WriteJob = Box<dyn FnOnce(&mut Connection, &StorageConfig) + Send + 'static>;

enum WriterCommand {
    Execute(WriteJob),
    Checkpoint {
        truncate: bool,
        reply: oneshot::Sender<Result<WalCheckpointStats, StorageError>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalCheckpointStats {
    pub busy: i32,
    pub log_frames: i32,
    pub checkpointed_frames: i32,
}

/// Единственный владелец SQLite writer-потока и ограниченного пула reader-соединений (§5 Ядра, п. 6 этапа 1).
#[derive(Clone)]
pub struct StorageDb {
    cfg: StorageConfig,
    migration_report: MigrationReport,
    writer_tx: mpsc::Sender<WriterCommand>,
    reader_pool: Arc<Mutex<Vec<Connection>>>,
    reader_semaphore: Arc<Semaphore>,
}

impl StorageDb {
    pub fn open(cfg: StorageConfig) -> Result<Self, StorageError> {
        let is_in_memory = is_memory_path(&cfg.db_path);
        if !is_in_memory {
            if let Some(parent) = cfg.db_path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
        }

        let mut writer_conn = open_configured_connection(&cfg, false)?;
        let migration_report = apply_migrations(&mut writer_conn)?;

        let mut readers = Vec::with_capacity(cfg.reader_pool_size.max(1));
        for _ in 0..cfg.reader_pool_size.max(1) {
            let r_conn = open_configured_connection(&cfg, true)?;
            readers.push(r_conn);
        }

        let (writer_tx, mut writer_rx) =
            mpsc::channel::<WriterCommand>(cfg.writer_queue_capacity.max(1));
        let thread_cfg = cfg.clone();

        std::thread::Builder::new()
            .name("jarvis-sqlite-writer".to_string())
            .spawn(move || {
                while let Some(cmd) = writer_rx.blocking_recv() {
                    match cmd {
                        WriterCommand::Execute(job) => {
                            job(&mut writer_conn, &thread_cfg);
                        }
                        WriterCommand::Checkpoint { truncate, reply } => {
                            let res = run_wal_checkpoint(&writer_conn, truncate);
                            let _ = reply.send(res);
                        }
                        WriterCommand::Shutdown { reply } => {
                            if thread_cfg.enable_wal && !is_memory_path(&thread_cfg.db_path) {
                                let _ = run_wal_checkpoint(&writer_conn, true);
                            }
                            let _ = reply.send(Ok(()));
                            break;
                        }
                    }
                }
                debug!("SQLite dedicated writer thread stopped");
            })
            .map_err(StorageError::Io)?;

        info!(
            db_path = %cfg.db_path.display(),
            schema_version = migration_report.current_version,
            fts5_enabled = migration_report.fts5_enabled,
            readers = cfg.reader_pool_size,
            "StorageDb opened with dedicated writer and bounded reader pool"
        );

        Ok(Self {
            reader_semaphore: Arc::new(Semaphore::new(cfg.reader_pool_size.max(1))),
            reader_pool: Arc::new(Mutex::new(readers)),
            writer_tx,
            migration_report,
            cfg,
        })
    }

    pub fn config(&self) -> &StorageConfig {
        &self.cfg
    }

    pub fn migration_report(&self) -> &MigrationReport {
        &self.migration_report
    }

    /// Выполняет короткую транзакцию записи на выделенном writer-потоке.
    /// Гарантии:
    /// - Очередь bounded (`try_send` возвращает `WriterOverloaded` при переполнении).
    /// - Внутри `f` нет `await` (инвариант N8: никаких HTTP/LLM/подтверждений внутри транзакции).
    /// - Результат отправляется в `oneshot` ТОЛЬКО после успешного `tx.commit()`.
    pub async fn execute_write<F, R>(&self, f: F) -> Result<R, StorageError>
    where
        F: FnOnce(&mut Transaction<'_>) -> Result<R, StorageError> + Send + 'static,
        R: Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel::<Result<R, StorageError>>();

        let job: WriteJob = Box::new(move |conn: &mut Connection, cfg: &StorageConfig| {
            let outcome = (|| -> Result<R, StorageError> {
                let mut tx = conn.transaction()?;
                let value = f(&mut tx)?;
                // Commit строго до отправки результата вызывающему:
                tx.commit()?;
                maybe_enforce_wal_size_limit(conn, cfg);
                Ok(value)
            })();
            let _ = reply_tx.send(outcome);
        });

        self.writer_tx
            .try_send(WriterCommand::Execute(job))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => StorageError::WriterOverloaded {
                    capacity: self.cfg.writer_queue_capacity,
                },
                mpsc::error::TrySendError::Closed(_) => StorageError::WriterClosed,
            })?;

        reply_rx.await.map_err(|_| StorageError::WriterClosed)?
    }

    /// Выполняет чтение через ограниченный пул reader-соединений (`query_only = ON`).
    pub async fn execute_read<F, R>(&self, f: F) -> Result<R, StorageError>
    where
        F: FnOnce(&Connection) -> Result<R, StorageError> + Send + 'static,
        R: Send + 'static,
    {
        let permit = self
            .reader_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| StorageError::WriterClosed)?;

        let pool = Arc::clone(&self.reader_pool);
        let fallback_cfg = self.cfg.clone();

        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let conn = {
                let mut guard = match pool.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                guard.pop()
            };

            let conn = match conn {
                Some(c) => c,
                None => open_configured_connection(&fallback_cfg, true)?,
            };

            let res = f(&conn);

            {
                let mut guard = match pool.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                guard.push(conn);
            }

            res
        })
        .await
        .map_err(|e| StorageError::Conflict(format!("reader task join error: {e}")))?
    }

    pub async fn wal_checkpoint(&self, truncate: bool) -> Result<WalCheckpointStats, StorageError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.writer_tx
            .send(WriterCommand::Checkpoint {
                truncate,
                reply: reply_tx,
            })
            .await
            .map_err(|_| StorageError::WriterClosed)?;
        reply_rx.await.map_err(|_| StorageError::WriterClosed)?
    }

    pub async fn shutdown(&self) -> Result<(), StorageError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .writer_tx
            .send(WriterCommand::Shutdown { reply: reply_tx })
            .await
            .is_err()
        {
            return Ok(());
        }
        reply_rx.await.map_err(|_| StorageError::WriterClosed)?
    }
}

fn is_memory_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s == ":memory:" || s.starts_with("file::memory:")
}

fn open_configured_connection(
    cfg: &StorageConfig,
    read_only: bool,
) -> Result<Connection, StorageError> {
    let flags = if is_memory_path(&cfg.db_path) {
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };

    let conn = Connection::open_with_flags(&cfg.db_path, flags)?;
    conn.busy_timeout(Duration::from_millis(cfg.busy_timeout_ms))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;

    if !read_only && cfg.enable_wal && !is_memory_path(&cfg.db_path) {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "wal_autocheckpoint", cfg.wal_autocheckpoint_pages)?;
    }

    if read_only {
        conn.pragma_update(None, "query_only", "ON")?;
    }

    Ok(conn)
}

fn run_wal_checkpoint(
    conn: &Connection,
    truncate: bool,
) -> Result<WalCheckpointStats, StorageError> {
    let sql = if truncate {
        "PRAGMA wal_checkpoint(TRUNCATE);"
    } else {
        "PRAGMA wal_checkpoint(PASSIVE);"
    };
    let stats = conn.query_row(sql, [], |row| {
        Ok(WalCheckpointStats {
            busy: row.get(0)?,
            log_frames: row.get(1)?,
            checkpointed_frames: row.get(2)?,
        })
    })?;
    Ok(stats)
}

fn wal_file_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

fn maybe_enforce_wal_size_limit(conn: &Connection, cfg: &StorageConfig) {
    if !cfg.enable_wal || is_memory_path(&cfg.db_path) {
        return;
    }
    let wal_path = wal_file_path(&cfg.db_path);
    if let Ok(meta) = fs::metadata(&wal_path) {
        if meta.len() > cfg.max_wal_size_bytes {
            match run_wal_checkpoint(conn, true) {
                Ok(stats) => {
                    debug!(
                        wal_bytes = meta.len(),
                        limit_bytes = cfg.max_wal_size_bytes,
                        ?stats,
                        "WAL exceeded size limit; executed TRUNCATE checkpoint"
                    );
                }
                Err(err) => {
                    warn!(error = %err, "failed to run WAL checkpoint after size threshold");
                }
            }
        }
    }
}