// src/wiki/repository.rs
use std::collections::BTreeSet;

use jiff::Timestamp;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use uuid::Uuid;

use crate::error::StorageError;
use crate::skills::types::VerificationState;
use crate::wiki::models::{
    CheckpointId, Claim, ClaimEvidence, ClaimId, CompilationCheckpoint, CompilationJob,
    CompilationJobId, CompilationJobStatus, EvidenceLinkMethod, EvidenceRole, FragmentId,
    FragmentLocator, FreshnessStatus, Page, PageId, PageRevision, PipelineStage,
    PrivacyClassification, Relation, RelationId, RevisionId, SnapshotId, SourceFragment, SourceId,
    SourceKind, SourceSnapshot, SummaryDependency, SummaryDependencyId, SyncConflict,
    SyncConflictId, VerificationBasis,
};
use crate::wiki::provenance::{
    endpoint_kind_from_str, endpoint_kind_to_str, relation_type_from_str, relation_type_to_str,
    validate_and_normalize_relation, verification_state_from_str, verification_state_to_str,
};

/// Находит существующий `Source` по `origin_uri` или создаёт новый.
pub fn upsert_source_tx(
    tx: &mut Transaction<'_>,
    kind: SourceKind,
    origin_uri: &str,
    title: Option<&str>,
    privacy: PrivacyClassification,
) -> Result<SourceId, StorageError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT source_id FROM wiki_sources WHERE origin_uri = ?1",
            [origin_uri],
            |r| r.get(0),
        )
        .optional()?;

    if let Some(id_str) = existing {
        let id = SourceId::parse_str(&id_str)
            .map_err(|e| StorageError::Conflict(format!("invalid source_id UUID in DB: {e}")))?;
        return Ok(id);
    }

    let source_id = SourceId::new_v7();
    let now_str = Timestamp::now().to_string();
    tx.execute(
        "INSERT INTO wiki_sources (source_id, kind, origin_uri, title, privacy, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            source_id.to_string(),
            kind.as_str(),
            origin_uri,
            title,
            privacy.as_str(),
            now_str
        ],
    )?;
    Ok(source_id)
}

/// Вставляет `SourceSnapshot` или возвращает уже существующий снимок с тем же `(source_id, content_hash, parser_version)`.
/// Возвращает `(SourceSnapshot, deduplicated: bool)`.
pub fn insert_or_get_snapshot_tx(
    tx: &mut Transaction<'_>,
    candidate: &SourceSnapshot,
) -> Result<(SourceSnapshot, bool), StorageError> {
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT snapshot_id, fetched_at FROM wiki_source_snapshots
             WHERE source_id = ?1 AND content_hash = ?2 AND parser_version = ?3",
            params![
                candidate.source_id.to_string(),
                candidate.content_hash,
                candidate.parser_version
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    if let Some((snap_id_str, fetched_str)) = existing {
        let snap_id = SnapshotId::parse_str(&snap_id_str)
            .map_err(|e| StorageError::Conflict(format!("invalid snapshot_id UUID: {e}")))?;
        let fetched_at = fetched_str
            .parse::<Timestamp>()
            .unwrap_or(candidate.fetched_at);
        let mut stored = candidate.clone();
        stored.snapshot_id = snap_id;
        stored.fetched_at = fetched_at;
        return Ok((stored, true));
    }

    tx.execute(
        "INSERT INTO wiki_source_snapshots (
            snapshot_id, source_id, kind, origin_uri, fetched_at,
            published_at, updated_at, content_hash, raw_content,
            parser_version, access_scope, privacy, contains_prompt_injection_signals, is_redacted
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0)",
        params![
            candidate.snapshot_id.to_string(),
            candidate.source_id.to_string(),
            candidate.kind.as_str(),
            candidate.origin_uri,
            candidate.fetched_at.to_string(),
            candidate.published_at,
            candidate.updated_at,
            candidate.content_hash,
            candidate.raw_content,
            candidate.parser_version,
            candidate.access_scope,
            candidate.privacy.as_str(),
            i32::from(candidate.contains_prompt_injection_signals),
        ],
    )?;

    Ok((candidate.clone(), false))
}

/// Вставляет `SourceFragment` или возвращает уже существующий при совпадении `(snapshot_id, byte_start, byte_end, fragment_hash)`.
pub fn insert_or_get_fragment_tx(
    tx: &mut Transaction<'_>,
    candidate: &SourceFragment,
) -> Result<SourceFragment, StorageError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT fragment_id FROM wiki_source_fragments
             WHERE snapshot_id = ?1 AND byte_start = ?2 AND byte_end = ?3 AND fragment_hash = ?4",
            params![
                candidate.snapshot_id.to_string(),
                candidate.locator.byte_start as i64,
                candidate.locator.byte_end as i64,
                candidate.fragment_hash
            ],
            |r| r.get(0),
        )
        .optional()?;

    if let Some(fid_str) = existing {
        let fid = FragmentId::parse_str(&fid_str)
            .map_err(|e| StorageError::Conflict(format!("invalid fragment_id UUID: {e}")))?;
        let mut stored = candidate.clone();
        stored.fragment_id = fid;
        return Ok(stored);
    }

    tx.execute(
        "INSERT INTO wiki_source_fragments (
            fragment_id, snapshot_id, exact_text, byte_start, byte_end, section_anchor, fragment_hash
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            candidate.fragment_id.to_string(),
            candidate.snapshot_id.to_string(),
            candidate.exact_text,
            candidate.locator.byte_start as i64,
            candidate.locator.byte_end as i64,
            candidate.locator.section_anchor,
            candidate.fragment_hash
        ],
    )?;

    Ok(candidate.clone())
}

/// Упрощённый детерминированный поиск затронутых страниц (Стадия 3 в части 2A, п. 5).
pub fn find_affected_pages_simplified(
    conn: &Connection,
    target_page_id: Option<PageId>,
    target_slug: &str,
    target_title: &str,
    aliases: &[String],
    raw_content: &str,
) -> Result<Vec<PageId>, StorageError> {
    let mut found = BTreeSet::new();

    if let Some(pid) = target_page_id {
        let exists: Option<String> = conn
            .query_row(
                "SELECT page_id FROM wiki_pages WHERE page_id = ?1 AND is_deleted = 0",
                [pid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            found.insert(pid);
        }
    }

    let slug_lower = target_slug.trim().to_lowercase();
    if !slug_lower.is_empty() {
        let by_slug: Option<String> = conn
            .query_row(
                "SELECT page_id FROM wiki_pages WHERE lower(slug) = ?1 AND is_deleted = 0",
                [&slug_lower],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(s) = by_slug {
            if let Ok(pid) = PageId::parse_str(&s) {
                found.insert(pid);
            }
        }
    }

    for alias in aliases
        .iter()
        .map(|s| s.as_str())
        .chain(std::iter::once(target_title))
    {
        let key = alias.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        let by_alias: Option<String> = conn
            .query_row(
                "SELECT page_id FROM wiki_page_aliases WHERE alias_lower = ?1",
                [&key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(s) = by_alias {
            if let Ok(pid) = PageId::parse_str(&s) {
                found.insert(pid);
            }
        }
    }

    let content_lower = raw_content.to_lowercase();
    let title_lower = target_title.trim().to_lowercase();

    let mut stmt = conn.prepare(
        "SELECT p.page_id, p.title, COALESCE(r.markdown_body, '')
         FROM wiki_pages p
         LEFT JOIN wiki_page_revisions r ON p.current_revision_id = r.revision_id
         WHERE p.is_deleted = 0",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;

    for row in rows {
        let (pid_str, page_title, body) = row?;
        let page_title_lower = page_title.trim().to_lowercase();
        let body_lower = body.to_lowercase();

        let matches_title =
            !page_title_lower.is_empty() && content_lower.contains(&page_title_lower);
        let matches_body = !title_lower.is_empty() && body_lower.contains(&title_lower);

        if matches_title || matches_body {
            if let Ok(pid) = PageId::parse_str(&pid_str) {
                found.insert(pid);
            }
        }
    }

    Ok(found.into_iter().collect())
}

/// Читает страницу по `page_id`.
pub fn get_page(conn: &Connection, page_id: PageId) -> Result<Option<Page>, StorageError> {
    conn.query_row(
        "SELECT page_id, slug, title, aliases_json, is_summary_page, is_stale_summary,
                current_revision_id, current_revision_number, markdown_rel_path,
                last_exported_hash, privacy, is_deleted, created_at, updated_at
         FROM wiki_pages
         WHERE page_id = ?1",
        [page_id.to_string()],
        |r| {
            let pid_str: String = r.get(0)?;
            let aliases_json: String = r.get(3)?;
            let is_summary: i32 = r.get(4)?;
            let is_stale: i32 = r.get(5)?;
            let rev_id_opt: Option<String> = r.get(6)?;
            let rev_num: i64 = r.get(7)?;
            let privacy_str: String = r.get(10)?;
            let is_del: i32 = r.get(11)?;
            let created_str: String = r.get(12)?;
            let updated_str: String = r.get(13)?;

            Ok(Page {
                page_id: PageId::parse_str(&pid_str).unwrap_or(page_id),
                slug: r.get(1)?,
                title: r.get(2)?,
                aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                is_summary_page: is_summary != 0,
                is_stale_summary: is_stale != 0,
                current_revision_id: rev_id_opt.and_then(|s| RevisionId::parse_str(&s).ok()),
                current_revision_number: rev_num as u64,
                markdown_rel_path: r.get(8)?,
                last_exported_hash: r.get(9)?,
                privacy: PrivacyClassification::from_str(&privacy_str)
                    .unwrap_or(PrivacyClassification::Standard),
                is_deleted: is_del != 0,
                created_at: created_str.parse().unwrap_or_else(|_| Timestamp::now()),
                updated_at: updated_str.parse().unwrap_or_else(|_| Timestamp::now()),
            })
        },
    )
    .optional()
    .map_err(StorageError::Sqlite)
}

/// Читает принятую или кандидатную ревизию по `revision_id`.
pub fn get_page_revision(
    conn: &Connection,
    revision_id: RevisionId,
) -> Result<Option<PageRevision>, StorageError> {
    conn.query_row(
        "SELECT revision_id, page_id, revision_number, base_revision_number,
                title, markdown_body, content_hash, schema_version,
                accepted, created_by_job_id, created_at
         FROM wiki_page_revisions
         WHERE revision_id = ?1",
        [revision_id.to_string()],
        |r| {
            let rid_str: String = r.get(0)?;
            let pid_str: String = r.get(1)?;
            let rev_num: i64 = r.get(2)?;
            let base_opt: Option<i64> = r.get(3)?;
            let schema_ver: u32 = r.get(7)?;
            let accepted_int: i32 = r.get(8)?;
            let job_opt: Option<String> = r.get(9)?;
            let created_str: String = r.get(10)?;

            Ok(PageRevision {
                revision_id: RevisionId::parse_str(&rid_str).unwrap_or(revision_id),
                page_id: PageId::parse_str(&pid_str).unwrap_or_else(|_| PageId::new_v7()),
                revision_number: rev_num as u64,
                base_revision_number: base_opt.map(|n| n as u64),
                title: r.get(4)?,
                markdown_body: r.get(5)?,
                content_hash: r.get(6)?,
                schema_version: schema_ver,
                accepted: accepted_int != 0,
                created_by_job_id: job_opt.and_then(|s| CompilationJobId::parse_str(&s).ok()),
                created_at: created_str.parse().unwrap_or_else(|_| Timestamp::now()),
            })
        },
    )
    .optional()
    .map_err(StorageError::Sqlite)
}

/// Создаёт или находит задание `CompilationJob` по `idempotency_key`.
pub fn get_or_create_compilation_job_tx(
    tx: &mut Transaction<'_>,
    idempotency_key: &str,
) -> Result<CompilationJob, StorageError> {
    let existing = tx
        .query_row(
            "SELECT job_id, idempotency_key, status, current_stage, source_snapshot_id,
                    error_message, created_at, updated_at
             FROM wiki_compilation_jobs
             WHERE idempotency_key = ?1",
            [idempotency_key],
            |r| {
                let jid_str: String = r.get(0)?;
                let status_str: String = r.get(2)?;
                let stage_num: u8 = r.get(3)?;
                let snap_opt: Option<String> = r.get(4)?;
                let err_opt: Option<String> = r.get(5)?;
                let created_str: String = r.get(6)?;
                let updated_str: String = r.get(7)?;

                let status = match status_str.as_str() {
                    "completed" => CompilationJobStatus::Completed,
                    "failed" => CompilationJobStatus::Failed,
                    "cancelled" => CompilationJobStatus::Cancelled,
                    "conflict_blocked" => CompilationJobStatus::ConflictBlocked,
                    _ => CompilationJobStatus::Running,
                };

                Ok(CompilationJob {
                    job_id: CompilationJobId::parse_str(&jid_str)
                        .unwrap_or_else(|_| CompilationJobId::new_v7()),
                    idempotency_key: r.get(1)?,
                    status,
                    current_stage: u8_to_stage(stage_num),
                    source_snapshot_id: snap_opt.and_then(|s| SnapshotId::parse_str(&s).ok()),
                    error_message: err_opt,
                    created_at: created_str.parse().unwrap_or_else(|_| Timestamp::now()),
                    updated_at: updated_str.parse().unwrap_or_else(|_| Timestamp::now()),
                })
            },
        )
        .optional()?;

    if let Some(job) = existing {
        return Ok(job);
    }

    let now = Timestamp::now();
    let now_str = now.to_string();
    let job = CompilationJob {
        job_id: CompilationJobId::new_v7(),
        idempotency_key: idempotency_key.to_string(),
        status: CompilationJobStatus::Running,
        current_stage: PipelineStage::Stage1ReceiveSource,
        source_snapshot_id: None,
        error_message: None,
        created_at: now,
        updated_at: now,
    };

    tx.execute(
        "INSERT INTO wiki_compilation_jobs (
            job_id, idempotency_key, status, current_stage, source_snapshot_id,
            error_message, created_at, updated_at
        ) VALUES (?1, ?2, 'running', 1, NULL, NULL, ?3, ?3)",
        params![job.job_id.to_string(), job.idempotency_key, now_str],
    )?;

    Ok(job)
}

/// Читает сохранённый чекпоинт стадии, если он уже был выполнен ранее.
pub fn get_checkpoint(
    conn: &Connection,
    job_id: CompilationJobId,
    stage: PipelineStage,
) -> Result<Option<CompilationCheckpoint>, StorageError> {
    conn.query_row(
        "SELECT checkpoint_id, job_id, stage, step_idempotency_key,
                input_versions_json, stage_output_json, completed_at
         FROM wiki_compilation_checkpoints
         WHERE job_id = ?1 AND stage = ?2",
        params![job_id.to_string(), stage as u8],
        |r| {
            let cid_str: String = r.get(0)?;
            let completed_str: String = r.get(6)?;
            Ok(CompilationCheckpoint {
                checkpoint_id: CheckpointId::parse_str(&cid_str)
                    .unwrap_or_else(|_| CheckpointId::new_v7()),
                job_id,
                stage,
                step_idempotency_key: r.get(3)?,
                input_versions_json: r.get(4)?,
                stage_output_json: r.get(5)?,
                completed_at: completed_str.parse().unwrap_or_else(|_| Timestamp::now()),
            })
        },
    )
    .optional()
    .map_err(StorageError::Sqlite)
}

/// Записывает чекпоинт завершённой стадии конвейера и продвигает `current_stage` задания.
pub fn save_checkpoint_tx(
    tx: &mut Transaction<'_>,
    job_id: CompilationJobId,
    stage: PipelineStage,
    step_idempotency_key: &str,
    input_versions_json: &str,
    stage_output_json: &str,
    snapshot_id: Option<SnapshotId>,
) -> Result<CompilationCheckpoint, StorageError> {
    let now = Timestamp::now();
    let now_str = now.to_string();
    let checkpoint_id = CheckpointId::new_v7();

    tx.execute(
        "INSERT INTO wiki_compilation_checkpoints (
            checkpoint_id, job_id, stage, step_idempotency_key,
            input_versions_json, stage_output_json, completed_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT(job_id, stage) DO UPDATE SET
            stage_output_json = excluded.stage_output_json,
            completed_at = excluded.completed_at",
        params![
            checkpoint_id.to_string(),
            job_id.to_string(),
            stage as u8,
            step_idempotency_key,
            input_versions_json,
            stage_output_json,
            now_str
        ],
    )?;

    tx.execute(
        "UPDATE wiki_compilation_jobs
         SET current_stage = ?2,
             source_snapshot_id = COALESCE(?3, source_snapshot_id),
             updated_at = ?4
         WHERE job_id = ?1",
        params![
            job_id.to_string(),
            stage as u8,
            snapshot_id.map(|s| s.to_string()),
            now_str
        ],
    )?;

    Ok(CompilationCheckpoint {
        checkpoint_id,
        job_id,
        stage,
        step_idempotency_key: step_idempotency_key.to_string(),
        input_versions_json: input_versions_json.to_string(),
        stage_output_json: stage_output_json.to_string(),
        completed_at: now,
    })
}

pub fn update_job_status_tx(
    tx: &mut Transaction<'_>,
    job_id: CompilationJobId,
    status: CompilationJobStatus,
    error_message: Option<&str>,
) -> Result<(), StorageError> {
    let status_str = match status {
        CompilationJobStatus::Running => "running",
        CompilationJobStatus::Completed => "completed",
        CompilationJobStatus::Failed => "failed",
        CompilationJobStatus::Cancelled => "cancelled",
        CompilationJobStatus::ConflictBlocked => "conflict_blocked",
    };
    let now_str = Timestamp::now().to_string();
    tx.execute(
        "UPDATE wiki_compilation_jobs
         SET status = ?2, error_message = ?3, updated_at = ?4
         WHERE job_id = ?1",
        params![job_id.to_string(), status_str, error_message, now_str],
    )?;
    Ok(())
}

/// Записывает утверждение (`Claim`) и его связь с фрагментом (`ClaimEvidence`).
pub fn insert_claim_and_evidence_tx(
    tx: &mut Transaction<'_>,
    claim: &Claim,
    evidence: &ClaimEvidence,
) -> Result<(), StorageError> {
    let basis_json = serde_json::to_string(&claim.verification_basis)
        .map_err(|e| StorageError::Conflict(format!("failed to serialize VerificationBasis: {e}")))?;

    tx.execute(
        "INSERT INTO wiki_claims (
            claim_id, page_id, revision_id, text, subject, scope,
            observed_at, valid_from, valid_to, provenance_summary,
            supersedes_claim_id, verification_status, verification_basis_json,
            freshness_status, produced_by_llm
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            claim.claim_id.to_string(),
            claim.page_id.to_string(),
            claim.revision_id.to_string(),
            claim.text,
            claim.subject,
            claim.scope,
            claim.observed_at.to_string(),
            claim.valid_from,
            claim.valid_to,
            claim.provenance_summary,
            claim.supersedes_claim_id.map(|c| c.to_string()),
            verification_state_to_str(claim.verification_status),
            basis_json,
            claim.freshness_status.as_str(),
            i32::from(claim.produced_by_llm),
        ],
    )?;

    let role_str = match evidence.role {
        EvidenceRole::Supports => "supports",
        EvidenceRole::Contradicts => "contradicts",
        EvidenceRole::Mentions => "mentions",
    };
    let method_str = match evidence.method {
        EvidenceLinkMethod::DeterministicInput => "deterministic_input",
        EvidenceLinkMethod::ExactQuoteMatch => "exact_quote_match",
        EvidenceLinkMethod::ManualCurated => "manual_curated",
    };

    tx.execute(
        "INSERT INTO wiki_claim_evidence (
            evidence_id, claim_id, fragment_id, role, method, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(claim_id, fragment_id, role) DO NOTHING",
        params![
            evidence.evidence_id.to_string(),
            evidence.claim_id.to_string(),
            evidence.fragment_id.to_string(),
            role_str,
            method_str,
            evidence.created_at.to_string()
        ],
    )?;

    if let Some(old_claim_id) = claim.supersedes_claim_id {
        tx.execute(
            "UPDATE wiki_claims
             SET freshness_status = 'superseded'
             WHERE claim_id = ?1",
            [old_claim_id.to_string()],
        )?;
        insert_relation_tx(
            tx,
            crate::wiki::models::RelationType::Supersedes,
            crate::wiki::models::RelationEndpointKind::Claim,
            claim.claim_id.0,
            crate::wiki::models::RelationEndpointKind::Claim,
            old_claim_id.0,
        )?;
    }

    if evidence.role == EvidenceRole::Contradicts {
        let mut stmt = tx.prepare(
            "SELECT claim_id FROM wiki_claims
             WHERE page_id = ?1 AND lower(subject) = lower(?2) AND claim_id != ?3
               AND freshness_status = 'current'",
        )?;
        let rows = stmt.query_map(
            params![
                claim.page_id.to_string(),
                claim.subject,
                claim.claim_id.to_string()
            ],
            |r| r.get::<_, String>(0),
        )?;
        let mut prior_ids = Vec::new();
        for r in rows {
            prior_ids.push(r?);
        }
        drop(stmt);

        for prior_str in prior_ids {
            tx.execute(
                "UPDATE wiki_claims
                 SET verification_status = 'disputed'
                 WHERE claim_id = ?1",
                [&prior_str],
            )?;
            if let Ok(prior_uuid) = Uuid::parse_str(&prior_str) {
                insert_relation_tx(
                    tx,
                    crate::wiki::models::RelationType::Contradicts,
                    crate::wiki::models::RelationEndpointKind::Claim,
                    claim.claim_id.0,
                    crate::wiki::models::RelationEndpointKind::Claim,
                    prior_uuid,
                )?;
            }
        }
    }

    Ok(())
}

/// Читает все утверждения (`Claim`) для страницы.
pub fn list_claims_for_page(conn: &Connection, page_id: PageId) -> Result<Vec<Claim>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT claim_id, page_id, revision_id, text, subject, scope,
                observed_at, valid_from, valid_to, provenance_summary,
                supersedes_claim_id, verification_status, verification_basis_json,
                freshness_status, produced_by_llm
         FROM wiki_claims
         WHERE page_id = ?1
         ORDER BY observed_at ASC",
    )?;
    let rows = stmt.query_map([page_id.to_string()], |r| {
        let cid_str: String = r.get(0)?;
        let pid_str: String = r.get(1)?;
        let rid_str: String = r.get(2)?;
        let obs_str: String = r.get(6)?;
        let sup_opt: Option<String> = r.get(10)?;
        let ver_str: String = r.get(11)?;
        let basis_json: String = r.get(12)?;
        let fresh_str: String = r.get(13)?;
        let llm_int: i32 = r.get(14)?;

        Ok(Claim {
            claim_id: ClaimId::parse_str(&cid_str).unwrap_or_else(|_| ClaimId::new_v7()),
            page_id: PageId::parse_str(&pid_str).unwrap_or(page_id),
            revision_id: RevisionId::parse_str(&rid_str).unwrap_or_else(|_| RevisionId::new_v7()),
            text: r.get(3)?,
            subject: r.get(4)?,
            scope: r.get(5)?,
            observed_at: obs_str.parse().unwrap_or_else(|_| Timestamp::now()),
            valid_from: r.get(7)?,
            valid_to: r.get(8)?,
            provenance_summary: r.get(9)?,
            supersedes_claim_id: sup_opt.and_then(|s| ClaimId::parse_str(&s).ok()),
            verification_status: verification_state_from_str(&ver_str)
                .unwrap_or(VerificationState::Unverified),
            verification_basis: serde_json::from_str(&basis_json)
                .unwrap_or(VerificationBasis::None),
            freshness_status: FreshnessStatus::from_str(&fresh_str)
                .unwrap_or(FreshnessStatus::Unknown),
            produced_by_llm: llm_int != 0,
        })
    })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Нормализует и сохраняет связь `Relation` без дублей.
pub fn insert_relation_tx(
    tx: &mut Transaction<'_>,
    relation_type: crate::wiki::models::RelationType,
    source_kind: crate::wiki::models::RelationEndpointKind,
    source_id: Uuid,
    target_kind: crate::wiki::models::RelationEndpointKind,
    target_id: Uuid,
) -> Result<Relation, StorageError> {
    let (norm_type, norm_src_kind, norm_src_id, norm_dst_kind, norm_dst_id) =
        validate_and_normalize_relation(relation_type, source_kind, source_id, target_kind, target_id)?;

    let now = Timestamp::now();
    let relation_id = RelationId::new_v7();

    tx.execute(
        "INSERT INTO wiki_relations (
            relation_id, relation_type, source_kind, source_id, target_kind, target_id, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT(relation_type, source_kind, source_id, target_kind, target_id) DO NOTHING",
        params![
            relation_id.to_string(),
            relation_type_to_str(norm_type),
            endpoint_kind_to_str(norm_src_kind),
            norm_src_id.to_string(),
            endpoint_kind_to_str(norm_dst_kind),
            norm_dst_id.to_string(),
            now.to_string()
        ],
    )?;

    Ok(Relation {
        relation_id,
        relation_type: norm_type,
        source_kind: norm_src_kind,
        source_id: norm_src_id,
        target_kind: norm_dst_kind,
        target_id: norm_dst_id,
        created_at: now,
    })
}

/// Читает все связи `Relation` в хранилище.
pub fn list_all_relations(conn: &Connection) -> Result<Vec<Relation>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT relation_id, relation_type, source_kind, source_id, target_kind, target_id, created_at
         FROM wiki_relations
         ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let rid_str: String = r.get(0)?;
        let rtype_str: String = r.get(1)?;
        let sk_str: String = r.get(2)?;
        let sid_str: String = r.get(3)?;
        let tk_str: String = r.get(4)?;
        let tid_str: String = r.get(5)?;
        let created_str: String = r.get(6)?;

        Ok(Relation {
            relation_id: RelationId::parse_str(&rid_str).unwrap_or_else(|_| RelationId::new_v7()),
            relation_type: relation_type_from_str(&rtype_str)
                .unwrap_or(crate::wiki::models::RelationType::RelatedTo),
            source_kind: endpoint_kind_from_str(&sk_str)
                .unwrap_or(crate::wiki::models::RelationEndpointKind::Page),
            source_id: Uuid::parse_str(&sid_str).unwrap_or_else(|_| Uuid::nil()),
            target_kind: endpoint_kind_from_str(&tk_str)
                .unwrap_or(crate::wiki::models::RelationEndpointKind::Page),
            target_id: Uuid::parse_str(&tid_str).unwrap_or_else(|_| Uuid::nil()),
            created_at: created_str.parse().unwrap_or_else(|_| Timestamp::now()),
        })
    })?;

    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Регистрирует зависимость материализованной сводки от конкретной ревизии страницы-источника (п. 7).
pub fn register_summary_dependency_tx(
    tx: &mut Transaction<'_>,
    summary_page_id: PageId,
    summary_revision_number: u64,
    source_page_id: PageId,
    required_source_revision_number: u64,
) -> Result<SummaryDependency, StorageError> {
    let dep_id = SummaryDependencyId::new_v7();
    let now = Timestamp::now();
    let now_str = now.to_string();

    tx.execute(
        "INSERT INTO wiki_summary_dependencies (
            dependency_id, summary_page_id, summary_revision_number,
            source_page_id, required_source_revision_number, is_stale, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)
        ON CONFLICT(summary_page_id, source_page_id) DO UPDATE SET
            summary_revision_number = excluded.summary_revision_number,
            required_source_revision_number = excluded.required_source_revision_number,
            is_stale = 0,
            updated_at = excluded.updated_at",
        params![
            dep_id.to_string(),
            summary_page_id.to_string(),
            summary_revision_number as i64,
            source_page_id.to_string(),
            required_source_revision_number as i64,
            now_str
        ],
    )?;

    Ok(SummaryDependency {
        dependency_id: dep_id,
        summary_page_id,
        summary_revision_number,
        source_page_id,
        required_source_revision_number,
        is_stale: false,
        updated_at: now,
    })
}

/// Помечает существующие зависимые сводки `stale` в той же транзакции, где принимается новая ревизия `source_page_id`.
pub fn invalidate_dependent_summaries_tx(
    tx: &mut Transaction<'_>,
    source_page_id: PageId,
    new_source_revision_number: u64,
) -> Result<Vec<PageId>, StorageError> {
    let src_id_str = source_page_id.to_string();
    let now_str = Timestamp::now().to_string();

    let mut summary_ids = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT summary_page_id FROM wiki_summary_dependencies
             WHERE source_page_id = ?1 AND required_source_revision_number < ?2",
        )?;
        let rows = stmt.query_map(
            params![src_id_str, new_source_revision_number as i64],
            |r| r.get::<_, String>(0),
        )?;
        for r in rows {
            let s = r?;
            if let Ok(pid) = PageId::parse_str(&s) {
                summary_ids.push(pid);
            }
        }
    }

    if summary_ids.is_empty() {
        return Ok(Vec::new());
    }

    tx.execute(
        "UPDATE wiki_summary_dependencies
         SET is_stale = 1, updated_at = ?3
         WHERE source_page_id = ?1 AND required_source_revision_number < ?2",
        params![src_id_str, new_source_revision_number as i64, now_str],
    )?;

    for sum_id in &summary_ids {
        tx.execute(
            "UPDATE wiki_pages
             SET is_stale_summary = 1, updated_at = ?2
             WHERE page_id = ?1",
            params![sum_id.to_string(), now_str],
        )?;
    }

    Ok(summary_ids)
}

/// Записывает конфликт синхронизации или базовой ревизии (`SyncConflict`) без затирания данных.
pub fn insert_sync_conflict_tx(
    tx: &mut Transaction<'_>,
    page_id: PageId,
    expected_base_revision: u64,
    actual_db_revision: u64,
    local_disk_hash: Option<String>,
    conflict_reason: &str,
    competing_markdown: &str,
) -> Result<SyncConflict, StorageError> {
    let conflict_id = SyncConflictId::new_v7();
    let now = Timestamp::now();
    tx.execute(
        "INSERT INTO wiki_sync_conflicts (
            conflict_id, page_id, expected_base_revision, actual_db_revision,
            local_disk_hash, conflict_reason, competing_markdown, resolved, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)",
        params![
            conflict_id.to_string(),
            page_id.to_string(),
            expected_base_revision as i64,
            actual_db_revision as i64,
            local_disk_hash,
            conflict_reason,
            competing_markdown,
            now.to_string()
        ],
    )?;

    Ok(SyncConflict {
        conflict_id,
        page_id,
        expected_base_revision,
        actual_db_revision,
        local_disk_hash,
        conflict_reason: conflict_reason.to_string(),
        competing_markdown: competing_markdown.to_string(),
        resolved: false,
        created_at: now,
    })
}

/// Читает неразрешённые конфликты для страницы.
pub fn list_unresolved_conflicts(
    conn: &Connection,
    page_id: PageId,
) -> Result<Vec<SyncConflict>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT conflict_id, page_id, expected_base_revision, actual_db_revision,
                local_disk_hash, conflict_reason, competing_markdown, resolved, created_at
         FROM wiki_sync_conflicts
         WHERE page_id = ?1 AND resolved = 0
         ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map([page_id.to_string()], |r| {
        let cid_str: String = r.get(0)?;
        let exp: i64 = r.get(2)?;
        let act: i64 = r.get(3)?;
        let res_int: i32 = r.get(7)?;
        let created_str: String = r.get(8)?;
        Ok(SyncConflict {
            conflict_id: SyncConflictId::parse_str(&cid_str)
                .unwrap_or_else(|_| SyncConflictId::new_v7()),
            page_id,
            expected_base_revision: exp as u64,
            actual_db_revision: act as u64,
            local_disk_hash: r.get(4)?,
            conflict_reason: r.get(5)?,
            competing_markdown: r.get(6)?,
            resolved: res_int != 0,
            created_at: created_str.parse().unwrap_or_else(|_| Timestamp::now()),
        })
    })?;

    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_fragment(
    conn: &Connection,
    fragment_id: FragmentId,
) -> Result<Option<SourceFragment>, StorageError> {
    conn.query_row(
        "SELECT fragment_id, snapshot_id, exact_text, byte_start, byte_end, section_anchor, fragment_hash
         FROM wiki_source_fragments
         WHERE fragment_id = ?1",
        [fragment_id.to_string()],
        |r| {
            let fid_str: String = r.get(0)?;
            let sid_str: String = r.get(1)?;
            let b_start: i64 = r.get(3)?;
            let b_end: i64 = r.get(4)?;
            Ok(SourceFragment {
                fragment_id: FragmentId::parse_str(&fid_str).unwrap_or(fragment_id),
                snapshot_id: SnapshotId::parse_str(&sid_str)
                    .unwrap_or_else(|_| SnapshotId::new_v7()),
                exact_text: r.get(2)?,
                locator: FragmentLocator {
                    byte_start: b_start as usize,
                    byte_end: b_end as usize,
                    section_anchor: r.get(5)?,
                },
                fragment_hash: r.get(6)?,
            })
        },
    )
    .optional()
    .map_err(StorageError::Sqlite)
}

fn u8_to_stage(v: u8) -> PipelineStage {
    match v {
        1 => PipelineStage::Stage1ReceiveSource,
        2 => PipelineStage::Stage2SnapshotHashDedup,
        3 => PipelineStage::Stage3FindAffectedPages,
        4 => PipelineStage::Stage4ExtractCandidateClaims,
        5 => PipelineStage::Stage5AnalyzeContradictionsAndFreshness,
        6 => PipelineStage::Stage6PrepareStagedPatch,
        7 => PipelineStage::Stage7VerifyLinksProvenanceSchema,
        8 => PipelineStage::Stage8CommitAcceptedRevision,
        _ => PipelineStage::Stage9IndexesAndOutboxPublish,
    }
}

// ────────────────────────────────────────────────────────
// ЗАПРОСЫ ЧАСТИ 2B: ИМПОРТ MARKDOWN, ПЕРЕИМЕНОВАНИЯ, СВОДКИ
// ────────────────────────────────────────────────────────

/// Читает все неудалённые страницы Wiki (`is_deleted = 0`).
pub fn list_active_pages(conn: &Connection) -> Result<Vec<Page>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT page_id FROM wiki_pages
         WHERE is_deleted = 0
         ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut ids = Vec::new();
    for row in rows {
        let s = row?;
        if let Ok(pid) = PageId::parse_str(&s) {
            ids.push(pid);
        }
    }
    drop(stmt);

    let mut pages = Vec::with_capacity(ids.len());
    for pid in ids {
        if let Some(p) = get_page(conn, pid)? {
            pages.push(p);
        }
    }
    Ok(pages)
}

/// Читает страницу по `slug` (регистронезависимо).
pub fn get_page_by_slug(conn: &Connection, slug: &str) -> Result<Option<Page>, StorageError> {
    let pid_opt: Option<String> = conn
        .query_row(
            "SELECT page_id FROM wiki_pages WHERE lower(slug) = lower(?1) AND is_deleted = 0",
            [slug.trim()],
            |r| r.get(0),
        )
        .optional()?;
    match pid_opt {
        Some(s) => {
            let pid = PageId::parse_str(&s)
                .map_err(|e| StorageError::Conflict(format!("invalid page_id UUID: {e}")))?;
            get_page(conn, pid)
        }
        None => Ok(None),
    }
}

/// Обновляет относительный путь файла Markdown-проекции (`markdown_rel_path`) при переименовании на диске,
/// сохраняя стабильный `page_id` неизменным (п. 6: «Переименование файла не меняет page_id»).
pub fn update_page_markdown_path_tx(
    tx: &mut Transaction<'_>,
    page_id: PageId,
    new_rel_path: &str,
) -> Result<(), StorageError> {
    let now_str = Timestamp::now().to_string();
    tx.execute(
        "UPDATE wiki_pages
         SET markdown_rel_path = ?2,
             updated_at = ?3
         WHERE page_id = ?1",
        params![page_id.to_string(), new_rel_path, now_str],
    )?;
    Ok(())
}

/// Создаёт кандидатную (`accepted = 0`) ревизию страницы из ручной правки Markdown (п. 6).
pub fn insert_candidate_page_revision_tx(
    tx: &mut Transaction<'_>,
    page_id: PageId,
    base_revision_number: Option<u64>,
    candidate_revision_number: u64,
    title: &str,
    markdown_body: &str,
    content_hash: &str,
    schema_version: u32,
) -> Result<PageRevision, StorageError> {
    let revision_id = RevisionId::new_v7();
    let now = Timestamp::now();
    tx.execute(
        "INSERT INTO wiki_page_revisions (
            revision_id, page_id, revision_number, base_revision_number,
            title, markdown_body, content_hash, schema_version,
            accepted, created_by_job_id, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, NULL, ?9)",
        params![
            revision_id.to_string(),
            page_id.to_string(),
            candidate_revision_number as i64,
            base_revision_number.map(|n| n as i64),
            title,
            markdown_body,
            content_hash,
            schema_version,
            now.to_string()
        ],
    )?;

    Ok(PageRevision {
        revision_id,
        page_id,
        revision_number: candidate_revision_number,
        base_revision_number,
        title: title.to_string(),
        markdown_body: markdown_body.to_string(),
        content_hash: content_hash.to_string(),
        schema_version,
        accepted: false,
        created_by_job_id: None,
        created_at: now,
    })
}

/// Записывает событие импорта Markdown в таблицу `wiki_markdown_imports`.
pub fn insert_markdown_import_tx(
    tx: &mut Transaction<'_>,
    page_id: PageId,
    file_rel_path: &str,
    observed_file_hash: &str,
    base_revision_number: Option<u64>,
    candidate_revision_id: Option<RevisionId>,
    status: &str,
) -> Result<crate::wiki::models::MarkdownImport, StorageError> {
    let import_id = crate::wiki::models::MarkdownImportId::new_v7();
    let now = Timestamp::now();
    tx.execute(
        "INSERT INTO wiki_markdown_imports (
            import_id, page_id, file_rel_path, observed_file_hash,
            base_revision_number, candidate_revision_id, status, imported_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            import_id.to_string(),
            page_id.to_string(),
            file_rel_path,
            observed_file_hash,
            base_revision_number.map(|n| n as i64),
            candidate_revision_id.map(|r| r.to_string()),
            status,
            now.to_string()
        ],
    )?;

    Ok(crate::wiki::models::MarkdownImport {
        import_id,
        page_id,
        file_rel_path: file_rel_path.to_string(),
        observed_file_hash: observed_file_hash.to_string(),
        base_revision_number,
        candidate_revision_id,
        status: status.to_string(),
        imported_at: now,
    })
}

/// Читает историю записей `MarkdownImport` для страницы.
pub fn list_markdown_imports_for_page(
    conn: &Connection,
    page_id: PageId,
) -> Result<Vec<crate::wiki::models::MarkdownImport>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT import_id, page_id, file_rel_path, observed_file_hash,
                base_revision_number, candidate_revision_id, status, imported_at
         FROM wiki_markdown_imports
         WHERE page_id = ?1
         ORDER BY imported_at ASC",
    )?;
    let rows = stmt.query_map([page_id.to_string()], |r| {
        let iid_str: String = r.get(0)?;
        let base_opt: Option<i64> = r.get(4)?;
        let cand_opt: Option<String> = r.get(5)?;
        let imp_str: String = r.get(7)?;
        Ok(crate::wiki::models::MarkdownImport {
            import_id: crate::wiki::models::MarkdownImportId::parse_str(&iid_str)
                .unwrap_or_else(|_| crate::wiki::models::MarkdownImportId::new_v7()),
            page_id,
            file_rel_path: r.get(2)?,
            observed_file_hash: r.get(3)?,
            base_revision_number: base_opt.map(|n| n as u64),
            candidate_revision_id: cand_opt.and_then(|s| RevisionId::parse_str(&s).ok()),
            status: r.get(6)?,
            imported_at: imp_str.parse().unwrap_or_else(|_| Timestamp::now()),
        })
    })?;

    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Возвращает все зависимости `SummaryDependency` для заданной страницы-сводки (`summary_page_id`).
pub fn list_summary_dependencies(
    conn: &Connection,
    summary_page_id: PageId,
) -> Result<Vec<SummaryDependency>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT dependency_id, summary_page_id, summary_revision_number,
                source_page_id, required_source_revision_number, is_stale, updated_at
         FROM wiki_summary_dependencies
         WHERE summary_page_id = ?1
         ORDER BY source_page_id ASC",
    )?;
    let rows = stmt.query_map([summary_page_id.to_string()], |r| {
        let dep_str: String = r.get(0)?;
        let sum_rev: i64 = r.get(2)?;
        let src_str: String = r.get(3)?;
        let req_rev: i64 = r.get(4)?;
        let stale_int: i32 = r.get(5)?;
        let upd_str: String = r.get(6)?;
        Ok(SummaryDependency {
            dependency_id: SummaryDependencyId::parse_str(&dep_str)
                .unwrap_or_else(|_| SummaryDependencyId::new_v7()),
            summary_page_id,
            summary_revision_number: sum_rev as u64,
            source_page_id: PageId::parse_str(&src_str).unwrap_or_else(|_| PageId::new_v7()),
            required_source_revision_number: req_rev as u64,
            is_stale: stale_int != 0,
            updated_at: upd_str.parse().unwrap_or_else(|_| Timestamp::now()),
        })
    })?;

    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Возвращает список `page_id` всех страниц-сводок (`is_summary_page = 1`, `is_deleted = 0`),
/// которые помечены как `is_stale_summary = 1` либо имеют хотя бы одну зависимость с `is_stale = 1`.
pub fn list_stale_summary_page_ids(conn: &Connection) -> Result<Vec<PageId>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT p.page_id
         FROM wiki_pages p
         LEFT JOIN wiki_summary_dependencies d ON p.page_id = d.summary_page_id
         WHERE p.is_summary_page = 1
           AND p.is_deleted = 0
           AND (p.is_stale_summary = 1 OR d.is_stale = 1)
         ORDER BY p.updated_at ASC",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        let s = r?;
        if let Ok(pid) = PageId::parse_str(&s) {
            out.push(pid);
        }
    }
    Ok(out)
}

/// Сбрасывает флаг `is_stale_summary = 0` у страницы-сводки и обновляет её зависимости `SummaryDependency`
/// в одной транзакции после успешной пересборки сводки (п. 7).
pub fn mark_summary_rebuilt_tx(
    tx: &mut Transaction<'_>,
    summary_page_id: PageId,
    new_summary_revision_number: u64,
    source_revisions: &[(PageId, u64)],
) -> Result<(), StorageError> {
    let now_str = Timestamp::now().to_string();
    tx.execute(
        "DELETE FROM wiki_summary_dependencies WHERE summary_page_id = ?1",
        [summary_page_id.to_string()],
    )?;

    for &(src_page_id, src_rev_num) in source_revisions {
        register_summary_dependency_tx(
            tx,
            summary_page_id,
            new_summary_revision_number,
            src_page_id,
            src_rev_num,
        )?;
    }

    tx.execute(
        "UPDATE wiki_pages
         SET is_stale_summary = 0,
             updated_at = ?2
         WHERE page_id = ?1",
        params![summary_page_id.to_string(), now_str],
    )?;

    Ok(())
}