// src/wiki/markdown_import.rs
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use similar::TextDiff;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::StorageError;
use crate::wiki::markdown_export::{
    ntfs_paths_equal, parse_markdown_frontmatter, sanitize_windows_markdown_filename,
};
use crate::wiki::models::{
    DeterministicIngestInput, MarkdownFileImportStatus, MarkdownScanReport, SourceKind,
};
use crate::wiki::provenance::{compute_content_sha256, normalize_line_endings};
use crate::wiki::repository::{
    get_page, get_page_revision, insert_candidate_page_revision_tx, insert_markdown_import_tx,
    insert_sync_conflict_tx, list_active_pages, update_page_markdown_path_tx,
};
use crate::wiki::WikiEngine;

/// Дескриптор сигнального файлового наблюдателя `notify` (п. 6: watcher только сигнализирует).
pub struct MarkdownWatcherHandle {
    _watcher: RecommendedWatcher,
    signal_rx: mpsc::Receiver<()>,
}

impl MarkdownWatcherHandle {
    /// Запускает неблокирующий watcher каталога `wiki_dir`, который отправляет сигнал при изменениях `.md` файлов.
    pub fn start(wiki_dir: &Path) -> Result<Self, StorageError> {
        std::fs::create_dir_all(wiki_dir)?;
        let (signal_tx, signal_rx) = mpsc::channel::<()>(16);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                if is_relevant_markdown_fs_event(&event) {
                    let _ = signal_tx.try_send(());
                }
            }
        })
        .map_err(|e| StorageError::Conflict(format!("failed to initialize notify watcher: {e}")))?;

        watcher
            .watch(wiki_dir, RecursiveMode::NonRecursive)
            .map_err(|e| StorageError::Conflict(format!("failed to watch wiki_dir: {e}")))?;

        Ok(Self {
            _watcher: watcher,
            signal_rx,
        })
    }

    /// Ожидает сигнал от файловой системы и выдерживает окно debounce (`save-through-rename`),
    /// сливая серию быстрых файловых событий (запись `.tmp` -> rename в `.md`) в один запуск сканера.
    pub async fn wait_debounced_signal(
        &mut self,
        debounce_ms: u64,
        cancel: &CancellationToken,
    ) -> bool {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return false,
            recv = self.signal_rx.recv() => {
                if recv.is_none() {
                    return false;
                }
            }
        }

        let window = Duration::from_millis(debounce_ms.max(20));
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return false,
                res = tokio::time::timeout(window, self.signal_rx.recv()) => {
                    match res {
                        Ok(Some(())) => continue,
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }

        true
    }
}

fn is_relevant_markdown_fs_event(event: &Event) -> bool {
    if !matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) {
        return false;
    }

    event.paths.iter().any(|p| {
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if is_temporary_or_hidden_file(name) {
            return false;
        }
        name.to_ascii_lowercase().ends_with(".md")
    })
}

fn is_temporary_or_hidden_file(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.starts_with('.')
        || lower.ends_with(".tmp")
        || lower.ends_with(".swp")
        || lower.ends_with('~')
        || lower.contains(".jarvis_tmp_")
}

/// Вычисляет текстовый unified diff между базовой ревизией в БД и ручной правкой на диске (`similar`).
pub fn compute_markdown_unified_diff(base_markdown: &str, manual_markdown: &str) -> String {
    let norm_base = normalize_line_endings(base_markdown);
    let norm_manual = normalize_line_endings(manual_markdown);
    TextDiff::from_lines(&norm_base, &norm_manual)
        .unified_diff()
        .context_radius(3)
        .header("db_revision", "manual_disk_edit")
        .to_string()
}

/// Импортирует один `.md`-файл из `data/wiki/` с проверкой собственного экспорта,
/// обработки `save-through-rename`, переименования файла и конфликтов базовой ревизии.
pub async fn import_single_markdown_file(
    engine: &WikiEngine,
    file_rel_path: &str,
    cancel_token: CancellationToken,
) -> Result<MarkdownFileImportStatus, StorageError> {
    if cancel_token.is_cancelled() {
        return Err(StorageError::Conflict("import cancelled".to_string()));
    }

    let sanitized_rel_path = sanitize_windows_markdown_filename(file_rel_path)?;
    let full_path = engine.wiki_dir().join(&sanitized_rel_path);

    let raw_disk_text = read_markdown_file_with_retry(&full_path, 3, 25).await?;
    let normalized_full_file = normalize_line_endings(&raw_disk_text);
    let observed_file_hash = compute_content_sha256(&normalized_full_file);

    let (frontmatter, parsed_body) = parse_markdown_frontmatter(&normalized_full_file)?;
    let normalized_body = normalize_line_endings(&parsed_body);
    let observed_body_hash = compute_content_sha256(&normalized_body);

    let page_id = frontmatter.page_id;
    let (existing_page_opt, current_rev_opt) = {
        engine
            .storage()
            .execute_read(move |conn| {
                let p = get_page(conn, page_id)?;
                let rev = match p.as_ref().and_then(|page| page.current_revision_id) {
                    Some(rid) => get_page_revision(conn, rid)?,
                    None => None,
                };
                Ok((p, rev))
            })
            .await?
    };

    let Some(existing_page) = existing_page_opt else {
        return Err(StorageError::NotFound {
            entity: "wiki_page",
            id: page_id.to_string(),
        });
    };

    let path_changed = !ntfs_paths_equal(&existing_page.markdown_rel_path, &sanitized_rel_path);

    let is_unchanged_own_export = existing_page
        .last_exported_hash
        .as_deref()
        .map(|h| h == observed_file_hash)
        .unwrap_or(false)
        || current_rev_opt
            .as_ref()
            .map(|rev| {
                rev.revision_number == frontmatter.revision
                    && rev.content_hash == observed_body_hash
            })
            .unwrap_or(false);

    if is_unchanged_own_export {
        if path_changed {
            let old_rel = existing_page.markdown_rel_path.clone();
            let new_rel = sanitized_rel_path.clone();
            engine
                .storage()
                .execute_write(move |tx| update_page_markdown_path_tx(tx, page_id, &new_rel))
                .await?;
            return Ok(MarkdownFileImportStatus::RenamedInPlace {
                page_id,
                old_rel_path: old_rel,
                new_rel_path: sanitized_rel_path,
            });
        }
        return Ok(MarkdownFileImportStatus::SkippedOwnExport);
    }

    if path_changed {
        let new_rel = sanitized_rel_path.clone();
        engine
            .storage()
            .execute_write(move |tx| update_page_markdown_path_tx(tx, page_id, &new_rel))
            .await?;
    }

    if frontmatter.revision != existing_page.current_revision_number {
        let db_body = current_rev_opt
            .as_ref()
            .map(|r| r.markdown_body.as_str())
            .unwrap_or("");
        let unified_diff = compute_markdown_unified_diff(db_body, &normalized_body);
        let competing_payload = format!(
            "{normalized_body}\n\n<!-- UNIFIED_DIFF_AGAINST_DB_REV_{} -->\n{unified_diff}",
            existing_page.current_revision_number
        );

        let schema_version = engine.config().frontmatter_schema_version;
        let title_clone = existing_page.title.clone();
        let rel_clone = sanitized_rel_path.clone();
        let file_hash_clone = observed_file_hash.clone();
        let body_hash_clone = observed_body_hash.clone();
        let norm_body_clone = normalized_body.clone();
        let actual_rev = existing_page.current_revision_number;
        let expected_rev = frontmatter.revision;

        let (import_rec, conflict_rec) = engine
            .storage()
            .execute_write(move |tx| {
                let candidate_rev = insert_candidate_page_revision_tx(
                    tx,
                    page_id,
                    Some(expected_rev),
                    actual_rev + 1,
                    &title_clone,
                    &norm_body_clone,
                    &body_hash_clone,
                    schema_version,
                )?;
                let imp = insert_markdown_import_tx(
                    tx,
                    page_id,
                    &rel_clone,
                    &file_hash_clone,
                    Some(expected_rev),
                    Some(candidate_rev.revision_id),
                    "conflict",
                )?;
                let conflict = insert_sync_conflict_tx(
                    tx,
                    page_id,
                    expected_rev,
                    actual_rev,
                    Some(file_hash_clone),
                    "manual_import_base_revision_mismatch",
                    &competing_payload,
                )?;
                Ok((imp, conflict))
            })
            .await?;

        return Ok(MarkdownFileImportStatus::ConflictRecorded {
            import_id: import_rec.import_id,
            page_id,
            conflict_id: conflict_rec.conflict_id,
            unified_diff,
        });
    }

    let schema_version = engine.config().frontmatter_schema_version;
    let title_clone = existing_page.title.clone();
    let rel_clone = sanitized_rel_path.clone();
    let file_hash_clone = observed_file_hash.clone();
    let body_hash_clone = observed_body_hash.clone();
    let norm_body_clone = normalized_body.clone();
    let base_rev = existing_page.current_revision_number;

    let (candidate_rev, import_rec) = engine
        .storage()
        .execute_write(move |tx| {
            let cand = insert_candidate_page_revision_tx(
                tx,
                page_id,
                Some(base_rev),
                base_rev + 1,
                &title_clone,
                &norm_body_clone,
                &body_hash_clone,
                schema_version,
            )?;
            let imp = insert_markdown_import_tx(
                tx,
                page_id,
                &rel_clone,
                &file_hash_clone,
                Some(base_rev),
                Some(cand.revision_id),
                "imported_manual_edit",
            )?;
            Ok((cand, imp))
        })
        .await?;

    {
        let file_hash_for_sync = observed_file_hash.clone();
        engine
            .storage()
            .execute_write(move |tx| {
                tx.execute(
                    "UPDATE wiki_pages SET last_exported_hash = ?2 WHERE page_id = ?1",
                    rusqlite::params![page_id.to_string(), file_hash_for_sync],
                )?;
                Ok(())
            })
            .await?;
    }

    let slug_stem = sanitized_rel_path
        .strip_suffix(".md")
        .unwrap_or(&existing_page.slug)
        .to_string();

    let ingest_input = DeterministicIngestInput {
        idempotency_key: format!("md-import:{}:{}", page_id, observed_file_hash),
        source_kind: SourceKind::MarkdownImport,
        origin_uri: format!("wiki://{sanitized_rel_path}"),
        raw_content: normalized_body.clone(),
        published_at: None,
        updated_at: None,
        parser_version: "md-import-v1".to_string(),
        privacy: existing_page.privacy,
        explicit_user_consent: true,
        target_page_id: Some(page_id),
        target_page_slug: slug_stem,
        target_page_title: existing_page.title.clone(),
        target_page_aliases: existing_page.aliases.clone(),
        is_summary_page: existing_page.is_summary_page,
        expected_base_revision: Some(base_rev),
        new_markdown_body: normalized_body,
        claims: Vec::new(),
        relations: Vec::new(),
    };

    let outcome = engine
        .run_deterministic_ingest(ingest_input, cancel_token)
        .await?;

    if let Some(conflict) = outcome.conflict {
        return Ok(MarkdownFileImportStatus::ConflictRecorded {
            import_id: import_rec.import_id,
            page_id,
            conflict_id: conflict.conflict_id,
            unified_diff: String::new(),
        });
    }

    Ok(MarkdownFileImportStatus::ImportedManualEdit {
        import_id: import_rec.import_id,
        page_id,
        candidate_revision_id: candidate_rev.revision_id,
        committed_revision_number: outcome.committed_revision_number.unwrap_or(base_rev + 1),
    })
}

/// Периодическое сканирование каталога `data/wiki/` — источник истины для импорта (п. 6).
pub async fn scan_and_import_wiki_dir(
    engine: &WikiEngine,
    cancel_token: CancellationToken,
) -> Result<MarkdownScanReport, StorageError> {
    let wiki_dir = engine.wiki_dir();
    std::fs::create_dir_all(wiki_dir)?;

    let mut report = MarkdownScanReport::default();
    let mut disk_md_files = Vec::new();

    for entry_res in std::fs::read_dir(wiki_dir)? {
        let entry = entry_res?;
        let file_type = entry.file_type()?;
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        if is_temporary_or_hidden_file(&file_name) {
            continue;
        }
        if file_name.to_ascii_lowercase().ends_with(".md") {
            disk_md_files.push(file_name);
        }
    }
    disk_md_files.sort();

    let mut seen_page_ids = BTreeSet::new();

    for rel_name in &disk_md_files {
        if cancel_token.is_cancelled() {
            return Err(StorageError::Conflict("scan cancelled".to_string()));
        }
        report.scanned_files += 1;

        let full_path = wiki_dir.join(rel_name);
        if let Ok(raw) = std::fs::read_to_string(&full_path) {
            if let Ok((fm, _)) = parse_markdown_frontmatter(&normalize_line_endings(&raw)) {
                seen_page_ids.insert(fm.page_id);
            }
        }

        match import_single_markdown_file(engine, rel_name, cancel_token.clone()).await? {
            MarkdownFileImportStatus::SkippedOwnExport => {
                report.skipped_own_exports += 1;
            }
            MarkdownFileImportStatus::RenamedInPlace {
                page_id,
                old_rel_path,
                new_rel_path,
            } => {
                seen_page_ids.insert(page_id);
                report
                    .renamed_pages
                    .push((page_id, old_rel_path, new_rel_path));
            }
            MarkdownFileImportStatus::ImportedManualEdit {
                page_id,
                candidate_revision_id,
                ..
            } => {
                seen_page_ids.insert(page_id);
                report
                    .imported_revisions
                    .push((page_id, candidate_revision_id));
            }
            MarkdownFileImportStatus::ConflictRecorded {
                page_id,
                conflict_id,
                ..
            } => {
                seen_page_ids.insert(page_id);
                report.conflicts.push(conflict_id);
            }
        }
    }

    let active_pages = engine.storage().execute_read(list_active_pages).await?;
    for page in active_pages {
        let on_disk_by_path = disk_md_files
            .iter()
            .any(|f| ntfs_paths_equal(f, &page.markdown_rel_path));
        if !seen_page_ids.contains(&page.page_id) && !on_disk_by_path {
            report.missing_projection_pages.push(page.page_id);
        }
    }

    Ok(report)
}

async fn read_markdown_file_with_retry(
    path: &Path,
    max_retries: u32,
    initial_backoff_ms: u64,
) -> Result<String, StorageError> {
    let mut attempt = 0;
    let mut delay_ms = initial_backoff_ms.max(10);
    loop {
        match std::fs::read_to_string(path) {
            Ok(content) => return Ok(content),
            Err(err) if attempt < max_retries => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                delay_ms = (delay_ms * 2).min(500);
                let _ = err;
            }
            Err(err) => return Err(StorageError::Io(err)),
        }
    }
}