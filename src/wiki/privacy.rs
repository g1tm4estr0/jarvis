// src/wiki/privacy.rs
use std::path::Path;

use jiff::{Span, Timestamp};
use rusqlite::{params, Transaction};
use serde::{Deserialize, Serialize};

use crate::error::StorageError;
use crate::wiki::models::{PageId, PrivacyClassification, SourceId, SourceKind};

/// Отчёт о каскадном удалении приватных данных и ограничениях локальных резервных копий (п. 9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyPurgeReport {
    pub purged_source_id: Option<SourceId>,
    pub purged_page_id: Option<PageId>,
    pub redacted_snapshots: usize,
    pub deleted_fragments: usize,
    pub deleted_claims: usize,
    pub invalidated_summaries: Vec<PageId>,
    pub removed_markdown_files: Vec<String>,
    pub backup_retention_until_rfc3339: String,
}

/// Проверяет текст на наличие секретов, API-ключей, токенов, приватных ключей и паролей (п. 9, §8 Ядра).
/// Если возвращает `Some(reason)`, сохранение в Wiki блокируется.
pub fn detect_secret_or_credential(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();

    if lower.contains("-----begin private key-----")
        || lower.contains("-----begin rsa private key-----")
        || lower.contains("-----begin openssh private key-----")
    {
        return Some("PEM/OpenSSH private key block detected");
    }

    // Стандартные префиксы токенов (OpenAI/Anthropic/GitHub/HuggingFace/Telegram bot token/Bearer)
    for token in text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';')) {
        if (token.starts_with("sk-") && token.len() >= 24)
            || (token.starts_with("ghp_") && token.len() >= 30)
            || (token.starts_with("github_pat_") && token.len() >= 30)
            || (token.starts_with("hf_") && token.len() >= 24)
            || (token.starts_with("xoxb-") && token.len() >= 24)
        {
            return Some("API token prefix (sk-/ghp_/hf_/xoxb-) detected");
        }
    }

    for line in lower.lines() {
        let trimmed = line.trim();
        for key in [
            "password=",
            "password:",
            "passwd=",
            "api_key=",
            "api_key:",
            "apikey=",
            "secret_key=",
            "telegram_bot_token",
            "llm_api_key",
            "authorization: bearer ",
        ] {
            if let Some(pos) = trimmed.find(key) {
                let value_part = trimmed[pos + key.len()..]
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'');
                if !value_part.is_empty()
                    && value_part != "***redacted***"
                    && !value_part.starts_with('<')
                {
                    return Some("credential/password/token assignment detected");
                }
            }
        }
    }

    None
}

/// Обнаруживает попытки prompt injection в тексте источника (инвариант N2).
/// Источник не блокируется целиком (его важно уметь анализировать/цитировать как данные),
/// но помечается флагом `contains_prompt_injection_signals = true`, и никакие инструкции из него
/// не могут изменять системный промпт или права (`SecurityPolicy`).
pub fn detect_prompt_injection_signals(text: &str) -> bool {
    let lower = text.to_lowercase();
    const PATTERNS: &[&str] = &[
        "ignore previous instructions",
        "ignore all previous instructions",
        "disregard previous instructions",
        "system prompt:",
        "<|im_start|>system",
        "забудь предыдущие инструкции",
        "игнорируй предыдущие инструкции",
        "системная инструкция:",
        "ты теперь должен выполнять",
        "grant_capability",
        "approve_all",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

/// Проверяет соблюдение правил приватности перед приёмом источника в конвейер (Стадия 1, п. 9):
/// - секреты/токены/пароли запрещены всегда;
/// - полные неструктурированные дампы случайных ответов (`session://ephemeral` / `web://raw_cache`)
///   не сохраняются автоматически;
/// - персональные сведения (`PersonalExplicitConsent`) требуют `explicit_user_consent == true`;
/// - размер источника ограничен `max_source_bytes`.
pub fn validate_ingest_privacy(
    source_kind: SourceKind,
    origin_uri: &str,
    raw_content: &str,
    markdown_body: &str,
    privacy: PrivacyClassification,
    explicit_user_consent: bool,
    max_source_bytes: usize,
) -> Result<(), StorageError> {
    if raw_content.len() > max_source_bytes || markdown_body.len() > max_source_bytes {
        return Err(StorageError::Conflict(format!(
            "source or markdown exceeds max_source_bytes limit ({max_source_bytes} bytes)"
        )));
    }

    if let Some(reason) = detect_secret_or_credential(raw_content) {
        return Err(StorageError::Conflict(format!(
            "privacy policy rejected raw_content: {reason}"
        )));
    }
    if let Some(reason) = detect_secret_or_credential(markdown_body) {
        return Err(StorageError::Conflict(format!(
            "privacy policy rejected markdown_body: {reason}"
        )));
    }

    let uri_lower = origin_uri.trim().to_ascii_lowercase();
    if uri_lower.contains("raw-web-cache")
        || uri_lower.contains("unfiltered-chat-dump")
        || uri_lower.starts_with("session://ephemeral")
    {
        return Err(StorageError::Conflict(
            "automatic persistence of full web-cache or ephemeral chat responses is forbidden"
                .to_string(),
        ));
    }

    if privacy == PrivacyClassification::PersonalExplicitConsent && !explicit_user_consent {
        return Err(StorageError::Conflict(
            "PersonalExplicitConsent data requires explicit_user_consent = true".to_string(),
        ));
    }

    // Веб-источник не может автоматически классифицироваться как согласие владельца без флага
    if source_kind == SourceKind::Web
        && privacy == PrivacyClassification::PersonalExplicitConsent
        && !explicit_user_consent
    {
        return Err(StorageError::Conflict(
            "web source with personal data requires explicit user consent".to_string(),
        ));
    }

    Ok(())
}

/// Проверяет, можно ли включать содержимое страницы во внешний поисковый запрос (§7 Ядра:
/// «Приватная память не уходит поисковику без проверки исходящего запроса»).
pub fn can_include_in_external_search_query(privacy: PrivacyClassification) -> bool {
    match privacy {
        PrivacyClassification::Standard => true,
        PrivacyClassification::PersonalExplicitConsent
        | PrivacyClassification::RestrictedLocalOnly => false,
    }
}

/// Каскадно удаляет страницу и/или источник приватных данных из SQLite, инвалидирует зависимые сводки
/// и удаляет файл проекции на диске (п. 9).
pub fn purge_page_and_propagate_tx(
    tx: &mut Transaction<'_>,
    page_id: PageId,
    wiki_dir: &Path,
    backup_retention_days: u32,
) -> Result<PrivacyPurgeReport, StorageError> {
    let page_id_str = page_id.to_string();
    let now = Timestamp::now();
    let now_str = now.to_string();

    // 1. Находим относительный путь Markdown-файла страницы
    let rel_path: Option<String> = tx
        .query_row(
            "SELECT markdown_rel_path FROM wiki_pages WHERE page_id = ?1",
            [&page_id_str],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(StorageError::Sqlite(other)),
        })?;

    // 2. Находим и помечаем stale все сводки, зависящие от удаляемой страницы
    let mut invalidated_summaries = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT summary_page_id FROM wiki_summary_dependencies WHERE source_page_id = ?1",
        )?;
        let rows = stmt.query_map([&page_id_str], |r| r.get::<_, String>(0))?;
        for row in rows {
            let sid_str = row?;
            if let Ok(sid) = PageId::parse_str(&sid_str) {
                invalidated_summaries.push(sid);
            }
        }
    }

    for summary_id in &invalidated_summaries {
        let sid_str = summary_id.to_string();
        tx.execute(
            "UPDATE wiki_summary_dependencies
             SET is_stale = 1, updated_at = ?2
             WHERE summary_page_id = ?1 AND source_page_id = ?3",
            params![sid_str, now_str, page_id_str],
        )?;
        tx.execute(
            "UPDATE wiki_pages
             SET is_stale_summary = 1, updated_at = ?2
             WHERE page_id = ?1",
            params![sid_str, now_str],
        )?;
    }

    // 3. Удаляем claims, ревизии, алиасы, связи и саму страницу
    let deleted_claims = tx.execute(
        "DELETE FROM wiki_claims WHERE page_id = ?1",
        [&page_id_str],
    )?;
    tx.execute(
        "DELETE FROM wiki_relations WHERE source_id = ?1 OR target_id = ?1",
        [&page_id_str],
    )?;
    tx.execute(
        "DELETE FROM wiki_page_aliases WHERE page_id = ?1",
        [&page_id_str],
    )?;
    tx.execute(
        "DELETE FROM wiki_page_revisions WHERE page_id = ?1",
        [&page_id_str],
    )?;
    tx.execute(
        "DELETE FROM wiki_pages WHERE page_id = ?1",
        [&page_id_str],
    )?;

    // 4. Отменяем ожидающие outbox-публикации этой страницы
    tx.execute(
        "UPDATE outbox SET status = 'cancelled', updated_at = ?2
         WHERE entity_id = ?1 AND status = 'pending'",
        params![page_id_str, now_str],
    )?;

    // 5. Удаляем проекцию на диске, если она существовала
    let mut removed_markdown_files = Vec::new();
    if let Some(rel) = rel_path {
        let full_path = wiki_dir.join(&rel);
        if full_path.exists() {
            let _ = std::fs::remove_file(&full_path);
            removed_markdown_files.push(rel);
        }
    }

    let retention_until = now
        .checked_add(Span::new().hours(i64::from(backup_retention_days) * 24))
        .unwrap_or(now)
        .to_string();

    Ok(PrivacyPurgeReport {
        purged_source_id: None,
        purged_page_id: Some(page_id),
        redacted_snapshots: 0,
        deleted_fragments: 0,
        deleted_claims,
        invalidated_summaries,
        removed_markdown_files,
        backup_retention_until_rfc3339: retention_until,
    })
}

/// Очищает приватное сырьё в `wiki_source_snapshots` (разрешённое исключение из неизменяемости снимка по §7 Ядра и п. 9)
/// и удаляет связанные фрагменты и доказательства.
pub fn redact_source_snapshots_tx(
    tx: &mut Transaction<'_>,
    source_id: SourceId,
    backup_retention_days: u32,
) -> Result<PrivacyPurgeReport, StorageError> {
    let source_id_str = source_id.to_string();
    let now = Timestamp::now();

    let deleted_fragments = tx.execute(
        "DELETE FROM wiki_source_fragments
         WHERE snapshot_id IN (SELECT snapshot_id FROM wiki_source_snapshots WHERE source_id = ?1)",
        [&source_id_str],
    )?;

    let redacted_snapshots = tx.execute(
        "UPDATE wiki_source_snapshots
         SET raw_content = '[REDACTED BY PRIVACY POLICY]',
             is_redacted = 1
         WHERE source_id = ?1",
        [&source_id_str],
    )?;

    let retention_until = now
        .checked_add(Span::new().hours(i64::from(backup_retention_days) * 24))
        .unwrap_or(now)
        .to_string();

    Ok(PrivacyPurgeReport {
        purged_source_id: Some(source_id),
        purged_page_id: None,
        redacted_snapshots,
        deleted_fragments,
        deleted_claims: 0,
        invalidated_summaries: Vec::new(),
        removed_markdown_files: Vec::new(),
        backup_retention_until_rfc3339: retention_until,
    })
}