// src/storage/migrations.rs
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{debug, info};

use crate::error::StorageError;

pub struct MigrationSpec {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[MigrationSpec] = &[
    MigrationSpec {
        version: 1,
        name: "0001_initial",
        sql: include_str!("../../migrations/0001_initial.sql"),
    },
    MigrationSpec {
        version: 2,
        name: "0002_wiki_core",
        sql: include_str!("../../migrations/0002_wiki_core.sql"),
    },
    MigrationSpec {
        version: 3,
        name: "0003_wiki_fts5",
        sql: include_str!("../../migrations/0003_wiki_fts5.sql"),
    },
    MigrationSpec {
        version: 4,
        name: "0004_jobs_and_telegram",
        sql: include_str!("../../migrations/0004_jobs_and_telegram.sql"),
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedMigrationRecord {
    pub version: u32,
    pub name: String,
    pub checksum_sha256: String,
    pub applied_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub applied_versions: Vec<u32>,
    pub current_version: u32,
    pub fts5_enabled: bool,
}

pub fn compute_sql_sha256(sql: &str) -> String {
    // Нормализуем CRLF -> LF, чтобы контрольная сумма миграции не зависела от настроек git core.autocrlf на Windows.
    let normalized = sql.replace("\r\n", "\n");
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Проверяет `PRAGMA compile_options` на наличие `ENABLE_FTS5` в собранном rusqlite (bundled).
pub fn check_fts5_enabled(conn: &Connection) -> Result<bool, StorageError> {
    let mut stmt = conn.prepare("PRAGMA compile_options;")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let opt: String = row.get(0)?;
        if opt.eq_ignore_ascii_case("ENABLE_FTS5") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Возвращает полный список опций компиляции SQLite (для диагностики и `COMPATIBILITY.md`).
pub fn list_sqlite_compile_options(conn: &Connection) -> Result<Vec<String>, StorageError> {
    let mut stmt = conn.prepare("PRAGMA compile_options;")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Применяет все неприменённые миграции и проверяет контрольные суммы уже применённых (ADR-0001).
pub fn apply_migrations(conn: &mut Connection) -> Result<MigrationReport, StorageError> {
    let fts5_enabled = check_fts5_enabled(conn)?;
    if !fts5_enabled {
        return Err(StorageError::MissingCompileOption(
            "ENABLE_FTS5".to_string(),
        ));
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_metadata (
            version INTEGER PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            checksum_sha256 TEXT NOT NULL,
            applied_at TEXT NOT NULL
        ) STRICT;",
    )?;

    let mut applied_versions = Vec::new();
    let mut current_version = 0u32;

    for spec in MIGRATIONS {
        let expected_checksum = compute_sql_sha256(spec.sql);

        let existing: Option<(String, String)> = conn
            .query_row(
                "SELECT name, checksum_sha256 FROM schema_metadata WHERE version = ?1",
                [spec.version],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        if let Some((_name, stored_checksum)) = existing {
            if stored_checksum != expected_checksum {
                return Err(StorageError::MigrationChecksumMismatch {
                    version: spec.version,
                    expected: expected_checksum,
                    actual: stored_checksum,
                });
            }
            debug!(
                version = spec.version,
                name = spec.name,
                "migration already applied and checksum verified"
            );
            current_version = current_version.max(spec.version);
            continue;
        }

        let tx = conn.transaction()?;
        tx.execute_batch(spec.sql)?;
        let now_str = jiff::Timestamp::now().to_string();
        tx.execute(
            "INSERT INTO schema_metadata (version, name, checksum_sha256, applied_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![spec.version, spec.name, expected_checksum, now_str],
        )?;
        tx.pragma_update(None, "user_version", spec.version)?;
        tx.commit()?;

        info!(
            version = spec.version,
            name = spec.name,
            "applied SQLite migration"
        );
        applied_versions.push(spec.version);
        current_version = current_version.max(spec.version);
    }

    Ok(MigrationReport {
        applied_versions,
        current_version,
        fts5_enabled,
    })
}

pub fn list_applied_migrations(
    conn: &Connection,
) -> Result<Vec<AppliedMigrationRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT version, name, checksum_sha256, applied_at
         FROM schema_metadata
         ORDER BY version ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(AppliedMigrationRecord {
            version: row.get(0)?,
            name: row.get(1)?,
            checksum_sha256: row.get(2)?,
            applied_at: row.get(3)?,
        })
    })?;
    let mut records = Vec::new();
    for r in rows {
        records.push(r?);
    }
    Ok(records)
}