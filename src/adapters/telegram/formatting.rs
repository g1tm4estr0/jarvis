// src/adapters/telegram/formatting.rs
use crate::adapters::telegram::TELEGRAM_MAX_MESSAGE_CHARS;
use crate::skills::types::VerificationState;

/// Безопасное экранирование произвольного текста для Telegram `parse_mode = "HTML"` (п. 2 `6.md`).
pub fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Форматирует сегмент ответа в безопасный Telegram HTML с явной пометкой статуса верификации (инвариант N12).
pub fn format_response_html(text: &str, verification_state: VerificationState) -> String {
    let escaped = escape_html(text.trim());
    match verification_state {
        VerificationState::Supported => escaped,
        VerificationState::Unverified => {
            format!("<i>[Не проверено]</i>\n{escaped}")
        }
        VerificationState::Assumption => {
            format!("<i>[Допущение]</i>\n{escaped}")
        }
        VerificationState::Disputed => {
            format!("<b>[Оспаривается в источниках]</b>\n{escaped}")
        }
    }
}

/// Разбивает длинный текст на части не длиннее `max_chars` символов (по умолчанию 4096),
/// предпочитая границы абзацев (`\n\n`), строк (`\n`) или пробелов и не разрезая UTF-8/HTML-сущности.
pub fn chunk_telegram_message(text: &str, max_chars: usize) -> Vec<String> {
    let limit = if max_chars == 0 {
        TELEGRAM_MAX_MESSAGE_CHARS
    } else {
        max_chars
    };

    if text.is_empty() {
        return vec![String::new()];
    }

    let total_chars = text.chars().count();
    if total_chars <= limit {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text;

    while !remaining.is_empty() {
        let char_count = remaining.chars().count();
        if char_count <= limit {
            chunks.push(remaining.to_string());
            break;
        }

        // Находим байтовую границу для `limit` символов.
        let max_byte_idx = remaining
            .char_indices()
            .nth(limit)
            .map(|(idx, _)| idx)
            .unwrap_or(remaining.len());

        let window = &remaining[..max_byte_idx];

        // Ищем удобную точку разрыва: двойной перевод строки -> перевод строки -> пробел.
        let mut split_byte_idx = window
            .rfind("\n\n")
            .filter(|&pos| pos >= max_byte_idx / 3)
            .map(|pos| pos + 2)
            .or_else(|| {
                window
                    .rfind('\n')
                    .filter(|&pos| pos >= max_byte_idx / 3)
                    .map(|pos| pos + 1)
            })
            .or_else(|| {
                window
                    .rfind(' ')
                    .filter(|&pos| pos >= max_byte_idx / 3)
                    .map(|pos| pos + 1)
            })
            .unwrap_or(max_byte_idx);

        // Защита от разрезания HTML-сущности (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`).
        if let Some(amp_pos) = remaining[..split_byte_idx].rfind('&') {
            if split_byte_idx - amp_pos <= 6 && !remaining[amp_pos..split_byte_idx].contains(';') {
                if amp_pos > 0 {
                    split_byte_idx = amp_pos;
                }
            }
        }

        let part = remaining[..split_byte_idx].trim_end();
        if !part.is_empty() {
            chunks.push(part.to_string());
        }
        remaining = remaining[split_byte_idx..].trim_start_matches('\n');
    }

    chunks
}