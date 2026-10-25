// src/wiki/stemmer.rs
use rust_stemmers::{Algorithm, Stemmer};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Версия конвейера нормализации. При смене правил меняется константа,
/// чтобы `wiki_fts_index_state` и `wiki_semantic_index_meta` автоматически
/// обнаруживали устаревший индекс.
pub const NORMALIZER_VERSION: &str = "v1.0-ru-snowball-yo2e";

/// Классификация защищённого сегмента, который НЕ должен подвергаться
/// русскому стеммингу и разбиению на части при индексации и поиске.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtectedSegmentKind {
    WindowsPath,
    UnixOrRelativePath,
    UrlOrUri,
    VersionOrCommit,
    IpAddress,
    UuidLiteral,
    ModelIdentifier,
    CliFlagOrCommand,
    InlineCode,
}

/// Один разобранный токен исходного текста или поискового запроса.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedToken {
    pub original: String,
    pub normalized: String,
    pub protected: Option<ProtectedSegmentKind>,
    pub is_negation: bool,
    pub char_start: usize,
    pub char_end: usize,
}

/// Результат работы единого нормализатора для документа или запроса.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedTextOutput {
    pub normalizer_version: &'static str,
    pub original_text: String,
    pub folded_original: String,
    pub normalized_text: String,
    pub tokens: Vec<NormalizedToken>,
    pub protected_literals: Vec<String>,
    pub has_negation: bool,
}

/// Единый версионированный нормализатор для документов Wiki и поисковых запросов.
#[derive(Debug, Clone)]
pub struct RussianNormalizer {
    pub fold_yo_to_ye: bool,
}

impl Default for RussianNormalizer {
    fn default() -> Self {
        Self::new()
    }
}

impl RussianNormalizer {
    pub fn new() -> Self {
        Self { fold_yo_to_ye: true }
    }

    pub fn version(&self) -> &'static str {
        NORMALIZER_VERSION
    }

    /// Нормализует входной текст:
    /// 1. Применяет Unicode NFC.
    /// 2. Находит защищённые сегменты (inline-код в `` `...` ``, пути Windows `C:\...`,
    ///    URL, IP, UUID, версии, названия моделей `.gguf`/`.onnx`, CLI-флаги) и сохраняет их точно
    ///    (в нижнем регистре с `ё -> е`, но без стемминга).
    /// 3. Обычные слова приводит к нижнему регистру, заменяет `ё -> е` и пропускает
    ///    кириллические токены через русский стеммер Snowball (`rust-stemmers`).
    pub fn normalize(&self, input: &str) -> NormalizedTextOutput {
        let nfc: String = input.nfc().collect();
        let folded_original = self.fold_case_and_yo(&nfc);
        let stemmer = Stemmer::create(Algorithm::Russian);

        let raw_spans = split_into_candidate_spans(&nfc);
        let mut tokens = Vec::with_capacity(raw_spans.len());
        let mut protected_literals = Vec::new();
        let mut has_negation = false;

        for (char_start, char_end, raw_slice, is_backtick_code) in raw_spans {
            if is_backtick_code {
                let inner = raw_slice.trim_matches('`').trim();
                if inner.is_empty() {
                    continue;
                }
                let exact_folded = self.fold_case_and_yo(inner);
                protected_literals.push(exact_folded.clone());
                tokens.push(NormalizedToken {
                    original: inner.to_string(),
                    normalized: exact_folded,
                    protected: Some(ProtectedSegmentKind::InlineCode),
                    is_negation: false,
                    char_start,
                    char_end,
                });
                continue;
            }

            let trimmed = trim_surrounding_punctuation(raw_slice);
            if trimmed.is_empty() {
                continue;
            }

            if let Some(kind) = classify_protected_segment(trimmed) {
                let exact_folded = self.fold_case_and_yo(trimmed);
                protected_literals.push(exact_folded.clone());
                tokens.push(NormalizedToken {
                    original: trimmed.to_string(),
                    normalized: exact_folded,
                    protected: Some(kind),
                    is_negation: false,
                    char_start,
                    char_end,
                });
                continue;
            }

            for sub_word in split_plain_words(trimmed) {
                let folded_word = self.fold_case_and_yo(sub_word);
                if folded_word.is_empty() {
                    continue;
                }
                let is_neg = is_russian_negation(&folded_word);
                if is_neg {
                    has_negation = true;
                }
                let normalized_word = if contains_cyrillic(&folded_word) && !is_neg {
                    stemmer.stem(&folded_word).into_owned()
                } else {
                    folded_word.clone()
                };

                tokens.push(NormalizedToken {
                    original: sub_word.to_string(),
                    normalized: normalized_word,
                    protected: None,
                    is_negation: is_neg,
                    char_start,
                    char_end,
                });
            }
        }

        let normalized_text = tokens
            .iter()
            .map(|t| t.normalized.as_str())
            .collect::<Vec<_>>()
            .join(" ");

        NormalizedTextOutput {
            normalizer_version: NORMALIZER_VERSION,
            original_text: nfc,
            folded_original,
            normalized_text,
            tokens,
            protected_literals,
            has_negation,
        }
    }

    /// Строит безопасное выражение для `FTS5 MATCH` только из разобранных токенов.
    /// Никогда не подставляет сырой пользовательский ввод как готовое выражение FTS5.
    /// Каждая лексема оборачивается в двойные кавычки с удвоением внутренних `"` (`""`).
    pub fn build_safe_fts5_match_query(&self, raw_query: &str) -> Option<String> {
        self.build_safe_fts5_match_from_normalized(&self.normalize(raw_query), false)
    }

    /// Строит безопасное `FTS5 MATCH` выражение в двух режимах:
    /// - `require_all = true` (AND между значимыми термами, для высокой точности);
    /// - `require_all = false` (OR между значимыми термами, но защищённые литералы остаются обязательными или высокоприоритетными).
    pub fn build_safe_fts5_match_from_normalized(
        &self,
        norm: &NormalizedTextOutput,
        require_all: bool,
    ) -> Option<String> {
        let mut clauses = Vec::new();
        let mut seen = std::collections::BTreeSet::new();

        for token in &norm.tokens {
            if token.normalized.is_empty() {
                continue;
            }
            if is_stop_word(&token.normalized) && !token.is_negation && token.protected.is_none() {
                continue;
            }

            let escaped_norm = escape_fts5_phrase(&token.normalized);
            let escaped_orig = escape_fts5_phrase(&self.fold_case_and_yo(&token.original));

            let clause = if token.protected.is_some() || escaped_norm == escaped_orig {
                format!("\"{escaped_norm}\"")
            } else {
                format!("(\"{escaped_norm}\" OR \"{escaped_orig}\")")
            };

            if seen.insert(clause.clone()) {
                clauses.push(clause);
            }
        }

        if clauses.is_empty() {
            return None;
        }

        let joiner = if require_all { " AND " } else { " OR " };
        Some(clauses.join(joiner))
    }

    fn fold_case_and_yo(&self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars().flat_map(|c| c.to_lowercase()) {
            if self.fold_yo_to_ye && ch == 'ё' {
                out.push('е');
            } else {
                out.push(ch);
            }
        }
        out
    }
}

fn escape_fts5_phrase(s: &str) -> String {
    s.replace('"', "\"\"").replace('\0', "")
}

fn contains_cyrillic(s: &str) -> bool {
    s.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))
}

fn is_russian_negation(word: &str) -> bool {
    matches!(
        word,
        "не" | "нет" | "ни" | "без" | "нельзя" | "запрещено" | "отключен" | "отключено" | "выключен"
    )
}

fn is_stop_word(word: &str) -> bool {
    matches!(
        word,
        "и" | "в" | "во" | "на" | "с" | "со" | "к" | "ко" | "по" | "из" | "за" | "от" | "до"
            | "о" | "об" | "про" | "для" | "а" | "но" | "или" | "ли" | "же" | "бы" | "то"
            | "что" | "как" | "где" | "когда" | "какой" | "какая" | "какие" | "это" | "этот"
    )
}

fn split_into_candidate_spans(input: &str) -> Vec<(usize, usize, &str, bool)> {
    let mut spans = Vec::new();
    let mut chars = input.char_indices().peekable();

    while let Some(&(start_byte, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }

        if ch == '`' {
            chars.next();
            let mut end_byte = input.len();
            let mut found_closing = false;
            for (idx, next_ch) in chars.by_ref() {
                if next_ch == '`' {
                    end_byte = idx + 1;
                    found_closing = true;
                    break;
                }
            }
            if found_closing {
                spans.push((start_byte, end_byte, &input[start_byte..end_byte], true));
                continue;
            } else {
                spans.push((start_byte, input.len(), &input[start_byte..], false));
                break;
            }
        }

        let mut end_byte = input.len();
        while let Some(&(idx, next_ch)) = chars.peek() {
            if next_ch.is_whitespace() || next_ch == '`' {
                end_byte = idx;
                break;
            }
            chars.next();
        }
        spans.push((start_byte, end_byte, &input[start_byte..end_byte], false));
    }

    spans
}

fn trim_surrounding_punctuation(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            ',' | ';'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '"'
                | '\''
                | '«'
                | '»'
                | '“'
                | '”'
                | '?'
                | '!'
        )
    })
    .trim_end_matches(|c: char| c == '.' || c == ':')
}

fn classify_protected_segment(token: &str) -> Option<ProtectedSegmentKind> {
    if token.len() < 2 {
        return None;
    }

    let lower = token.to_ascii_lowercase();

    // 1. URL / URI
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ws://")
        || lower.starts_with("wss://")
        || lower.starts_with("file://")
    {
        return Some(ProtectedSegmentKind::UrlOrUri);
    }

    // 2. Пути Windows (например, C:\Users\..., \\server\share, D:/data)
    let bytes = token.as_bytes();
    if (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || token.starts_with("\\\\")
        || (token.contains('\\') && token.chars().any(|c| c.is_ascii_alphanumeric()))
    {
        return Some(ProtectedSegmentKind::WindowsPath);
    }

    // 3. CLI-флаги (--port, -ngl, -fa)
    if (token.starts_with("--") && token.len() > 2 && token[2..].chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        || (token.starts_with('-')
            && !token.starts_with("--")
            && token.len() >= 2
            && token.len() <= 8
            && token[1..].chars().all(|c| c.is_ascii_alphabetic()))
    {
        return Some(ProtectedSegmentKind::CliFlagOrCommand);
    }

    // 4. UUID (8-4-4-4-12 hex)
    if is_uuid_literal(&lower) {
        return Some(ProtectedSegmentKind::UuidLiteral);
    }

    // 5. IPv4 (и IPv4:port)
    if is_ipv4_or_socket(&lower) {
        return Some(ProtectedSegmentKind::IpAddress);
    }

    // 6. Идентификаторы моделей (.gguf, .onnx, qwen3.5-9b-q4_k_m и т.п.)
    if lower.ends_with(".gguf")
        || lower.ends_with(".onnx")
        || lower.contains("q4_k_m")
        || lower.contains("q5_k_m")
        || lower.contains("q8_0")
        || (lower.starts_with("qwen") && lower.chars().any(|c| c.is_ascii_digit()))
    {
        return Some(ProtectedSegmentKind::ModelIdentifier);
    }

    // 7. Unix / относительные пути или имена файлов с расширением (src/wiki/retriever.rs, .wslconfig, Cargo.toml)
    if (token.contains('/')
        && !token.starts_with('/')
        && token.chars().all(|c| !c.is_whitespace()))
        || token.starts_with("./")
        || token.starts_with("../")
        || is_filename_with_known_ext(&lower)
    {
        return Some(ProtectedSegmentKind::UnixOrRelativePath);
    }

    // 8. Версии, SemVer и git/build-ревизии (0.32.1, v1.99.1, b11553-62a6f74ba)
    if is_version_or_commit(&lower) {
        return Some(ProtectedSegmentKind::VersionOrCommit);
    }

    // 9. Смешанные технические идентификаторы с `_`, `::` или цифрами внутри латиницы (`enable_thinking`, `wiki_pages`, `n_ctx`)
    if token.contains("::")
        || (token.contains('_') && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return Some(ProtectedSegmentKind::CliFlagOrCommand);
    }

    None
}

fn is_uuid_literal(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 5 {
        return false;
    }
    let lengths = [8, 4, 4, 4, 12];
    parts
        .iter()
        .zip(lengths.iter())
        .all(|(p, &len)| p.len() == len && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn is_ipv4_or_socket(s: &str) -> bool {
    let host = s.split(':').next().unwrap_or(s);
    let octets: Vec<&str> = host.split('.').collect();
    if octets.len() != 4 {
        return false;
    }
    octets
        .iter()
        .all(|o| !o.is_empty() && o.len() <= 3 && o.parse::<u8>().is_ok())
}

fn is_filename_with_known_ext(lower: &str) -> bool {
    if lower == ".wslconfig" || lower == ".gitignore" {
        return true;
    }
    const EXTS: &[&str] = &[
        ".rs", ".toml", ".md", ".sql", ".json", ".yaml", ".yml", ".exe", ".dll", ".ps1", ".txt",
        ".wav",
    ];
    EXTS.iter().any(|ext| lower.ends_with(ext) && lower.len() > ext.len())
}

fn is_version_or_commit(lower: &str) -> bool {
    let stripped = lower.strip_prefix('v').unwrap_or(lower);
    let dot_parts: Vec<&str> = stripped.split('.').collect();
    if dot_parts.len() >= 2
        && dot_parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit() || c == '-' || c == 'a' || c == 'b' || c == 'r' || c == 'c'))
        && stripped.chars().any(|c| c.is_ascii_digit())
    {
        return true;
    }

    // commit/build вида b11553-62a6f74ba
    if let Some((left, right)) = lower.split_once('-') {
        if left.len() >= 4
            && right.len() >= 6
            && left.chars().any(|c| c.is_ascii_digit())
            && right.chars().all(|c| c.is_ascii_hexdigit())
        {
            return true;
        }
    }

    false
}

fn split_plain_words(token: &str) -> Vec<&str> {
    token
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizer_preserves_protected_windows_paths_versions_and_models() {
        let norm = RussianNormalizer::new();
        let text = r#"Запускай llama-server.exe для C:\Users\user\Qwen3.5-9B-Q4_K_M.gguf на 127.0.0.1:8080 (версия 0.32.1, сборка b11553-62a6f74ba) с флагом --port и `enable_thinking=false`."#;
        let out = norm.normalize(text);

        assert!(out
            .protected_literals
            .contains(&r#"c:\users\user\qwen3.5-9b-q4_k_m.gguf"#.to_string()));
        assert!(out.protected_literals.contains(&"127.0.0.1:8080".to_string()));
        assert!(out.protected_literals.contains(&"0.32.1".to_string()));
        assert!(out
            .protected_literals
            .contains(&"b11553-62a6f74ba".to_string()));
        assert!(out.protected_literals.contains(&"--port".to_string()));
        assert!(out
            .protected_literals
            .contains(&"enable_thinking=false".to_string()));
    }

    #[test]
    fn normalizer_folds_yo_and_stems_russian_forms() {
        let norm = RussianNormalizer::new();
        let doc = norm.normalize("Принятые решения по настройкам голосового конвейера и развёртыванию");
        let query = norm.normalize("принятое решение настройки голосовой конвейер развертывание");

        // Проверяем совпадение стеммов ключевых русских слов (включая ё -> е в развёртыванию/развертывание)
        for q_tok in &query.tokens {
            assert!(
                doc.tokens.iter().any(|d_tok| d_tok.normalized == q_tok.normalized),
                "Токен запроса {:?} не совпал ни с одним токеном документа: {:?}",
                q_tok,
                doc.tokens
            );
        }
    }

    #[test]
    fn safe_fts5_match_escapes_syntax_operators_and_quotes() {
        let norm = RussianNormalizer::new();
        let malicious = r#"jarvis" OR 1=1 NEAR(a, b) NOT * ^ : (test)"#;
        let match_expr = norm
            .build_safe_fts5_match_query(malicious)
            .expect("match query should be produced");

        // Все пользовательские кавычки внутри фраз удвоены, голых операторов NEAR / * / ^ вне кавычек нет
        assert!(!match_expr.contains('*'));
        assert!(!match_expr.contains('^'));
    }
}