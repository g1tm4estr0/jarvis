// src/voice/tts_normalizer.rs
//! Потоковая сегментация предложений и нормализация текста для TTS (п. 2–4 `9.md`, Приложение А).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::voice::VoiceError;

/// Версия алгоритма нормализации по умолчанию (входит в ключ кэша TTS).
pub const DEFAULT_TTS_NORMALIZER_VERSION: u32 = 1;

const KNOWN_ABBREVIATIONS_NO_SPLIT: &[&str] = &[
    "г", "гг", "ул", "пр", "д", "кв", "стр", "рис", "табл", "гл", "п", "пп", "разд", "им",
    "акад", "проф", "доц", "тыс", "млн", "млрд", "руб", "коп", "сек", "мин", "экз", "см",
    "ср", "напр", "др", "пр", "т", "д", "п", "в", "вв", "коэф", "тел", "корп", "оф", "обл",
    "р-н", "ст", "ч", "ед", "шт", "v", "vs", "mr", "mrs", "dr", "etc",
];

/// Режим подготовки текста для голоса (п. 2 `9.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpeechFormattingMode {
    /// Базовый режим: детерминированное удаление URL, разметки, таблиц и длинных блоков кода.
    #[default]
    ConversationalSafe,
    /// Режим «читать полностью»: сохраняет полноту, включая структурное чтение путей и короткого кода.
    ReadFull,
}

/// Словарь ударений, омографов, единиц измерения, аббревиатур и латинских терминов (`config/phonetics_ru.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneticsDictionary {
    pub version: u32,
    pub wake_word_replacement: String,
    pub forbidden_wake_stems: Vec<String>,
    pub code_block_spoken_placeholder: String,
    pub table_spoken_placeholder: String,
    #[serde(default)]
    pub stress_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub homographs_conservative: BTreeMap<String, String>,
    #[serde(default)]
    pub abbreviations: BTreeMap<String, String>,
    #[serde(default)]
    pub latin_terms: BTreeMap<String, String>,
    #[serde(default)]
    pub units: BTreeMap<String, String>,
}

impl Default for PhoneticsDictionary {
    fn default() -> Self {
        let mut units = BTreeMap::new();
        for (k, v) in [
            ("Гц", "герц"),
            ("кГц", "килогерц"),
            ("МГц", "мегагерц"),
            ("ГГц", "гигагерц"),
            ("мс", "миллисекунд"),
            ("с", "секунд"),
            ("сек", "секунд"),
            ("мин", "минут"),
            ("КБ", "килобайт"),
            ("МБ", "мегабайт"),
            ("ГБ", "гигабайт"),
            ("MiB", "мебибайт"),
            ("GiB", "гибибайт"),
            ("см", "сантиметров"),
            ("мм", "миллиметров"),
            ("км", "километров"),
            ("°C", "градусов Цельсия"),
            ("%", "процентов"),
        ] {
            units.insert(k.to_string(), v.to_string());
        }

        let mut abbreviations = BTreeMap::new();
        for (k, v) in [
            ("API", "эй пи ай"),
            ("URL", "ю ар эл"),
            ("HTTP", "эйч ти ти пи"),
            ("HTTPS", "эйч ти ти пи эс"),
            ("JSON", "джейсон"),
            ("TOML", "томл"),
            ("SQL", "эс кью эл"),
            ("CPU", "си пи ю"),
            ("GPU", "джи пи ю"),
            ("RAM", "рам"),
            ("VRAM", "ви рам"),
            ("TTS", "ти ти эс"),
            ("STT", "эс ти ти"),
            ("VAD", "вэ а дэ"),
            ("AEC", "а е цэ"),
            ("UI", "ю ай"),
            ("CLI", "си эл ай"),
            ("UTC", "ю ти си"),
        ] {
            abbreviations.insert(k.to_string(), v.to_string());
        }

        let mut latin_terms = BTreeMap::new();
        for (k, v) in [
            ("rust", "раст"),
            ("rustc", "раст си"),
            ("cargo", "карго"),
            ("tokio", "токио"),
            ("sqlite", "эс кью лайт"),
            ("obsidian", "обсидиан"),
            ("telegram", "телеграм"),
            ("tauri", "таури"),
            ("onnx", "о эн эн икс"),
            ("piper", "пайпер"),
            ("silero", "силеро"),
            ("sherpa", "шерпа"),
            ("rubato", "рубато"),
            ("cpal", "си пал"),
            ("qwen", "квен"),
            ("llama", "ллама"),
            ("searxng", "сиркс эн джи"),
            ("windows", "виндоус"),
            ("github", "гитхаб"),
            ("git", "гит"),
        ] {
            latin_terms.insert(k.to_string(), v.to_string());
        }

        let mut stress_overrides = BTreeMap::new();
        stress_overrides.insert("каталог".to_string(), "катал+ог".to_string());
        stress_overrides.insert("звонит".to_string(), "звон+ит".to_string());
        stress_overrides.insert("договор".to_string(), "догов+ор".to_string());

        let mut homographs_conservative = BTreeMap::new();
        homographs_conservative.insert("стоит".to_string(), "ст+оит".to_string());
        homographs_conservative.insert("замок".to_string(), "з+амок".to_string());

        Self {
            version: DEFAULT_TTS_NORMALIZER_VERSION,
            wake_word_replacement: String::new(),
            forbidden_wake_stems: vec![
                "джарвис".to_string(),
                "жарвис".to_string(),
                "чарвис".to_string(),
                "ярвис".to_string(),
                "jarvis".to_string(),
            ],
            code_block_spoken_placeholder: "Код приведён на экране.".to_string(),
            table_spoken_placeholder: "Таблица приведена на экране.".to_string(),
            stress_overrides,
            homographs_conservative,
            abbreviations,
            latin_terms,
            units,
        }
    }
}

impl PhoneticsDictionary {
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, VoiceError> {
        let p = path.as_ref();
        let content = fs::read_to_string(p).map_err(|e| VoiceError::Lexicon {
            path: p.display().to_string(),
            reason: e.to_string(),
        })?;
        let dict: Self = toml::from_str(&content).map_err(|e| VoiceError::Lexicon {
            path: p.display().to_string(),
            reason: e.to_string(),
        })?;
        dict.validate().map_err(|reason| VoiceError::Lexicon {
            path: p.display().to_string(),
            reason,
        })?;
        Ok(dict)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version == 0 {
            return Err("version словаря phonetics_ru.toml должна быть >= 1".to_string());
        }
        if self.forbidden_wake_stems.is_empty() {
            return Err("forbidden_wake_stems не может быть пустым".to_string());
        }
        let lower_repl = self.wake_word_replacement.to_lowercase().replace('ё', "е");
        for stem in &self.forbidden_wake_stems {
            if !stem.is_empty() && lower_repl.contains(&stem.to_lowercase()) {
                return Err(format!(
                    "wake_word_replacement '{}' содержит запрещённый корень '{}'",
                    self.wake_word_replacement, stem
                ));
            }
        }
        Ok(())
    }
}

/// Конфигурация потокового разделителя предложений (п. 3 `9.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SentenceSplitterConfig {
    pub max_sentence_chars: usize,
    pub min_sentence_chars: usize,
}

impl Default for SentenceSplitterConfig {
    fn default() -> Self {
        Self {
            max_sentence_chars: 220,
            min_sentence_chars: 12,
        }
    }
}

/// Stateful разделитель текста на предложения с учётом сокращений, версий, дробей, URL и скобок (п. 3 `9.md`).
#[derive(Debug, Clone)]
pub struct StatefulSentenceSplitter {
    config: SentenceSplitterConfig,
    buffer: String,
}

impl StatefulSentenceSplitter {
    pub fn new(config: SentenceSplitterConfig) -> Self {
        Self {
            config,
            buffer: String::new(),
        }
    }

    pub fn config(&self) -> &SentenceSplitterConfig {
        &self.config
    }

    /// Добавляет новый фрагмент текста и возвращает все готовые к озвучке предложения.
    pub fn push_text(&mut self, chunk: &str) -> Vec<String> {
        self.buffer.push_str(chunk);
        let mut ready = Vec::new();
        while let Some(split_byte_idx) = self.find_next_split_point() {
            let tail = self.buffer.split_off(split_byte_idx);
            let extracted = std::mem::replace(&mut self.buffer, tail);
            let trimmed = extracted.trim();
            if !trimmed.is_empty() {
                ready.push(trimmed.to_string());
            }
            let new_trimmed_start = self.buffer.trim_start().to_string();
            self.buffer = new_trimmed_start;
        }
        ready
    }

    /// Завершает поток и возвращает остаток буфера (если он не пуст).
    pub fn finish(&mut self) -> Option<String> {
        let raw = std::mem::take(&mut self.buffer);
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
    }

    fn find_next_split_point(&self) -> Option<usize> {
        let chars: Vec<(usize, char)> = self.buffer.char_indices().collect();
        if chars.len() < self.config.min_sentence_chars {
            return None;
        }

        let mut in_code_fence = false;
        let mut in_inline_code = false;
        let mut paren_depth: usize = 0;
        let mut bracket_depth: usize = 0;
        let mut last_soft_break_byte: Option<usize> = None;

        let mut i = 0;
        while i < chars.len() {
            let (byte_idx, ch) = chars[i];
            if self.buffer[byte_idx..].starts_with("```") {
                in_code_fence = !in_code_fence;
                i += 3;
                continue;
            }
            if !in_code_fence && ch == '`' {
                in_inline_code = !in_inline_code;
                i += 1;
                continue;
            }
            if in_code_fence || in_inline_code {
                i += 1;
                continue;
            }

            match ch {
                '(' | '«' => paren_depth = paren_depth.saturating_add(1),
                ')' | '»' => paren_depth = paren_depth.saturating_sub(1),
                '[' => bracket_depth = bracket_depth.saturating_add(1),
                ']' => bracket_depth = bracket_depth.saturating_sub(1),
                _ => {}
            }

            if paren_depth == 0 && bracket_depth == 0 && i >= self.config.min_sentence_chars {
                if matches!(ch, ',' | ';' | ':' | '—') {
                    let next_byte = if i + 1 < chars.len() {
                        chars[i + 1].0
                    } else {
                        self.buffer.len()
                    };
                    last_soft_break_byte = Some(next_byte);
                } else if ch == ' ' && last_soft_break_byte.is_none() {
                    last_soft_break_byte = Some(byte_idx);
                }
            }

            if paren_depth == 0
                && bracket_depth == 0
                && matches!(ch, '.' | '!' | '?' | '…' | '\n')
                && i + 1 >= self.config.min_sentence_chars
                && self.is_real_sentence_boundary(&chars, i)
            {
                let mut end_idx = i + 1;
                while end_idx < chars.len() && matches!(chars[end_idx].1, '.' | '!' | '?' | ')' | '»' | '"') {
                    end_idx += 1;
                }
                let split_byte = if end_idx < chars.len() {
                    chars[end_idx].0
                } else {
                    self.buffer.len()
                };
                return Some(split_byte);
            }

            if i + 1 >= self.config.max_sentence_chars && !in_code_fence && !in_inline_code {
                if let Some(soft_byte) = last_soft_break_byte {
                    return Some(soft_byte);
                }
                if ch.is_whitespace() {
                    return Some(byte_idx);
                }
            }

            i += 1;
        }

        None
    }

    fn is_real_sentence_boundary(&self, chars: &[(usize, char)], idx: usize) -> bool {
        let (_, ch) = chars[idx];
        if ch == '\n' {
            return idx + 1 < chars.len() && chars[idx + 1].1 == '\n';
        }
        if matches!(ch, '!' | '?' | '…') {
            return idx + 1 >= chars.len() || chars[idx + 1].1.is_whitespace();
        }
        if ch != '.' {
            return false;
        }
        if idx + 1 < chars.len() {
            let next_ch = chars[idx + 1].1;
            // Десятичные числа и версии: 3.14, v1.2.3
            if next_ch.is_ascii_digit()
                || (idx > 0 && chars[idx - 1].1.is_ascii_digit() && next_ch == '.')
            {
                return false;
            }
            if !next_ch.is_whitespace() {
                return false;
            }
        } else if idx > 0 && chars[idx - 1].1.is_ascii_digit() {
            // Если точка стоит в самом конце чанка сразу после цифры (например, обрыв на "3."),
            // ждём следующий чанк или finish(), чтобы не разорвать десятичную дробь/версию.
            return false;
        }

        // Проверяем слово перед точкой (сокращения, инициалы, URL)
        let word_before = extract_word_before(chars, idx);
        let lower_word = word_before.to_lowercase();
        if KNOWN_ABBREVIATIONS_NO_SPLIT.contains(&lower_word.as_str()) {
            return false;
        }
        // Инициал (одна заглавная буква: «А. С. Пушкин»)
        if word_before.chars().count() == 1
            && word_before.chars().next().is_some_and(|c| c.is_uppercase())
        {
            return false;
        }
        // Составные сокращения «т.д.», «т.п.», «т.е.»
        if idx >= 2 && chars[idx - 2].1 == '.' {
            return false;
        }
        true
    }
}

fn extract_word_before(chars: &[(usize, char)], dot_idx: usize) -> String {
    let mut start = dot_idx;
    while start > 0 && (chars[start - 1].1.is_alphanumeric() || chars[start - 1].1 == '-') {
        start -= 1;
    }
    chars[start..dot_idx].iter().map(|(_, c)| *c).collect()
}

/// Результат нормализации одного предложения для TTS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedTtsPhrase {
    pub original_text: String,
    pub spoken_text: String,
    pub wake_word_filtered: bool,
    pub urls_stripped: usize,
    pub code_blocks_replaced: usize,
    pub normalizer_version: u32,
}

/// Детерминированный нормализатор текста перед синтезом (п. 4 `9.md`).
#[derive(Debug, Clone)]
pub struct TtsTextNormalizer {
    dictionary: PhoneticsDictionary,
}

impl TtsTextNormalizer {
    pub fn new(dictionary: PhoneticsDictionary) -> Self {
        Self { dictionary }
    }

    pub fn dictionary(&self) -> &PhoneticsDictionary {
        &self.dictionary
    }

    pub fn normalizer_version(&self) -> u32 {
        self.dictionary.version
    }

    /// Нормализует текст сегмента для озвучки в выбранном режиме `SpeechFormattingMode`.
    pub fn normalize_for_speech(
        &self,
        raw_text: &str,
        mode: SpeechFormattingMode,
    ) -> NormalizedTtsPhrase {
        let (structured, urls_stripped, code_blocks_replaced) =
            self.preprocess_structure(raw_text, mode);
        let expanded = self.expand_tokens(&structured, mode);
        let (wake_safe, wake_word_filtered) = self.scrub_wake_words(&expanded);
        let cleaned = collapse_whitespace(&wake_safe);

        NormalizedTtsPhrase {
            original_text: raw_text.to_string(),
            spoken_text: cleaned,
            wake_word_filtered,
            urls_stripped,
            code_blocks_replaced,
            normalizer_version: self.dictionary.version,
        }
    }

    /// Проверяет, что в строке не осталось запрещённого слова активации «Джарвис» (Приложение А).
    pub fn contains_forbidden_wake_word(&self, text: &str) -> bool {
        let lower = text.to_lowercase().replace('ё', "е");
        self.dictionary
            .forbidden_wake_stems
            .iter()
            .any(|stem| !stem.is_empty() && lower.contains(&stem.to_lowercase()))
    }

    fn preprocess_structure(
        &self,
        raw: &str,
        mode: SpeechFormattingMode,
    ) -> (String, usize, usize) {
        let mut urls_stripped = 0usize;
        let mut code_blocks_replaced = 0usize;
        let mut out = String::with_capacity(raw.len());

        // 1. Обработка блоков кода ```...```
        let mut rest = raw;
        while let Some(start) = rest.find("```") {
            out.push_str(&rest[..start]);
            let after_start = &rest[start + 3..];
            if let Some(end) = after_start.find("```") {
                let code_body = &after_start[..end];
                code_blocks_replaced += 1;
                match mode {
                    SpeechFormattingMode::ConversationalSafe => {
                        out.push(' ');
                        out.push_str(&self.dictionary.code_block_spoken_placeholder);
                        out.push(' ');
                    }
                    SpeechFormattingMode::ReadFull => {
                        out.push(' ');
                        out.push_str(&verbalize_code_or_path(code_body));
                        out.push(' ');
                    }
                }
                rest = &after_start[end + 3..];
            } else {
                code_blocks_replaced += 1;
                out.push(' ');
                out.push_str(&self.dictionary.code_block_spoken_placeholder);
                rest = "";
                break;
            }
        }
        out.push_str(rest);

        // 2. Построчный разбор Markdown-таблиц и заголовков
        let mut lines_out = Vec::new();
        let mut in_table = false;
        for line in out.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('|') && trimmed.ends_with('|') {
                if mode == SpeechFormattingMode::ConversationalSafe {
                    if !in_table {
                        lines_out.push(self.dictionary.table_spoken_placeholder.clone());
                        in_table = true;
                    }
                    continue;
                }
            } else {
                in_table = false;
            }
            let without_heading = trimmed.trim_start_matches('#').trim_start_matches(['*', '-']).trim();
            lines_out.push(without_heading.to_string());
        }
        let joined = lines_out.join(" ");

        // 3. Обработка Markdown-ссылок [анкор](https://...), inline citations [src_1] и голых URL
        let (no_md_links, md_urls) = strip_markdown_links_and_citations(&joined, mode);
        urls_stripped += md_urls;

        // 4. Обработка inline-кода `...` и голых URL
        let mut final_buf = String::with_capacity(no_md_links.len());
        let mut cursor = no_md_links.as_str();
        while let Some(tick) = cursor.find('`') {
            final_buf.push_str(&cursor[..tick]);
            let after = &cursor[tick + 1..];
            if let Some(end_tick) = after.find('`') {
                let snippet = &after[..end_tick];
                if mode == SpeechFormattingMode::ReadFull || snippet.chars().count() <= 28 {
                    final_buf.push_str(&verbalize_code_or_path(snippet));
                } else {
                    code_blocks_replaced += 1;
                    final_buf.push_str(" фрагмент кода ");
                }
                cursor = &after[end_tick + 1..];
            } else {
                final_buf.push_str(after);
                cursor = "";
                break;
            }
        }
        final_buf.push_str(cursor);

        let cleaned_md = final_buf.replace("**", "").replace("__", "");
        (cleaned_md, urls_stripped, code_blocks_replaced)
    }

    fn expand_tokens(&self, text: &str, mode: SpeechFormattingMode) -> String {
        let raw_tokens: Vec<&str> = text.split_whitespace().collect();
        let mut result_words: Vec<String> = Vec::with_capacity(raw_tokens.len() * 2);
        let mut i = 0;

        while i < raw_tokens.len() {
            let tok = raw_tokens[i];
            if is_url_token(tok) {
                if mode == SpeechFormattingMode::ReadFull {
                    result_words.push("ссылка".to_string());
                }
                i += 1;
                continue;
            }

            let (lead_punct, core, trail_punct) = split_token_affixes(tok);
            if core.is_empty() {
                i += 1;
                continue;
            }

            // Проверка пары «число + единица измерения» (например, «8 кГц» -> «восемь килогерц»)
            if let Some(num_words) = try_verbalize_number_or_version(core) {
                if trail_punct.is_empty() && i + 1 < raw_tokens.len() {
                    let (next_lead, next_core, next_trail) = split_token_affixes(raw_tokens[i + 1]);
                    if next_lead.is_empty() {
                        if let Some(unit_expanded) = self.dictionary.units.get(next_core) {
                            result_words.push(format!("{lead_punct}{num_words}"));
                            result_words.push(format!("{unit_expanded}{next_trail}"));
                            i += 2;
                            continue;
                        }
                    }
                }
                result_words.push(format!("{lead_punct}{num_words}{trail_punct}"));
                i += 1;
                continue;
            }

            // Слитные записи вида «8кГц», «16ГБ», «500мс», «20°C», «95%»
            if let Some((num_part, unit_part)) = split_attached_number_unit(core) {
                if let (Some(num_words), Some(unit_expanded)) = (
                    try_verbalize_number_or_version(num_part),
                    self.dictionary.units.get(unit_part),
                ) {
                    result_words.push(format!("{lead_punct}{num_words} {unit_expanded}{trail_punct}"));
                    i += 1;
                    continue;
                }
            }

            // Время ЧЧ:ММ (например, 14:30 -> четырнадцать тридцать)
            if let Some(time_words) = try_verbalize_time_hhmm(core) {
                result_words.push(format!("{lead_punct}{time_words}{trail_punct}"));
                i += 1;
                continue;
            }

            // Дата ДД.ММ.ГГГГ или ГГГГ-ММ-ДД
            if let Some(date_words) = try_verbalize_date(core) {
                result_words.push(format!("{lead_punct}{date_words}{trail_punct}"));
                i += 1;
                continue;
            }

            // Точное совпадение единицы измерения
            if let Some(unit_expanded) = self.dictionary.units.get(core) {
                result_words.push(format!("{lead_punct}{unit_expanded}{trail_punct}"));
                i += 1;
                continue;
            }

            // Точное совпадение аббревиатуры (с учётом границы слова, не внутри чужих слов!)
            if let Some(abbr) = self.dictionary.abbreviations.get(core) {
                result_words.push(format!("{lead_punct}{abbr}{trail_punct}"));
                i += 1;
                continue;
            }

            // Латинские термины только по полному совпадению токена (lower-case) или через дефис
            let lower_core = core.to_lowercase();
            if let Some(latin_spoken) = self.dictionary.latin_terms.get(&lower_core) {
                result_words.push(format!("{lead_punct}{latin_spoken}{trail_punct}"));
                i += 1;
                continue;
            }

            // Составные токены через дефис (например, «llama-server», «UTF-8») without inner-word corruption
            if core.contains('-') && !core.starts_with('-') {
                let subparts: Vec<String> = core
                    .split('-')
                    .map(|sub| self.expand_single_word_boundary(sub))
                    .collect();
                result_words.push(format!("{lead_punct}{}{trail_punct}", subparts.join(" ")));
                i += 1;
                continue;
            }

            // Пути с `/` или `\` в режиме ReadFull
            if mode == SpeechFormattingMode::ReadFull && (core.contains('/') || core.contains('\\')) {
                let spoken_path = verbalize_code_or_path(core);
                result_words.push(format!("{lead_punct}{spoken_path}{trail_punct}"));
                i += 1;
                continue;
            }

            let expanded_word = self.expand_single_word_boundary(core);
            result_words.push(format!("{lead_punct}{expanded_word}{trail_punct}"));
            i += 1;
        }

        result_words.join(" ")
    }

    fn expand_single_word_boundary(&self, word: &str) -> String {
        if let Some(num) = try_verbalize_number_or_version(word) {
            return num;
        }
        if let Some(abbr) = self.dictionary.abbreviations.get(word) {
            return abbr.clone();
        }
        let lower = word.to_lowercase();
        if let Some(latin) = self.dictionary.latin_terms.get(&lower) {
            return latin.clone();
        }
        if let Some(stressed) = self.dictionary.stress_overrides.get(&lower) {
            return stressed.clone();
        }
        if let Some(homo) = self.dictionary.homographs_conservative.get(&lower) {
            return homo.clone();
        }
        word.to_string()
    }

    fn scrub_wake_words(&self, text: &str) -> (String, bool) {
        let mut filtered = false;
        let mut out_tokens = Vec::new();
        for tok in text.split_whitespace() {
            let (lead, core, trail) = split_token_affixes(tok);
            let norm = core.to_lowercase().replace('ё', "е").replace('+', "");
            let is_wake = self
                .dictionary
                .forbidden_wake_stems
                .iter()
                .any(|stem| !stem.is_empty() && norm.starts_with(&stem.to_lowercase()));
            if is_wake {
                filtered = true;
                if !self.dictionary.wake_word_replacement.trim().is_empty() {
                    out_tokens.push(format!(
                        "{lead}{}{trail}",
                        self.dictionary.wake_word_replacement.trim()
                    ));
                }
            } else {
                out_tokens.push(tok.to_string());
            }
        }
        (out_tokens.join(" "), filtered)
    }
}

fn strip_markdown_links_and_citations(
    input: &str,
    mode: SpeechFormattingMode,
) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut urls_removed = 0usize;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']') {
                let close_idx = i + 1 + close_bracket;
                let bracket_content: String = chars[i + 1..close_idx].iter().collect();
                // Проверяем [текст](url)
                if close_idx + 1 < chars.len() && chars[close_idx + 1] == '(' {
                    if let Some(close_paren) = chars[close_idx + 2..].iter().position(|&c| c == ')')
                    {
                        let end_paren_idx = close_idx + 2 + close_paren;
                        let url_part: String = chars[close_idx + 2..end_paren_idx].iter().collect();
                        if is_url_token(url_part.trim()) {
                            urls_removed += 1;
                            if !is_url_token(bracket_content.trim()) {
                                out.push_str(&bracket_content);
                            }
                            i = end_paren_idx + 1;
                            continue;
                        }
                    }
                }
                // Проверяем inline citation вида [src_1], [doc-2], [1]
                if mode == SpeechFormattingMode::ConversationalSafe
                    && looks_like_inline_citation(&bracket_content)
                {
                    i = close_idx + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    // Дополнительно считаем и убираем голые http(s):// ссылки в ConversationalSafe
    let mut final_tokens = Vec::new();
    for tok in out.split_whitespace() {
        let (_, core, _) = split_token_affixes(tok);
        if is_url_token(core) {
            urls_removed += 1;
            if mode == SpeechFormattingMode::ReadFull {
                final_tokens.push("ссылка".to_string());
            }
        } else {
            final_tokens.push(tok.to_string());
        }
    }

    (final_tokens.join(" "), urls_removed)
}

fn looks_like_inline_citation(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.len() > 36 {
        return false;
    }
    t.chars().all(|c| c.is_ascii_digit())
        || t.starts_with("src")
        || t.starts_with("source")
        || t.starts_with("wiki:")
        || t.starts_with("web:")
        || t.starts_with("claim:")
}

fn is_url_token(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://") || s.starts_with("ws://") || s.starts_with("wss://")
}

fn split_token_affixes(token: &str) -> (&str, &str, &str) {
    let is_affix_punct = |c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '«' | '»' | ',' | '.' | '!' | '?' | ';' | ':'
        )
    };
    let start = token
        .char_indices()
        .find(|&(_, c)| !is_affix_punct(c))
        .map_or(token.len(), |(idx, _)| idx);
    let end = token
        .char_indices()
        .rev()
        .find(|&(_, c)| !is_affix_punct(c))
        .map_or(start, |(idx, c)| idx + c.len_utf8());
    (&token[..start], &token[start..end], &token[end..])
}

fn split_attached_number_unit(core: &str) -> Option<(&str, &str)> {
    let first_non_num = core
        .char_indices()
        .find(|&(_, c)| !(c.is_ascii_digit() || c == '.' || c == ','))
        .map(|(idx, _)| idx)?;
    if first_non_num == 0 || first_non_num >= core.len() {
        return None;
    }
    Some((&core[..first_non_num], &core[first_non_num..]))
}

fn verbalize_code_or_path(snippet: &str) -> String {
    let mut out = Vec::new();
    for ch in snippet.trim().chars() {
        match ch {
            '/' | '\\' => out.push("слэш".to_string()),
            '.' => out.push("точка".to_string()),
            '_' => out.push("подчёркивание".to_string()),
            '-' => out.push("дефис".to_string()),
            ':' => out.push("двоеточие".to_string()),
            _ => out.push(ch.to_string()),
        }
    }
    collapse_whitespace(&out.join(" "))
}

fn try_verbalize_time_hhmm(core: &str) -> Option<String> {
    let (hh_str, mm_str) = core.split_once(':')?;
    if hh_str.len() > 2 || mm_str.len() != 2 {
        return None;
    }
    let hh: u64 = hh_str.parse().ok()?;
    let mm: u64 = mm_str.parse().ok()?;
    if hh > 23 || mm > 59 {
        return None;
    }
    let hh_w = cardinal_ru_u64(hh);
    let mm_w = if mm == 0 {
        "ноль ноль".to_string()
    } else if mm < 10 {
        format!("ноль {}", cardinal_ru_u64(mm))
    } else {
        cardinal_ru_u64(mm)
    };
    Some(format!("{hh_w} {mm_w}"))
}

fn try_verbalize_date(core: &str) -> Option<String> {
    // ISO YYYY-MM-DD
    if core.len() == 10 && core.as_bytes()[4] == b'-' && core.as_bytes()[7] == b'-' {
        let year: u64 = core[0..4].parse().ok()?;
        let month: u8 = core[5..7].parse().ok()?;
        let day: u64 = core[8..10].parse().ok()?;
        if (1..=12).contains(&month) && (1..=31).contains(&day) {
            return Some(format!(
                "{} {} {} года",
                cardinal_ru_u64(day),
                month_genitive_ru(month),
                cardinal_ru_u64(year)
            ));
        }
    }
    // DD.MM.YYYY
    if core.len() == 10 && core.as_bytes()[2] == b'.' && core.as_bytes()[5] == b'.' {
        let day: u64 = core[0..2].parse().ok()?;
        let month: u8 = core[3..5].parse().ok()?;
        let year: u64 = core[6..10].parse().ok()?;
        if (1..=12).contains(&month) && (1..=31).contains(&day) {
            return Some(format!(
                "{} {} {} года",
                cardinal_ru_u64(day),
                month_genitive_ru(month),
                cardinal_ru_u64(year)
            ));
        }
    }
    None
}

fn month_genitive_ru(m: u8) -> &'static str {
    match m {
        1 => "января",
        2 => "февраля",
        3 => "марта",
        4 => "апреля",
        5 => "мая",
        6 => "июня",
        7 => "июля",
        8 => "августа",
        9 => "сентября",
        10 => "октября",
        11 => "ноября",
        12 => "декабря",
        _ => "",
    }
}

fn try_verbalize_number_or_version(core: &str) -> Option<String> {
    // Версия вида v1.99.1 или 1.99.1
    let stripped_v = core.strip_prefix('v').or_else(|| core.strip_prefix('V'));
    let version_candidate = stripped_v.unwrap_or(core);
    if version_candidate.split('.').count() >= 3
        && version_candidate
            .split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        let parts: Vec<String> = version_candidate
            .split('.')
            .filter_map(|p| p.parse::<u64>().ok().map(cardinal_ru_u64))
            .collect();
        let prefix = if stripped_v.is_some() { "версия " } else { "" };
        return Some(format!("{prefix}{}", parts.join(" точка ")));
    }
    if let Some(ver) = stripped_v {
        if let Some((maj, min)) = ver.split_once('.') {
            if let (Ok(a), Ok(b)) = (maj.parse::<u64>(), min.parse::<u64>()) {
                return Some(format!(
                    "версия {} точка {}",
                    cardinal_ru_u64(a),
                    cardinal_ru_u64(b)
                ));
            }
        }
    }

    // Отрицательное или положительное целое число
    let (neg_prefix, unsigned_str) = if let Some(rest) = core.strip_prefix('-') {
        ("минус ", rest)
    } else {
        ("", core)
    };
    if !unsigned_str.is_empty() && unsigned_str.chars().all(|c| c.is_ascii_digit()) {
        let val: u64 = unsigned_str.parse().ok()?;
        return Some(format!("{neg_prefix}{}", cardinal_ru_u64(val)));
    }

    // Десятичная дробь (3.14 или 0,5) — консервативное чтение через «точка»/«целых»
    let sep = if unsigned_str.contains(',') {
        Some(',')
    } else if unsigned_str.contains('.') {
        Some('.')
    } else {
        None
    };
    if let Some(ch_sep) = sep {
        let (int_part, frac_part) = unsigned_str.split_once(ch_sep)?;
        if !int_part.is_empty()
            && !frac_part.is_empty()
            && int_part.chars().all(|c| c.is_ascii_digit())
            && frac_part.chars().all(|c| c.is_ascii_digit())
        {
            let int_val: u64 = int_part.parse().ok()?;
            let frac_val: u64 = frac_part.parse().ok()?;
            let frac_spoken = if frac_part.starts_with('0') && frac_part.len() > 1 {
                frac_part
                    .chars()
                    .filter_map(|c| c.to_digit(10).map(|d| cardinal_ru_u64(u64::from(d))))
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                cardinal_ru_u64(frac_val)
            };
            return Some(format!(
                "{neg_prefix}{} точка {}",
                cardinal_ru_u64(int_val),
                frac_spoken
            ));
        }
    }

    None
}

/// Консервативное преобразование целого числа `0..=999_999_999` в русские числительные (им. падеж).
pub fn cardinal_ru_u64(n: u64) -> String {
    if n == 0 {
        return "ноль".to_string();
    }
    if n > 999_999_999 {
        return n
            .to_string()
            .chars()
            .filter_map(|c| c.to_digit(10).map(|d| cardinal_ru_u64(u64::from(d))))
            .collect::<Vec<_>>()
            .join(" ");
    }

    let mut parts = Vec::new();
    let millions = (n / 1_000_000) as u16;
    let thousands = ((n / 1_000) % 1_000) as u16;
    let rem = (n % 1_000) as u16;

    if millions > 0 {
        parts.push(triplet_to_words(millions, false));
        parts.push(plural_form(millions, "миллион", "миллиона", "миллионов").to_string());
    }
    if thousands > 0 {
        parts.push(triplet_to_words(thousands, true));
        parts.push(plural_form(thousands, "тысяча", "тысячи", "тысяч").to_string());
    }
    if rem > 0 {
        parts.push(triplet_to_words(rem, false));
    }
    parts.join(" ")
}

fn triplet_to_words(val: u16, feminine: bool) -> String {
    let hundreds = match val / 100 {
        1 => "сто",
        2 => "двести",
        3 => "триста",
        4 => "четыреста",
        5 => "пятьсот",
        6 => "шестьсот",
        7 => "семьсот",
        8 => "восемьсот",
        9 => "девятьсот",
        _ => "",
    };
    let mut words = Vec::new();
    if !hundreds.is_empty() {
        words.push(hundreds);
    }
    let last_two = val % 100;
    if (10..=19).contains(&last_two) {
        let teen = match last_two {
            10 => "десять",
            11 => "одиннадцать",
            12 => "двенадцать",
            13 => "тринадцать",
            14 => "четырнадцать",
            15 => "пятнадцать",
            16 => "шестнадцать",
            17 => "семнадцать",
            18 => "восемнадцать",
            19 => "девятнадцать",
            _ => "",
        };
        words.push(teen);
    } else {
        let tens = match last_two / 10 {
            2 => "двадцать",
            3 => "тридцать",
            4 => "сорок",
            5 => "пятьдесят",
            6 => "шестьдесят",
            7 => "семьдесят",
            8 => "восемьдесят",
            9 => "девяносто",
            _ => "",
        };
        if !tens.is_empty() {
            words.push(tens);
        }
        let ones = match (last_two % 10, feminine) {
            (1, true) => "одна",
            (1, false) => "один",
            (2, true) => "две",
            (2, false) => "два",
            (3, _) => "три",
            (4, _) => "четыре",
            (5, _) => "пять",
            (6, _) => "шесть",
            (7, _) => "семь",
            (8, _) => "восемь",
            (9, _) => "девять",
            _ => "",
        };
        if !ones.is_empty() {
            words.push(ones);
        }
    }
    words.join(" ")
}

fn plural_form<'a>(n: u16, one: &'a str, two_four: &'a str, many: &'a str) -> &'a str {
    let rem100 = n % 100;
    if (11..=19).contains(&rem100) {
        return many;
    }
    match n % 10 {
        1 => one,
        2..=4 => two_four,
        _ => many,
    }
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}