// src/wiki/markdown_export.rs
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::error::StorageError;
use crate::wiki::models::PageId;
use crate::wiki::provenance::{compute_content_sha256, normalize_line_endings};

pub const OUTBOX_TOPIC_MARKDOWN_EXPORT: &str = "wiki.markdown_export";

/// Метаданные YAML-frontmatter страницы в `data/wiki/*.md` (ADR-0002, п. 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownFrontmatter {
    pub page_id: PageId,
    pub revision: u64,
    pub content_hash: String,
    pub schema_version: u32,
}

/// Полезная нагрузка записи в таблице `outbox` для отложенной публикации Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownOutboxPayload {
    pub page_id: PageId,
    pub revision_number: u64,
    pub schema_version: u32,
    pub markdown_rel_path: String,
    pub expected_previous_exported_hash: Option<String>,
    pub content_hash: String,
    pub markdown_body: String,
}

/// Результат попытки экспорта Markdown-файла из `outbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownExportResult {
    /// Файл успешно записан и атомарно заменён.
    Exported {
        full_path: PathBuf,
        exported_hash: String,
    },
    /// Обнаружена несохранённая ручная правка на диске (хеш файла != `expected_previous_exported_hash`).
    /// Файл на диске НЕ затирается.
    ManualEditConflictDetected {
        observed_disk_hash: String,
        observed_disk_content: String,
    },
}

/// Формирует полный текст Markdown-файла с каноническим YAML-frontmatter (ADR-0002).
pub fn render_markdown_with_frontmatter(
    fm: &MarkdownFrontmatter,
    markdown_body: &str,
) -> String {
    let normalized_body = normalize_line_endings(markdown_body);
    format!(
        "---\npage_id: \"{}\"\nrevision: {}\ncontent_hash: \"{}\"\nschema_version: {}\n---\n{}",
        fm.page_id, fm.revision, fm.content_hash, fm.schema_version, normalized_body
    )
}

/// Разбирает YAML-frontmatter и тело Markdown-файла.
pub fn parse_markdown_frontmatter(
    raw_file_content: &str,
) -> Result<(MarkdownFrontmatter, String), StorageError> {
    let normalized = normalize_line_endings(raw_file_content);
    let rest = normalized.strip_prefix("---\n").ok_or_else(|| {
        StorageError::Conflict("markdown file does not start with YAML frontmatter '---'".to_string())
    })?;

    let end_idx = rest.find("\n---\n").ok_or_else(|| {
        StorageError::Conflict("YAML frontmatter closing delimiter '---' not found".to_string())
    })?;

    let header_block = &rest[..end_idx];
    let body = &rest[end_idx + "\n---\n".len()..];

    let mut page_id: Option<PageId> = None;
    let mut revision: Option<u64> = None;
    let mut content_hash: Option<String> = None;
    let mut schema_version: Option<u32> = None;

    for line in header_block.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (key, val_raw) = trimmed.split_once(':').ok_or_else(|| {
            StorageError::Conflict(format!("invalid frontmatter line: '{trimmed}'"))
        })?;
        let key = key.trim();
        let val = val_raw.trim().trim_matches('"').trim_matches('\'');

        match key {
            "page_id" => {
                page_id = Some(PageId::parse_str(val).map_err(|e| {
                    StorageError::Conflict(format!("invalid page_id in frontmatter: {e}"))
                })?);
            }
            "revision" => {
                revision = Some(val.parse::<u64>().map_err(|e| {
                    StorageError::Conflict(format!("invalid revision in frontmatter: {e}"))
                })?);
            }
            "content_hash" => {
                content_hash = Some(val.to_string());
            }
            "schema_version" => {
                schema_version = Some(val.parse::<u32>().map_err(|e| {
                    StorageError::Conflict(format!("invalid schema_version in frontmatter: {e}"))
                })?);
            }
            _ => {}
        }
    }

    let fm = MarkdownFrontmatter {
        page_id: page_id.ok_or_else(|| {
            StorageError::Conflict("missing 'page_id' in frontmatter".to_string())
        })?,
        revision: revision.ok_or_else(|| {
            StorageError::Conflict("missing 'revision' in frontmatter".to_string())
        })?,
        content_hash: content_hash.ok_or_else(|| {
            StorageError::Conflict("missing 'content_hash' in frontmatter".to_string())
        })?,
        schema_version: schema_version.ok_or_else(|| {
            StorageError::Conflict("missing 'schema_version' in frontmatter".to_string())
        })?,
    };

    Ok((fm, body.to_string()))
}

/// Преобразует `slug` или заголовок в безопасное относительное имя `.md`-файла для Windows/NTFS.
/// Фильтрует `<>:"/\|?*`, зарезервированные имена (`CON`, `NUL`, `COM1..9`, `LPT1..9`),
/// завершающие точки/пробелы и ограничивает длину имени.
pub fn sanitize_windows_markdown_filename(slug_or_title: &str) -> Result<String, StorageError> {
    let trimmed = slug_or_title.trim();
    if trimmed.is_empty() {
        return Err(StorageError::Conflict(
            "page slug/title for filename must not be empty".to_string(),
        ));
    }

    let mut sanitized = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            sanitized.push('_');
        } else {
            sanitized.push(ch);
        }
    }

    // В Windows имена файлов не могут заканчиваться точкой или пробелом
    let mut base = sanitized
        .trim_matches(|c: char| c == '.' || c == ' ')
        .to_string();
    if base.is_empty() {
        base = "page".to_string();
    }

    // Ограничиваем длину основы до 120 символов (с запасом под MAX_PATH Windows)
    if base.chars().count() > 120 {
        base = base.chars().take(120).collect();
    }

    if is_windows_reserved_device_name(&base) {
        base = format!("_{base}");
    }

    if base.to_ascii_lowercase().ends_with(".md") {
        Ok(base)
    } else {
        Ok(format!("{base}.md"))
    }
}

/// Сравнивает два относительных пути Markdown регистронезависимо (семантика NTFS).
pub fn ntfs_paths_equal(a: &str, b: &str) -> bool {
    let norm_a = a.replace('\\', "/").to_lowercase();
    let norm_b = b.replace('\\', "/").to_lowercase();
    norm_a == norm_b
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Экспортирует ревизию страницы в `wiki_dir/<markdown_rel_path>` через temp-файл в том же каталоге
/// с проверкой отсутствия несохранённых ручных правок после `expected_previous_exported_hash`.
pub fn export_markdown_file_atomic(
    wiki_dir: &Path,
    payload: &MarkdownOutboxPayload,
    max_retries: u32,
    initial_backoff_ms: u64,
) -> Result<MarkdownExportResult, StorageError> {
    if payload
        .markdown_rel_path
        .split(['/', '\\'])
        .any(|seg| seg == "..")
    {
        return Err(StorageError::Conflict(format!(
            "markdown_rel_path contains parent directory traversal: '{}'",
            payload.markdown_rel_path
        )));
    }

    fs::create_dir_all(wiki_dir)?;
    let target_path = wiki_dir.join(&payload.markdown_rel_path);
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // Проверяем, не изменился ли ручной файл на диске после последней известной публикации
    if target_path.exists() {
        let existing_raw = fs::read_to_string(&target_path)?;
        let observed_body_hash = match parse_markdown_frontmatter(&existing_raw) {
            Ok((_fm, body)) => compute_content_sha256(&body),
            Err(_) => compute_content_sha256(&existing_raw),
        };

        // Если на диске уже лежит в точности публикуемая версия — идемпотентный успех
        if observed_body_hash == payload.content_hash {
            return Ok(MarkdownExportResult::Exported {
                full_path: target_path,
                exported_hash: payload.content_hash.clone(),
            });
        }

        match &payload.expected_previous_exported_hash {
            Some(expected_prev) if expected_prev != &observed_body_hash => {
                return Ok(MarkdownExportResult::ManualEditConflictDetected {
                    observed_disk_hash: observed_body_hash,
                    observed_disk_content: existing_raw,
                });
            }
            None => {
                // Файл появился на диске до первой публикации Jarvis — не затираем ручной файл
                return Ok(MarkdownExportResult::ManualEditConflictDetected {
                    observed_disk_hash: observed_body_hash,
                    observed_disk_content: existing_raw,
                });
            }
            _ => {}
        }
    }

    let fm = MarkdownFrontmatter {
        page_id: payload.page_id,
        revision: payload.revision_number,
        content_hash: payload.content_hash.clone(),
        schema_version: payload.schema_version,
    };
    let rendered = render_markdown_with_frontmatter(&fm, &payload.markdown_body);

    let parent_dir = target_path.parent().unwrap_or(wiki_dir);
    let temp_filename = format!(
        ".{}.tmp-{}",
        target_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("wiki"),
        Uuid::now_v7()
    );
    let temp_path = parent_dir.join(temp_filename);

    {
        let mut tmp_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&temp_path)?;
        tmp_file.write_all(rendered.as_bytes())?;
        tmp_file.sync_all()?;
    }

    let attempts = max_retries.max(1);
    let mut backoff_ms = initial_backoff_ms.max(5);
    let mut last_err: Option<std::io::Error> = None;

    for attempt in 1..=attempts {
        match fs::rename(&temp_path, &target_path) {
            Ok(()) => {
                return Ok(MarkdownExportResult::Exported {
                    full_path: target_path,
                    exported_hash: payload.content_hash.clone(),
                });
            }
            Err(err) => {
                last_err = Some(err);
                if attempt < attempts {
                    warn!(
                        attempt,
                        max_retries = attempts,
                        path = %target_path.display(),
                        "atomic rename busy/locked (Obsidian/AV); retrying after backoff"
                    );
                    thread::sleep(Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(1_000);
                }
            }
        }
    }

    let _ = fs::remove_file(&temp_path);
    Err(StorageError::Io(last_err.unwrap_or_else(|| {
        std::io::Error::other("atomic markdown export failed")
    })))
}