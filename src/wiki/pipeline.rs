// src/wiki/pipeline.rs
use jiff::{Span, Timestamp};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::core::entity_lock::EntityKey;
use crate::error::StorageError;
use crate::storage::outbox::{
    enqueue_outbox_tx, fetch_ready_outbox, mark_outbox_published_tx, mark_outbox_retry_tx,
};
use crate::wiki::markdown_export::{
    export_markdown_file_atomic, sanitize_windows_markdown_filename, MarkdownExportResult,
    MarkdownOutboxPayload, OUTBOX_TOPIC_MARKDOWN_EXPORT,
};
use crate::wiki::models::{
    Claim, ClaimEvidence, ClaimId, CompilationJobId, CompilationJobStatus, DeterministicIngestInput,
    EvidenceId, EvidenceLinkMethod, FreshnessStatus, PageId, PipelineOutcome, PipelineStage,
    RevisionId, SnapshotId, SourceFragment, SourceSnapshot, SyncConflict,
};
use crate::wiki::privacy::{detect_prompt_injection_signals, validate_ingest_privacy};
use crate::wiki::provenance::{
    compute_content_sha256, locate_exact_fragment, normalize_line_endings,
    resolve_claim_verification, validate_and_normalize_relation, validate_origin_uri,
};
use crate::wiki::repository::{
    find_affected_pages_simplified, get_checkpoint, get_or_create_compilation_job_tx,
    insert_claim_and_evidence_tx, insert_or_get_fragment_tx, insert_or_get_snapshot_tx,
    insert_relation_tx, insert_sync_conflict_tx, invalidate_dependent_summaries_tx,
    save_checkpoint_tx, update_job_status_tx, upsert_source_tx,
};
use crate::wiki::WikiEngine;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage2Output {
    snapshot_id: SnapshotId,
    deduplicated: bool,
    fragment_ids: Vec<crate::wiki::models::FragmentId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage3Output {
    affected_pages: Vec<PageId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage8Output {
    committed_page_id: Option<PageId>,
    committed_revision_id: Option<RevisionId>,
    committed_revision_number: Option<u64>,
    invalidated_summary_pages: Vec<PageId>,
    conflict: Option<SyncConflict>,
}

/// Выполняет детерминированный конвейер части 2A (стадии 1–3, проверка схемы 7, атомарный commit 8, экспорт outbox 9).
pub async fn run_deterministic_pipeline(
    engine: &WikiEngine,
    input: DeterministicIngestInput,
    cancel_token: CancellationToken,
) -> Result<PipelineOutcome, StorageError> {
    let idempotency_key = input.idempotency_key.trim().to_string();
    if idempotency_key.is_empty() {
        return Err(StorageError::Conflict(
            "idempotency_key must not be empty".to_string(),
        ));
    }

    // Получаем или создаём CompilationJob
    let job = {
        let key_clone = idempotency_key.clone();
        engine
            .storage()
            .execute_write(move |tx| get_or_create_compilation_job_tx(tx, &key_clone))
            .await?
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 1: Приём исходника, проверка URI и приватности ───
    let normalized_uri = validate_origin_uri(input.source_kind, &input.origin_uri)?;
    validate_ingest_privacy(
        input.source_kind,
        &normalized_uri,
        &input.raw_content,
        &input.new_markdown_body,
        input.privacy,
        input.explicit_user_consent,
        engine.config().max_source_bytes,
    )?;
    let has_injection_signals = detect_prompt_injection_signals(&input.raw_content)
        || detect_prompt_injection_signals(&input.new_markdown_body);

    {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage1");
        let uri_clone = normalized_uri.clone();
        engine
            .storage()
            .execute_write(move |tx| {
                if get_checkpoint(tx, job_id, PipelineStage::Stage1ReceiveSource)?.is_none() {
                    let out_json = serde_json::json!({
                        "origin_uri": uri_clone,
                        "prompt_injection_signals": has_injection_signals,
                    })
                    .to_string();
                    save_checkpoint_tx(
                        tx,
                        job_id,
                        PipelineStage::Stage1ReceiveSource,
                        &step_key,
                        "{}",
                        &out_json,
                        None,
                    )?;
                }
                Ok(())
            })
            .await?;
    }

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 2: Snapshot, hash, dedup + фрагменты ───
    let stage2_out: Stage2Output = {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage2");
        let inp = input.clone();
        let uri_clone = normalized_uri.clone();

        engine
            .storage()
            .execute_write(move |tx| {
                if let Some(cp) = get_checkpoint(tx, job_id, PipelineStage::Stage2SnapshotHashDedup)?
                {
                    if let Ok(parsed) = serde_json::from_str::<Stage2Output>(&cp.stage_output_json) {
                        return Ok(parsed);
                    }
                }

                let source_id = upsert_source_tx(
                    tx,
                    inp.source_kind,
                    &uri_clone,
                    Some(&inp.target_page_title),
                    inp.privacy,
                )?;

                let normalized_raw = normalize_line_endings(&inp.raw_content);
                let content_hash = compute_content_sha256(&normalized_raw);
                let candidate_snapshot = SourceSnapshot {
                    snapshot_id: SnapshotId::new_v7(),
                    source_id,
                    kind: inp.source_kind,
                    origin_uri: uri_clone,
                    fetched_at: Timestamp::now(),
                    published_at: inp.published_at.clone(),
                    updated_at: inp.updated_at.clone(),
                    content_hash: content_hash.clone(),
                    raw_content: normalized_raw.clone(),
                    parser_version: inp.parser_version.clone(),
                    access_scope: "owner".to_string(),
                    privacy: inp.privacy,
                    contains_prompt_injection_signals: has_injection_signals,
                };

                let (stored_snapshot, deduplicated) =
                    insert_or_get_snapshot_tx(tx, &candidate_snapshot)?;

                let mut fragment_ids = Vec::with_capacity(inp.claims.len());
                for claim_spec in &inp.claims {
                    let candidate_frag: SourceFragment = locate_exact_fragment(
                        stored_snapshot.snapshot_id,
                        &normalized_raw,
                        &claim_spec.fragment_quote,
                        None,
                    )?;
                    let stored_frag = insert_or_get_fragment_tx(tx, &candidate_frag)?;
                    fragment_ids.push(stored_frag.fragment_id);
                }

                let out = Stage2Output {
                    snapshot_id: stored_snapshot.snapshot_id,
                    deduplicated,
                    fragment_ids,
                };
                let out_json = serde_json::to_string(&out)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;
                let in_json = serde_json::json!({ "content_hash": content_hash }).to_string();

                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage2SnapshotHashDedup,
                    &step_key,
                    &in_json,
                    &out_json,
                    Some(stored_snapshot.snapshot_id),
                )?;

                Ok(out)
            })
            .await?
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 3: Упрощённый поиск затронутых страниц (2A) ───
    let stage3_out: Stage3Output = {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage3");
        let inp = input.clone();
        let snap_id = stage2_out.snapshot_id;

        engine
            .storage()
            .execute_write(move |tx| {
                if let Some(cp) = get_checkpoint(tx, job_id, PipelineStage::Stage3FindAffectedPages)?
                {
                    if let Ok(parsed) = serde_json::from_str::<Stage3Output>(&cp.stage_output_json) {
                        return Ok(parsed);
                    }
                }

                let affected = find_affected_pages_simplified(
                    tx,
                    inp.target_page_id,
                    &inp.target_page_slug,
                    &inp.target_page_title,
                    &inp.target_page_aliases,
                    &inp.raw_content,
                )?;
                let out = Stage3Output {
                    affected_pages: affected,
                };
                let out_json = serde_json::to_string(&out)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;

                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage3FindAffectedPages,
                    &step_key,
                    "{}",
                    &out_json,
                    Some(snap_id),
                )?;
                Ok(out)
            })
            .await?
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 7 (детерминированная валидация схемы, связей, provenance перед commit) ───
    let mut verified_claims_meta = Vec::with_capacity(input.claims.len());
    for (idx, claim_spec) in input.claims.iter().enumerate() {
        let frag_id = stage2_out.fragment_ids[idx];
        let (ver_state, ver_basis) =
            resolve_claim_verification(input.source_kind, claim_spec, frag_id)?;
        verified_claims_meta.push((frag_id, ver_state, ver_basis));
    }
    for &(rel_type, sk, sid, tk, tid) in &input.relations {
        let _ = validate_and_normalize_relation(rel_type, sk, sid, tk, tid)?;
    }
    let rel_filename = sanitize_windows_markdown_filename(&input.target_page_slug)?;

    {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage7");
        let snap_id = stage2_out.snapshot_id;
        engine
            .storage()
            .execute_write(move |tx| {
                if get_checkpoint(tx, job_id, PipelineStage::Stage7VerifyLinksProvenanceSchema)?
                    .is_none()
                {
                    save_checkpoint_tx(
                        tx,
                        job_id,
                        PipelineStage::Stage7VerifyLinksProvenanceSchema,
                        &step_key,
                        "{}",
                        "{\"verified\":true}",
                        Some(snap_id),
                    )?;
                }
                Ok(())
            })
            .await?;
    }

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 8: Commit новой принятой версии + инвалидация зависимых сводок + постановка в outbox ───
    let lock_key = EntityKey {
        namespace: "wiki_page".to_string(),
        entity_id: input
            .target_page_id
            .map(|p| p.to_string())
            .unwrap_or_else(|| input.target_page_slug.trim().to_lowercase()),
    };
    let mut page_lock_guard = engine
        .entity_locks()
        .lock_one(lock_key, None, &cancel_token)
        .await?;

    let stage8_out: Stage8Output = {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage8");
        let inp = input.clone();
        let snap_id = stage2_out.snapshot_id;
        let schema_version = engine.config().frontmatter_schema_version;

        engine
            .storage()
            .execute_write(move |tx| {
                if let Some(cp) =
                    get_checkpoint(tx, job_id, PipelineStage::Stage8CommitAcceptedRevision)?
                {
                    if let Ok(parsed) = serde_json::from_str::<Stage8Output>(&cp.stage_output_json) {
                        return Ok(parsed);
                    }
                }

                // Ищем существующую страницу по target_page_id или slug
                let existing_page: Option<(String, u64, Option<String>)> =
                    if let Some(pid) = inp.target_page_id {
                        tx.query_row(
                            "SELECT page_id, current_revision_number, last_exported_hash
                             FROM wiki_pages WHERE page_id = ?1",
                            [pid.to_string()],
                            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)),
                        )
                        .ok()
                    } else {
                        tx.query_row(
                            "SELECT page_id, current_revision_number, last_exported_hash
                             FROM wiki_pages WHERE lower(slug) = lower(?1)",
                            [inp.target_page_slug.trim()],
                            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)),
                        )
                        .ok()
                    };

                let (page_id, current_rev_num, prev_exported_hash) = match existing_page {
                    Some((pid_str, rev_num, last_hash)) => {
                        let pid = PageId::parse_str(&pid_str).map_err(|e| {
                            StorageError::Conflict(format!("invalid page_id UUID in DB: {e}"))
                        })?;
                        (pid, rev_num, last_hash)
                    }
                    None => (
                        inp.target_page_id.unwrap_or_else(PageId::new_v7),
                        0u64,
                        None,
                    ),
                };

                // Проверка base_revision перед commit (п. 5: при расхождении — SyncConflict, не молчаливое затирание)
                if let Some(expected_base) = inp.expected_base_revision {
                    if expected_base != current_rev_num {
                        let conflict = insert_sync_conflict_tx(
                            tx,
                            page_id,
                            expected_base,
                            current_rev_num,
                            None,
                            "base_revision_mismatch_before_commit",
                            &inp.new_markdown_body,
                        )?;
                        update_job_status_tx(
                            tx,
                            job_id,
                            CompilationJobStatus::ConflictBlocked,
                            Some("base_revision mismatch"),
                        )?;
                        let out = Stage8Output {
                            committed_page_id: None,
                            committed_revision_id: None,
                            committed_revision_number: None,
                            invalidated_summary_pages: Vec::new(),
                            conflict: Some(conflict),
                        };
                        let out_json = serde_json::to_string(&out)
                            .map_err(|e| StorageError::Conflict(e.to_string()))?;
                        save_checkpoint_tx(
                            tx,
                            job_id,
                            PipelineStage::Stage8CommitAcceptedRevision,
                            &step_key,
                            "{}",
                            &out_json,
                            Some(snap_id),
                        )?;
                        return Ok(out);
                    }
                }

                let new_rev_num = current_rev_num + 1;
                let revision_id = RevisionId::new_v7();
                let normalized_body = normalize_line_endings(&inp.new_markdown_body);
                let body_hash = compute_content_sha256(&normalized_body);
                let now = Timestamp::now();
                let now_str = now.to_string();
                let aliases_json = serde_json::to_string(&inp.target_page_aliases)
                    .unwrap_or_else(|_| "[]".to_string());

                if current_rev_num == 0 {
                    tx.execute(
                        "INSERT INTO wiki_pages (
                            page_id, slug, title, aliases_json, is_summary_page, is_stale_summary,
                            current_revision_id, current_revision_number, markdown_rel_path,
                            last_exported_hash, privacy, is_deleted, created_at, updated_at
                        ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8, NULL, ?9, 0, ?10, ?10)",
                        params![
                            page_id.to_string(),
                            inp.target_page_slug.trim(),
                            inp.target_page_title.trim(),
                            aliases_json,
                            i32::from(inp.is_summary_page),
                            revision_id.to_string(),
                            new_rev_num as i64,
                            rel_filename,
                            inp.privacy.as_str(),
                            now_str
                        ],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE wiki_pages
                         SET title = ?2,
                             aliases_json = ?3,
                             current_revision_id = ?4,
                             current_revision_number = ?5,
                             privacy = ?6,
                             is_deleted = 0,
                             updated_at = ?7
                         WHERE page_id = ?1",
                        params![
                            page_id.to_string(),
                            inp.target_page_title.trim(),
                            aliases_json,
                            revision_id.to_string(),
                            new_rev_num as i64,
                            inp.privacy.as_str(),
                            now_str
                        ],
                    )?;
                }

                // Обновляем таблицу точных алиасов
                tx.execute(
                    "DELETE FROM wiki_page_aliases WHERE page_id = ?1",
                    [page_id.to_string()],
                )?;
                for alias in &inp.target_page_aliases {
                    let clean = alias.trim();
                    if !clean.is_empty() {
                        tx.execute(
                            "INSERT OR REPLACE INTO wiki_page_aliases (alias_lower, page_id, original_alias)
                             VALUES (?1, ?2, ?3)",
                            params![clean.to_lowercase(), page_id.to_string(), clean],
                        )?;
                    }
                }

                // Вставляем новую принятую ревизию PageRevision
                tx.execute(
                    "INSERT INTO wiki_page_revisions (
                        revision_id, page_id, revision_number, base_revision_number,
                        title, markdown_body, content_hash, schema_version,
                        accepted, created_by_job_id, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10)",
                    params![
                        revision_id.to_string(),
                        page_id.to_string(),
                        new_rev_num as i64,
                        if current_rev_num == 0 {
                            None
                        } else {
                            Some(current_rev_num as i64)
                        },
                        inp.target_page_title.trim(),
                        normalized_body,
                        body_hash,
                        schema_version,
                        job_id.to_string(),
                        now_str
                    ],
                )?;

                // Сохраняем утверждения (Claims) и доказательства (ClaimEvidence)
                for (idx, claim_spec) in inp.claims.iter().enumerate() {
                    let (frag_id, ver_state, ver_basis) = &verified_claims_meta[idx];
                    let claim_id = ClaimId::new_v7();
                    let claim = Claim {
                        claim_id,
                        page_id,
                        revision_id,
                        text: claim_spec.text.clone(),
                        subject: claim_spec.subject.clone(),
                        scope: claim_spec.scope.clone(),
                        observed_at: now,
                        valid_from: claim_spec.valid_from.clone(),
                        valid_to: claim_spec.valid_to.clone(),
                        provenance_summary: format!(
                            "source={} snapshot={} fragment={}",
                            inp.origin_uri, snap_id, frag_id
                        ),
                        supersedes_claim_id: claim_spec.supersedes_claim_id,
                        verification_status: *ver_state,
                        verification_basis: ver_basis.clone(),
                        freshness_status: FreshnessStatus::Current,
                        produced_by_llm: claim_spec.produced_by_llm,
                    };
                    let evidence = ClaimEvidence {
                        evidence_id: EvidenceId::new_v7(),
                        claim_id,
                        fragment_id: *frag_id,
                        role: claim_spec.evidence_role,
                        method: EvidenceLinkMethod::DeterministicInput,
                        created_at: now,
                    };
                    insert_claim_and_evidence_tx(tx, &claim, &evidence)?;
                }

                // Сохраняем связи (Relations)
                for &(rel_type, sk, sid, tk, tid) in &inp.relations {
                    insert_relation_tx(tx, rel_type, sk, sid, tk, tid)?;
                }
                // В ТОЙ ЖЕ ТРАНЗАКЦИИ (п. 5 стадия 8 и п. 7): помечаем существующие зависимые сводки stale
                let invalidated_summaries =
                    invalidate_dependent_summaries_tx(tx, page_id, new_rev_num)?;

                // В ТОЙ ЖЕ ТРАНЗАКЦИИ (Этап 3, п. 1): согласованно обновляем локальный FTS5-индекс разделов
                let normalizer = crate::wiki::stemmer::RussianNormalizer::new();
                let _ = crate::wiki::retriever::sync_page_fts_index_tx(tx, page_id, &normalizer)?;

                // В ТОЙ ЖЕ ТРАНЗАКЦИИ: ставим задачу экспорта Markdown в outbox
                let outbox_payload = MarkdownOutboxPayload {
                    page_id,
                    revision_number: new_rev_num,
                    schema_version,
                    markdown_rel_path: rel_filename,
                    expected_previous_exported_hash: prev_exported_hash,
                    content_hash: body_hash,
                    markdown_body: normalized_body,
                };
                let payload_json = serde_json::to_string(&outbox_payload)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;
                enqueue_outbox_tx(
                    tx,
                    OUTBOX_TOPIC_MARKDOWN_EXPORT,
                    &page_id.to_string(),
                    &payload_json,
                )?;

                let out = Stage8Output {
                    committed_page_id: Some(page_id),
                    committed_revision_id: Some(revision_id),
                    committed_revision_number: Some(new_rev_num),
                    invalidated_summary_pages: invalidated_summaries,
                    conflict: None,
                };
                let out_json = serde_json::to_string(&out)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;
                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage8CommitAcceptedRevision,
                    &step_key,
                    "{}",
                    &out_json,
                    Some(snap_id),
                )?;

                Ok(out)
            })
            .await?
    };

    if let Some(new_rev) = stage8_out.committed_revision_number {
        page_lock_guard.set_revision(new_rev);
    }
    drop(page_lock_guard);

    if let Some(conflict) = stage8_out.conflict {
        return Ok(PipelineOutcome {
            job_id: job.job_id,
            snapshot_id: stage2_out.snapshot_id,
            deduplicated_snapshot: stage2_out.deduplicated,
            affected_pages: stage3_out.affected_pages,
            committed_page_id: None,
            committed_revision_id: None,
            committed_revision_number: None,
            invalidated_summary_pages: Vec::new(),
            conflict: Some(conflict),
            exported_to_disk: false,
        });
    }

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 9: Отложенная публикация из outbox и завершение задания ───
    let flushed_count = flush_markdown_outbox(engine, 16, cancel_token.clone()).await?;

    let conflict_after_export = if let Some(pid) = stage8_out.committed_page_id {
        let conflicts = engine
            .storage()
            .execute_read(move |conn| crate::wiki::repository::list_unresolved_conflicts(conn, pid))
            .await?;
        conflicts.into_iter().last()
    } else {
        None
    };

    {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage9");
        let snap_id = stage2_out.snapshot_id;
        engine
            .storage()
            .execute_write(move |tx| {
                let out_json = serde_json::json!({ "flushed": flushed_count }).to_string();
                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage9IndexesAndOutboxPublish,
                    &step_key,
                    "{}",
                    &out_json,
                    Some(snap_id),
                )?;
                update_job_status_tx(tx, job_id, CompilationJobStatus::Completed, None)?;
                Ok(())
            })
            .await?;
    }

    Ok(PipelineOutcome {
        job_id: job.job_id,
        snapshot_id: stage2_out.snapshot_id,
        deduplicated_snapshot: stage2_out.deduplicated,
        affected_pages: stage3_out.affected_pages,
        committed_page_id: stage8_out.committed_page_id,
        committed_revision_id: stage8_out.committed_revision_id,
        committed_revision_number: stage8_out.committed_revision_number,
        invalidated_summary_pages: stage8_out.invalidated_summary_pages,
        conflict: conflict_after_export.clone(),
        exported_to_disk: flushed_count > 0 && conflict_after_export.is_none(),
    })
}

/// Выбирает готовые сообщения из `outbox` с топиком `wiki.markdown_export` и публикует файлы на диск.
/// Если запись на диск временно не удалась — планирует повтор в `outbox` с backoff, не теряя задачу.
/// Если обнаружена ручная правка на диске — сохраняет `SyncConflict` и не затирает ручной файл.
pub async fn flush_markdown_outbox(
    engine: &WikiEngine,
    limit: usize,
    cancel_token: CancellationToken,
) -> Result<usize, StorageError> {
    if cancel_token.is_cancelled() {
        return Err(StorageError::Conflict("cancelled".to_string()));
    }

    let now_rfc3339 = Timestamp::now().to_string();
    let ready_messages = engine
        .storage()
        .execute_read(move |conn| fetch_ready_outbox(conn, &now_rfc3339, limit))
        .await?;

    let mut published_count = 0usize;

    for msg in ready_messages {
        if msg.topic != OUTBOX_TOPIC_MARKDOWN_EXPORT {
            continue;
        }
        if cancel_token.is_cancelled() {
            break;
        }

        let payload: MarkdownOutboxPayload = match serde_json::from_str(&msg.payload_json) {
            Ok(p) => p,
            Err(err) => {
                let outbox_id = msg.outbox_id.clone();
                let err_str = format!("invalid MarkdownOutboxPayload JSON: {err}");
                let next_str = Timestamp::now().to_string();
                let _ = engine
                    .storage()
                    .execute_write(move |tx| {
                        mark_outbox_retry_tx(tx, &outbox_id, &next_str, &err_str)
                    })
                    .await;
                continue;
            }
        };

        let export_res = export_markdown_file_atomic(
            engine.wiki_dir(),
            &payload,
            engine.config().atomic_replace_max_retries,
            engine.config().atomic_replace_initial_backoff_ms,
        );

        match export_res {
            Ok(MarkdownExportResult::Exported { exported_hash, .. }) => {
                let outbox_id = msg.outbox_id.clone();
                let pid = payload.page_id;
                engine
                    .storage()
                    .execute_write(move |tx| {
                        mark_outbox_published_tx(tx, &outbox_id)?;
                        tx.execute(
                            "UPDATE wiki_pages
                             SET last_exported_hash = ?2,
                                 updated_at = ?3
                             WHERE page_id = ?1",
                            params![
                                pid.to_string(),
                                exported_hash,
                                Timestamp::now().to_string()
                            ],
                        )?;
                        Ok(())
                    })
                    .await?;
                published_count += 1;
            }
            Ok(MarkdownExportResult::ManualEditConflictDetected {
                observed_disk_hash,
                observed_disk_content,
            }) => {
                // Ручной файл на диске изменился после base hash — фиксируем SyncConflict, файл НЕ перезаписываем
                let outbox_id = msg.outbox_id.clone();
                let pid = payload.page_id;
                let rev_num = payload.revision_number;
                engine
                    .storage()
                    .execute_write(move |tx| {
                        insert_sync_conflict_tx(
                            tx,
                            pid,
                            rev_num.saturating_sub(1),
                            rev_num,
                            Some(observed_disk_hash),
                            "manual_disk_edit_detected_during_outbox_export",
                            &observed_disk_content,
                        )?;
                        mark_outbox_published_tx(tx, &outbox_id)?;
                        Ok(())
                    })
                    .await?;
            }
            Err(err) => {
                let outbox_id = msg.outbox_id.clone();
                let err_str = err.to_string();
                let next_attempt = Timestamp::now()
                    .checked_add(Span::new().seconds(1))
                    .unwrap_or_else(|_| Timestamp::now())
                    .to_string();
                engine
                    .storage()
                    .execute_write(move |tx| {
                        mark_outbox_retry_tx(tx, &outbox_id, &next_attempt, &err_str)?;
                        Ok(())
                    })
                    .await?;
            }
        }
    }

    Ok(published_count)
}

async fn check_cancelled(
    engine: &WikiEngine,
    job_id: CompilationJobId,
    cancel_token: &CancellationToken,
) -> Result<(), StorageError> {
    if cancel_token.is_cancelled() {
        let _ = engine
            .storage()
            .execute_write(move |tx| {
                update_job_status_tx(
                    tx,
                    job_id,
                    CompilationJobStatus::Cancelled,
                    Some("cancelled by token"),
                )
            })
            .await;
        return Err(StorageError::Conflict("pipeline cancelled".to_string()));
    }
    Ok(())
}

async fn mark_job_failed(
    engine: &WikiEngine,
    job_id: CompilationJobId,
    reason: &str,
) {
    let msg = reason.to_string();
    let _ = engine
        .storage()
        .execute_write(move |tx| {
            update_job_status_tx(tx, job_id, CompilationJobStatus::Failed, Some(&msg))
        })
        .await;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage4Output {
    candidate_claims: Vec<crate::wiki::models::DeterministicClaimSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage5Output {
    analyzed_claims: Vec<crate::wiki::models::DeterministicClaimSpec>,
    comparisons: Vec<crate::wiki::models::VerifiedPairComparison>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage6Output {
    staged_patch: crate::wiki::models::StagedPagePatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage7LlmOutput {
    fragment_ids: Vec<crate::wiki::models::FragmentId>,
}

/// Выполняет полный 9-стадийный возобновляемый конвейер компиляции Wiki с фоновым LLM-извлечением (часть 2B).
pub async fn run_llm_ingest_pipeline(
    engine: &WikiEngine,
    scheduler: &crate::llm::scheduler::LlmScheduler,
    input: crate::wiki::models::LlmIngestInput,
    cancel_token: CancellationToken,
) -> Result<(PipelineOutcome, crate::wiki::models::LlmStepMetrics), StorageError> {
    use crate::wiki::llm_extract::{
        analyze_contradictions_stage5, extract_candidate_claims_stage4,
        prepare_staged_patch_stage6, split_into_bounded_fragments,
    };
    use crate::wiki::models::LlmStepMetrics;
    use crate::wiki::repository::{
        get_page, get_page_by_slug, get_page_revision, list_claims_for_page,
    };

    let idempotency_key = input.idempotency_key.trim().to_string();
    if idempotency_key.is_empty() {
        return Err(StorageError::Conflict(
            "idempotency_key must not be empty".to_string(),
        ));
    }

    let mut metrics = LlmStepMetrics::default();

    // Получаем или создаём CompilationJob
    let job = {
        let key_clone = idempotency_key.clone();
        engine
            .storage()
            .execute_write(move |tx| get_or_create_compilation_job_tx(tx, &key_clone))
            .await?
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 1: Приём исходника, проверка URI и приватности ───
    let normalized_uri = validate_origin_uri(input.source_kind, &input.origin_uri)?;
    validate_ingest_privacy(
        input.source_kind,
        &normalized_uri,
        &input.raw_content,
        &input.raw_content,
        input.privacy,
        input.explicit_user_consent,
        engine.config().max_source_bytes,
    )?;
    let has_injection_signals = detect_prompt_injection_signals(&input.raw_content);

    {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage1");
        let uri_clone = normalized_uri.clone();
        engine
            .storage()
            .execute_write(move |tx| {
                if get_checkpoint(tx, job_id, PipelineStage::Stage1ReceiveSource)?.is_none() {
                    let out_json = serde_json::json!({
                        "origin_uri": uri_clone,
                        "prompt_injection_signals": has_injection_signals,
                    })
                    .to_string();
                    save_checkpoint_tx(
                        tx,
                        job_id,
                        PipelineStage::Stage1ReceiveSource,
                        &step_key,
                        "{}",
                        &out_json,
                        None,
                    )?;
                }
                Ok(())
            })
            .await?;
    }

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 2: Snapshot, hash, dedup ───
    let normalized_raw = normalize_line_endings(&input.raw_content);
    let stage2_out: Stage2Output = {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage2");
        let inp = input.clone();
        let uri_clone = normalized_uri.clone();
        let norm_raw_clone = normalized_raw.clone();

        engine
            .storage()
            .execute_write(move |tx| {
                if let Some(cp) = get_checkpoint(tx, job_id, PipelineStage::Stage2SnapshotHashDedup)?
                {
                    if let Ok(parsed) = serde_json::from_str::<Stage2Output>(&cp.stage_output_json) {
                        return Ok(parsed);
                    }
                }

                let source_id = upsert_source_tx(
                    tx,
                    inp.source_kind,
                    &uri_clone,
                    Some(&inp.target_page_title),
                    inp.privacy,
                )?;

                let content_hash = compute_content_sha256(&norm_raw_clone);
                let candidate_snapshot = SourceSnapshot {
                    snapshot_id: SnapshotId::new_v7(),
                    source_id,
                    kind: inp.source_kind,
                    origin_uri: uri_clone,
                    fetched_at: Timestamp::now(),
                    published_at: inp.published_at.clone(),
                    updated_at: inp.updated_at.clone(),
                    content_hash: content_hash.clone(),
                    raw_content: norm_raw_clone,
                    parser_version: inp.parser_version.clone(),
                    access_scope: "owner".to_string(),
                    privacy: inp.privacy,
                    contains_prompt_injection_signals: has_injection_signals,
                };

                let (stored_snapshot, deduplicated) =
                    insert_or_get_snapshot_tx(tx, &candidate_snapshot)?;

                let out = Stage2Output {
                    snapshot_id: stored_snapshot.snapshot_id,
                    deduplicated,
                    fragment_ids: Vec::new(),
                };
                let out_json = serde_json::to_string(&out)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;
                let in_json = serde_json::json!({ "content_hash": content_hash }).to_string();

                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage2SnapshotHashDedup,
                    &step_key,
                    &in_json,
                    &out_json,
                    Some(stored_snapshot.snapshot_id),
                )?;

                Ok(out)
            })
            .await?
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 3: Детерминированный поиск затронутых страниц ───
    let stage3_out: Stage3Output = {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage3");
        let inp = input.clone();
        let snap_id = stage2_out.snapshot_id;

        engine
            .storage()
            .execute_write(move |tx| {
                if let Some(cp) = get_checkpoint(tx, job_id, PipelineStage::Stage3FindAffectedPages)?
                {
                    if let Ok(parsed) = serde_json::from_str::<Stage3Output>(&cp.stage_output_json) {
                        return Ok(parsed);
                    }
                }

                let affected = find_affected_pages_simplified(
                    tx,
                    inp.target_page_id,
                    &inp.target_page_slug,
                    &inp.target_page_title,
                    &inp.target_page_aliases,
                    &inp.raw_content,
                )?;
                let out = Stage3Output {
                    affected_pages: affected,
                };
                let out_json = serde_json::to_string(&out)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;

                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage3FindAffectedPages,
                    &step_key,
                    "{}",
                    &out_json,
                    Some(snap_id),
                )?;
                Ok(out)
            })
            .await?
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // Читаем метаданные кандидатных страниц, существующей целевой страницы и её утверждений (ВНЕ LLM-вызова)
    let (candidate_pages, observed_target_page, existing_body, existing_claims) = {
        let affected_ids = stage3_out.affected_pages.clone();
        let target_pid = input.target_page_id;
        let target_slug = input.target_page_slug.clone();
        engine
            .storage()
            .execute_read(move |conn| {
                let mut pages = Vec::new();
                for pid in &affected_ids {
                    if let Some(p) = get_page(conn, *pid)? {
                        pages.push(p);
                    }
                }
                let target_page = if let Some(pid) = target_pid {
                    get_page(conn, pid)?
                } else {
                    get_page_by_slug(conn, &target_slug)?
                };
                let body = if let Some(ref tp) = target_page {
                    if let Some(rev_id) = tp.current_revision_id {
                        get_page_revision(conn, rev_id)?.map(|r| r.markdown_body)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let claims = if let Some(ref tp) = target_page {
                    list_claims_for_page(conn, tp.page_id)?
                } else {
                    Vec::new()
                };
                Ok((pages, target_page, body, claims))
            })
            .await?
    };

    // ─── СТАДИЯ 4: Извлечение кандидатных claims через LLM (ВНЕ транзакции SQLite — инвариант N8) ───
    let cached_stage4: Option<Stage4Output> = {
        let job_id = job.job_id;
        engine
            .storage()
            .execute_read(move |conn| {
                if let Some(cp) =
                    get_checkpoint(conn, job_id, PipelineStage::Stage4ExtractCandidateClaims)?
                {
                    Ok(serde_json::from_str::<Stage4Output>(&cp.stage_output_json).ok())
                } else {
                    Ok(None)
                }
            })
            .await?
    };

    let stage4_out = match cached_stage4 {
        Some(out) => out,
        None => {
            let bounded_fragments = split_into_bounded_fragments(
                &normalized_raw,
                engine.config().max_fragment_chars,
            );
            let extracted = match extract_candidate_claims_stage4(
                scheduler,
                &bounded_fragments,
                &candidate_pages,
                input.is_owner_preference_or_decision,
                engine.config().bg_llm_output_budget_tokens,
                engine.config().bg_llm_seed,
                &mut metrics,
                &cancel_token,
            )
            .await
            {
                Ok(specs) => specs,
                Err(err) => {
                    if cancel_token.is_cancelled() {
                        check_cancelled(engine, job.job_id, &cancel_token).await?;
                    } else {
                        mark_job_failed(engine, job.job_id, &err.to_string()).await;
                    }
                    return Err(err);
                }
            };

            let out = Stage4Output {
                candidate_claims: extracted,
            };
            let job_id = job.job_id;
            let step_key = format!("{idempotency_key}:stage4");
            let snap_id = stage2_out.snapshot_id;
            let out_clone = out.clone();
            engine
                .storage()
                .execute_write(move |tx| {
                    let out_json = serde_json::to_string(&out_clone)
                        .map_err(|e| StorageError::Conflict(e.to_string()))?;
                    save_checkpoint_tx(
                        tx,
                        job_id,
                        PipelineStage::Stage4ExtractCandidateClaims,
                        &step_key,
                        "{}",
                        &out_json,
                        Some(snap_id),
                    )?;
                    Ok(())
                })
                .await?;
            out
        }
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 5: Анализ противоречий и актуальности через LLM (ВНЕ транзакции SQLite) ───
    let cached_stage5: Option<Stage5Output> = {
        let job_id = job.job_id;
        engine
            .storage()
            .execute_read(move |conn| {
                if let Some(cp) = get_checkpoint(
                    conn,
                    job_id,
                    PipelineStage::Stage5AnalyzeContradictionsAndFreshness,
                )? {
                    Ok(serde_json::from_str::<Stage5Output>(&cp.stage_output_json).ok())
                } else {
                    Ok(None)
                }
            })
            .await?
    };

    let stage5_out = match cached_stage5 {
        Some(out) => out,
        None => {
            let mut working_claims = stage4_out.candidate_claims.clone();
            let comparisons = match analyze_contradictions_stage5(
                scheduler,
                &mut working_claims,
                &existing_claims,
                &normalized_raw,
                engine.config().bg_llm_output_budget_tokens,
                engine.config().bg_llm_seed,
                &mut metrics,
                &cancel_token,
            )
            .await
            {
                Ok(cmp) => cmp,
                Err(err) => {
                    if cancel_token.is_cancelled() {
                        check_cancelled(engine, job.job_id, &cancel_token).await?;
                    } else {
                        mark_job_failed(engine, job.job_id, &err.to_string()).await;
                    }
                    return Err(err);
                }
            };

            let out = Stage5Output {
                analyzed_claims: working_claims,
                comparisons,
            };
            let job_id = job.job_id;
            let step_key = format!("{idempotency_key}:stage5");
            let snap_id = stage2_out.snapshot_id;
            let out_clone = out.clone();
            engine
                .storage()
                .execute_write(move |tx| {
                    let out_json = serde_json::to_string(&out_clone)
                        .map_err(|e| StorageError::Conflict(e.to_string()))?;
                    save_checkpoint_tx(
                        tx,
                        job_id,
                        PipelineStage::Stage5AnalyzeContradictionsAndFreshness,
                        &step_key,
                        "{}",
                        &out_json,
                        Some(snap_id),
                    )?;
                    Ok(())
                })
                .await?;
            out
        }
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 6: Подготовка staged patch через LLM (ВНЕ транзакции SQLite) ───
    let cached_stage6: Option<Stage6Output> = {
        let job_id = job.job_id;
        engine
            .storage()
            .execute_read(move |conn| {
                if let Some(cp) =
                    get_checkpoint(conn, job_id, PipelineStage::Stage6PrepareStagedPatch)?
                {
                    Ok(serde_json::from_str::<Stage6Output>(&cp.stage_output_json).ok())
                } else {
                    Ok(None)
                }
            })
            .await?
    };

    let stage6_out = match cached_stage6 {
        Some(out) => out,
        None => {
            let patch = match prepare_staged_patch_stage6(
                scheduler,
                &input.target_page_slug,
                &input.target_page_title,
                existing_body.as_deref(),
                &stage5_out.analyzed_claims,
                engine.config().bg_llm_output_budget_tokens,
                engine.config().bg_llm_seed,
                &mut metrics,
                &cancel_token,
            )
            .await
            {
                Ok(p) => p,
                Err(err) => {
                    if cancel_token.is_cancelled() {
                        check_cancelled(engine, job.job_id, &cancel_token).await?;
                    } else {
                        mark_job_failed(engine, job.job_id, &err.to_string()).await;
                    }
                    return Err(err);
                }
            };

            let out = Stage6Output {
                staged_patch: patch,
            };
            let job_id = job.job_id;
            let step_key = format!("{idempotency_key}:stage6");
            let snap_id = stage2_out.snapshot_id;
            let out_clone = out.clone();
            engine
                .storage()
                .execute_write(move |tx| {
                    let out_json = serde_json::to_string(&out_clone)
                        .map_err(|e| StorageError::Conflict(e.to_string()))?;
                    save_checkpoint_tx(
                        tx,
                        job_id,
                        PipelineStage::Stage6PrepareStagedPatch,
                        &step_key,
                        "{}",
                        &out_json,
                        Some(snap_id),
                    )?;
                    Ok(())
                })
                .await?;
            out
        }
    };

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 7: Проверка ссылок, provenance, точных фрагментов и схемы ───
    let rel_filename = sanitize_windows_markdown_filename(&input.target_page_slug)?;
    validate_ingest_privacy(
        input.source_kind,
        &normalized_uri,
        &normalized_raw,
        &stage6_out.staged_patch.updated_markdown_body,
        input.privacy,
        input.explicit_user_consent,
        engine.config().max_source_bytes,
    )?;

    let stage7_out: Stage7LlmOutput = {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage7");
        let snap_id = stage2_out.snapshot_id;
        let claims_to_locate = stage5_out.analyzed_claims.clone();
        let norm_raw_clone = normalized_raw.clone();

        engine
            .storage()
            .execute_write(move |tx| {
                if let Some(cp) = get_checkpoint(
                    tx,
                    job_id,
                    PipelineStage::Stage7VerifyLinksProvenanceSchema,
                )? {
                    if let Ok(parsed) =
                        serde_json::from_str::<Stage7LlmOutput>(&cp.stage_output_json)
                    {
                        return Ok(parsed);
                    }
                }

                let mut fragment_ids = Vec::with_capacity(claims_to_locate.len());
                for claim_spec in &claims_to_locate {
                    let candidate_frag = locate_exact_fragment(
                        snap_id,
                        &norm_raw_clone,
                        &claim_spec.fragment_quote,
                        None,
                    )?;
                    let stored_frag = insert_or_get_fragment_tx(tx, &candidate_frag)?;
                    fragment_ids.push(stored_frag.fragment_id);
                }

                let out = Stage7LlmOutput { fragment_ids };
                let out_json = serde_json::to_string(&out)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;
                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage7VerifyLinksProvenanceSchema,
                    &step_key,
                    "{}",
                    &out_json,
                    Some(snap_id),
                )?;
                Ok(out)
            })
            .await?
    };

    let mut verified_claims_meta = Vec::with_capacity(stage5_out.analyzed_claims.len());
    for (idx, claim_spec) in stage5_out.analyzed_claims.iter().enumerate() {
        let frag_id = stage7_out.fragment_ids[idx];
        let (ver_state, ver_basis) =
            resolve_claim_verification(input.source_kind, claim_spec, frag_id)?;
        verified_claims_meta.push((frag_id, ver_state, ver_basis));
    }

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 8: Commit принятой ревизии + пометка зависимых сводок stale + постановка outbox ───
    let expected_base_for_commit = input
        .expected_base_revision
        .or_else(|| observed_target_page.as_ref().map(|p| p.current_revision_number));

    let lock_key = EntityKey {
        namespace: "wiki_page".to_string(),
        entity_id: input
            .target_page_id
            .map(|p| p.to_string())
            .unwrap_or_else(|| input.target_page_slug.trim().to_lowercase()),
    };
    let mut page_lock_guard = engine
        .entity_locks()
        .lock_one(lock_key, None, &cancel_token)
        .await?;

    let stage8_out: Stage8Output = {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage8");
        let inp = input.clone();
        let snap_id = stage2_out.snapshot_id;
        let schema_version = engine.config().frontmatter_schema_version;
        let analyzed_claims = stage5_out.analyzed_claims.clone();
        let staged_patch = stage6_out.staged_patch.clone();

        engine
            .storage()
            .execute_write(move |tx| {
                if let Some(cp) =
                    get_checkpoint(tx, job_id, PipelineStage::Stage8CommitAcceptedRevision)?
                {
                    if let Ok(parsed) = serde_json::from_str::<Stage8Output>(&cp.stage_output_json) {
                        return Ok(parsed);
                    }
                }

                let existing_page: Option<(String, u64, Option<String>)> =
                    if let Some(pid) = inp.target_page_id {
                        tx.query_row(
                            "SELECT page_id, current_revision_number, last_exported_hash
                             FROM wiki_pages WHERE page_id = ?1",
                            [pid.to_string()],
                            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)),
                        )
                        .ok()
                    } else {
                        tx.query_row(
                            "SELECT page_id, current_revision_number, last_exported_hash
                             FROM wiki_pages WHERE lower(slug) = lower(?1)",
                            [inp.target_page_slug.trim()],
                            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)),
                        )
                        .ok()
                    };

                let (page_id, current_rev_num, prev_exported_hash) = match existing_page {
                    Some((pid_str, rev_num, last_hash)) => {
                        let pid = PageId::parse_str(&pid_str).map_err(|e| {
                            StorageError::Conflict(format!("invalid page_id UUID in DB: {e}"))
                        })?;
                        (pid, rev_num, last_hash)
                    }
                    None => (
                        inp.target_page_id.unwrap_or_else(PageId::new_v7),
                        0u64,
                        None,
                    ),
                };

                if let Some(expected_base) = expected_base_for_commit {
                    if expected_base != current_rev_num {
                        let conflict = insert_sync_conflict_tx(
                            tx,
                            page_id,
                            expected_base,
                            current_rev_num,
                            None,
                            "base_revision_mismatch_before_llm_commit",
                            &staged_patch.updated_markdown_body,
                        )?;
                        update_job_status_tx(
                            tx,
                            job_id,
                            CompilationJobStatus::ConflictBlocked,
                            Some("base_revision mismatch before LLM commit"),
                        )?;
                        let out = Stage8Output {
                            committed_page_id: None,
                            committed_revision_id: None,
                            committed_revision_number: None,
                            invalidated_summary_pages: Vec::new(),
                            conflict: Some(conflict),
                        };
                        let out_json = serde_json::to_string(&out)
                            .map_err(|e| StorageError::Conflict(e.to_string()))?;
                        save_checkpoint_tx(
                            tx,
                            job_id,
                            PipelineStage::Stage8CommitAcceptedRevision,
                            &step_key,
                            "{}",
                            &out_json,
                            Some(snap_id),
                        )?;
                        return Ok(out);
                    }
                }

                let new_rev_num = current_rev_num + 1;
                let revision_id = RevisionId::new_v7();
                let normalized_body = normalize_line_endings(&staged_patch.updated_markdown_body);
                let body_hash = compute_content_sha256(&normalized_body);
                let now = Timestamp::now();
                let now_str = now.to_string();
                let aliases_json = serde_json::to_string(&inp.target_page_aliases)
                    .unwrap_or_else(|_| "[]".to_string());

                if current_rev_num == 0 {
                    tx.execute(
                        "INSERT INTO wiki_pages (
                            page_id, slug, title, aliases_json, is_summary_page, is_stale_summary,
                            current_revision_id, current_revision_number, markdown_rel_path,
                            last_exported_hash, privacy, is_deleted, created_at, updated_at
                        ) VALUES (?1, ?2, ?3, ?4, 0, 0, ?5, ?6, ?7, NULL, ?8, 0, ?9, ?9)",
                        params![
                            page_id.to_string(),
                            inp.target_page_slug.trim(),
                            staged_patch.target_page_title.trim(),
                            aliases_json,
                            revision_id.to_string(),
                            new_rev_num as i64,
                            rel_filename,
                            inp.privacy.as_str(),
                            now_str
                        ],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE wiki_pages
                         SET title = ?2,
                             aliases_json = ?3,
                             current_revision_id = ?4,
                             current_revision_number = ?5,
                             privacy = ?6,
                             is_deleted = 0,
                             updated_at = ?7
                         WHERE page_id = ?1",
                        params![
                            page_id.to_string(),
                            staged_patch.target_page_title.trim(),
                            aliases_json,
                            revision_id.to_string(),
                            new_rev_num as i64,
                            inp.privacy.as_str(),
                            now_str
                        ],
                    )?;
                }

                tx.execute(
                    "DELETE FROM wiki_page_aliases WHERE page_id = ?1",
                    [page_id.to_string()],
                )?;
                for alias in &inp.target_page_aliases {
                    let clean = alias.trim();
                    if !clean.is_empty() {
                        tx.execute(
                            "INSERT OR REPLACE INTO wiki_page_aliases (alias_lower, page_id, original_alias)
                             VALUES (?1, ?2, ?3)",
                            params![clean.to_lowercase(), page_id.to_string(), clean],
                        )?;
                    }
                }

                tx.execute(
                    "INSERT INTO wiki_page_revisions (
                        revision_id, page_id, revision_number, base_revision_number,
                        title, markdown_body, content_hash, schema_version,
                        accepted, created_by_job_id, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10)",
                    params![
                        revision_id.to_string(),
                        page_id.to_string(),
                        new_rev_num as i64,
                        if current_rev_num == 0 {
                            None
                        } else {
                            Some(current_rev_num as i64)
                        },
                        staged_patch.target_page_title.trim(),
                        normalized_body,
                        body_hash,
                        schema_version,
                        job_id.to_string(),
                        now_str
                    ],
                )?;

                for (idx, claim_spec) in analyzed_claims.iter().enumerate() {
                    let (frag_id, ver_state, ver_basis) = &verified_claims_meta[idx];
                    let claim_id = ClaimId::new_v7();
                    let claim = Claim {
                        claim_id,
                        page_id,
                        revision_id,
                        text: claim_spec.text.clone(),
                        subject: claim_spec.subject.clone(),
                        scope: claim_spec.scope.clone(),
                        observed_at: now,
                        valid_from: claim_spec.valid_from.clone(),
                        valid_to: claim_spec.valid_to.clone(),
                        provenance_summary: format!(
                            "source={} snapshot={} fragment={}",
                            inp.origin_uri, snap_id, frag_id
                        ),
                        supersedes_claim_id: claim_spec.supersedes_claim_id,
                        verification_status: *ver_state,
                        verification_basis: ver_basis.clone(),
                        freshness_status: FreshnessStatus::Current,
                        produced_by_llm: true,
                    };
                    let evidence = ClaimEvidence {
                        evidence_id: EvidenceId::new_v7(),
                        claim_id,
                        fragment_id: *frag_id,
                        role: claim_spec.evidence_role,
                        method: EvidenceLinkMethod::ExactQuoteMatch,
                        created_at: now,
                    };
                    insert_claim_and_evidence_tx(tx, &claim, &evidence)?;
                }

                // В ТОЙ ЖЕ ТРАНЗАКЦИИ: помечаем зависимые сводки stale и ставим экспорт в outbox
                let invalidated_summaries =
                    invalidate_dependent_summaries_tx(tx, page_id, new_rev_num)?;

                // В ТОЙ ЖЕ ТРАНЗАКЦИИ (Этап 3, п. 1): согласованно обновляем локальный FTS5-индекс разделов
                let normalizer = crate::wiki::stemmer::RussianNormalizer::new();
                let _ = crate::wiki::retriever::sync_page_fts_index_tx(tx, page_id, &normalizer)?;

                let outbox_payload = MarkdownOutboxPayload {
                    page_id,
                    revision_number: new_rev_num,
                    schema_version,
                    markdown_rel_path: rel_filename,
                    expected_previous_exported_hash: prev_exported_hash,
                    content_hash: body_hash,
                    markdown_body: normalized_body,
                };
                let payload_json = serde_json::to_string(&outbox_payload)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;
                enqueue_outbox_tx(
                    tx,
                    OUTBOX_TOPIC_MARKDOWN_EXPORT,
                    &page_id.to_string(),
                    &payload_json,
                )?;

                let out = Stage8Output {
                    committed_page_id: Some(page_id),
                    committed_revision_id: Some(revision_id),
                    committed_revision_number: Some(new_rev_num),
                    invalidated_summary_pages: invalidated_summaries,
                    conflict: None,
                };
                let out_json = serde_json::to_string(&out)
                    .map_err(|e| StorageError::Conflict(e.to_string()))?;
                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage8CommitAcceptedRevision,
                    &step_key,
                    "{}",
                    &out_json,
                    Some(snap_id),
                )?;

                Ok(out)
            })
            .await?
    };

    if let Some(new_rev) = stage8_out.committed_revision_number {
        page_lock_guard.set_revision(new_rev);
    }
    drop(page_lock_guard);

    if let Some(conflict) = stage8_out.conflict {
        return Ok((
            PipelineOutcome {
                job_id: job.job_id,
                snapshot_id: stage2_out.snapshot_id,
                deduplicated_snapshot: stage2_out.deduplicated,
                affected_pages: stage3_out.affected_pages,
                committed_page_id: None,
                committed_revision_id: None,
                committed_revision_number: None,
                invalidated_summary_pages: Vec::new(),
                conflict: Some(conflict),
                exported_to_disk: false,
            },
            metrics,
        ));
    }

    check_cancelled(engine, job.job_id, &cancel_token).await?;

    // ─── СТАДИЯ 9: Публикация из outbox и завершение задания ───
    let flushed_count = flush_markdown_outbox(engine, 16, cancel_token.clone()).await?;

    let conflict_after_export = if let Some(pid) = stage8_out.committed_page_id {
        let conflicts = engine
            .storage()
            .execute_read(move |conn| crate::wiki::repository::list_unresolved_conflicts(conn, pid))
            .await?;
        conflicts.into_iter().last()
    } else {
        None
    };

    {
        let job_id = job.job_id;
        let step_key = format!("{idempotency_key}:stage9");
        let snap_id = stage2_out.snapshot_id;
        engine
            .storage()
            .execute_write(move |tx| {
                let out_json = serde_json::json!({ "flushed": flushed_count }).to_string();
                save_checkpoint_tx(
                    tx,
                    job_id,
                    PipelineStage::Stage9IndexesAndOutboxPublish,
                    &step_key,
                    "{}",
                    &out_json,
                    Some(snap_id),
                )?;
                update_job_status_tx(tx, job_id, CompilationJobStatus::Completed, None)?;
                Ok(())
            })
            .await?;
    }

    Ok((
        PipelineOutcome {
            job_id: job.job_id,
            snapshot_id: stage2_out.snapshot_id,
            deduplicated_snapshot: stage2_out.deduplicated,
            affected_pages: stage3_out.affected_pages,
            committed_page_id: stage8_out.committed_page_id,
            committed_revision_id: stage8_out.committed_revision_id,
            committed_revision_number: stage8_out.committed_revision_number,
            invalidated_summary_pages: stage8_out.invalidated_summary_pages,
            conflict: conflict_after_export.clone(),
            exported_to_disk: flushed_count > 0 && conflict_after_export.is_none(),
        },
        metrics,
    ))
}