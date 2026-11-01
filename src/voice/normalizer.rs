// src/voice/normalizer.rs
//! Детерминированная нормализация распознанной русской речи (п. 6 `8.md`):
//! сохранение `raw_text`, удаление wake-слова ТОЛЬКО при подтверждённой начальной активации,
//! защита отрицаний («не», «нет, не ...»), имён, чисел, дат и условий от автоисправлений.

use serde::{Deserialize, Serialize};
use strsim::normalized_levenshtein;
use unicode_normalization::UnicodeNormalization;

use crate::voice::matcher::{
    collapse_sibilant_affricates, normalize_wake_text, WakeLexiconConfig,
};

/// Вводные слова обращения, которые могут предшествовать начальному «Джарвис».
const LEADING_COURTESY_FILLERS: &[&str] = &["эй", "привет", "слушай", "алло", "так"];

/// Глаголы действия, требующие явного адресата, времени или объекта (для предупреждения о неоднозначности).
const ACTION_VERBS_REQUIRING_TARGET: &[&str] = &[
    "отправь",
    "напиши",
    "перешли",
    "удали",
    "перенеси",
    "поставь",
    "напомни",
];

/// Неопределённые местоимения-заместители, при которых нельзя додумывать параметр перед действием (п. 6 `8.md`).
const AMBIGUOUS_PRONOUN_TARGETS: &[&str] = &[
    "ему",
    "ей",
    "им",
    "туда",
    "тогда",
    "как обычно",
    "кому-нибудь",
];

/// Предупреждение о неоднозначности или чувствительных конструкциях в распознанном запросе (п. 6 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NormalizationWarning {
    /// Обнаружена конструкция самоисправления или отрицания («нет, не ...», «а не ...») — сохранена дословно.
    ContainsSelfCorrectionOrNegation { fragment: String },
    /// Запрос оказался пустым после снятия начального обращения «Джарвис».
    EmptyAfterWakeStrip,
    /// Обнаружен неоднозначный параметр действия (например «отправь ему»), требующий уточнения, а не догадки.
    AmbiguousParameterNeedsClarification { detail: String },
}

/// Классификация нормализованного голосового высказывания.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NormalizedUtteranceKind {
    /// Обычный пользовательский запрос к ассистенту.
    UserQuery,
    /// Голосовая команда немедленной остановки («стоп», «хватит», «отмена») — в LLM не идёт.
    ControlCancelCommand { matched_word: String },
    /// Пустая реплика (например, одиночное «Джарвис» без последующего текста).
    EmptyQuery,
}

/// Результат нормализации транскрипта (п. 6 `8.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedTranscript {
    /// Неизменённый сырой текст от STT (`InboundMessage.raw_text`).
    pub raw_text: String,
    /// Очищенный и нормализованный текст запроса (`InboundMessage.text`).
    pub normalized_text: String,
    /// Был ли удалён ведущий wake-токен («Джарвис») при подтверждённой начальной активации.
    pub leading_wake_stripped: bool,
    /// Вид высказывания (обычный запрос, команда «стоп» или пусто).
    pub kind: NormalizedUtteranceKind,
    /// Предупреждения для логов/верификатора.
    pub warnings: Vec<NormalizationWarning>,
}

/// Нормализатор русских голосовых запросов.
#[derive(Debug, Clone)]
pub struct VoiceTranscriptNormalizer {
    lexicon: WakeLexiconConfig,
}

impl Default for VoiceTranscriptNormalizer {
    fn default() -> Self {
        Self::new(WakeLexiconConfig::default())
    }
}

impl VoiceTranscriptNormalizer {
    pub fn new(lexicon: WakeLexiconConfig) -> Self {
        Self { lexicon }
    }

    pub fn lexicon(&self) -> &WakeLexiconConfig {
        &self.lexicon
    }

    /// Нормализует сырой результат STT (п. 6 `8.md`).
    ///
    /// - `raw_text` сохраняется без изменений.
    /// - В `normalized_text` выполняются только объяснимые преобразования: NFC-нормализация Unicode,
    ///   схлопывание дублирующихся пробелов и удаление начального wake-обращения ТОЛЬКО при
    ///   `strip_confirmed_leading_wake == true`.
    /// - Отрицания («не», «ни», «нет, не ...»), числа, даты, имена и адресаты НЕ переписываются.
    pub fn normalize(
        &self,
        raw_text: &str,
        strip_confirmed_leading_wake: bool,
    ) -> NormalizedTranscript {
        let preserved_raw = raw_text.to_string();
        let mut warnings = Vec::new();

        // 1. Объяснимая очистка пробелов и Unicode NFC без изменения регистра имён, чисел и знаков
        let nfc_collapsed = collapse_whitespace_preserving_tokens(&preserved_raw);
        if nfc_collapsed.is_empty() {
            return NormalizedTranscript {
                raw_text: preserved_raw,
                normalized_text: String::new(),
                leading_wake_stripped: false,
                kind: NormalizedUtteranceKind::EmptyQuery,
                warnings,
            };
        }

        // 2. Удаление wake-слова ТОЛЬКО если подтверждена начальная активация и оно стоит в начале
        let (after_wake, leading_wake_stripped) = if strip_confirmed_leading_wake {
            self.strip_leading_wake_only(&nfc_collapsed)
        } else {
            (nfc_collapsed, false)
        };

        if after_wake.is_empty() {
            if leading_wake_stripped {
                warnings.push(NormalizationWarning::EmptyAfterWakeStrip);
            }
            return NormalizedTranscript {
                raw_text: preserved_raw,
                normalized_text: String::new(),
                leading_wake_stripped,
                kind: NormalizedUtteranceKind::EmptyQuery,
                warnings,
            };
        }

        // 3. Проверка на команду управления («стоп», «хватит», «отмена»)
        if let Some(cancel_cmd) = self.detect_cancel_command(&after_wake) {
            return NormalizedTranscript {
                raw_text: preserved_raw,
                normalized_text: after_wake,
                leading_wake_stripped,
                kind: NormalizedUtteranceKind::ControlCancelCommand {
                    matched_word: cancel_cmd,
                },
                warnings,
            };
        }

        // 4. Фиксация самоисправлений/отрицаний и проверка неоднозначных параметров
        detect_self_correction_or_negation(&after_wake, &mut warnings);
        detect_ambiguous_action_parameters(&after_wake, &mut warnings);

        NormalizedTranscript {
            raw_text: preserved_raw,
            normalized_text: after_wake,
            leading_wake_stripped,
            kind: NormalizedUtteranceKind::UserQuery,
            warnings,
        }
    }

    fn strip_leading_wake_only(&self, text: &str) -> (String, bool) {
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() {
            return (String::new(), false);
        }

        // Проверяем только позицию 0 (либо позицию 1 после вводного междометия «эй/слушай/привет»).
        // Если «Джарвис» находится дальше (например: «как пишется слово Джарвис»), ничего не удаляем!
        let candidate_idx = if self.is_wake_token(words[0]) {
            Some(0usize)
        } else if words.len() >= 2 && is_courtesy_filler(words[0]) && self.is_wake_token(words[1]) {
            Some(1usize)
        } else {
            None
        };

        let Some(wake_idx) = candidate_idx else {
            return (text.to_string(), false);
        };

        let remainder = words[wake_idx + 1..].join(" ");
        let cleaned = remainder
            .trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '—' | '.')
            })
            .trim()
            .to_string();
        (cleaned, true)
    }

    fn is_wake_token(&self, raw_token: &str) -> bool {
        let norm_tok = normalize_wake_text(raw_token);
        if norm_tok.is_empty() {
            return false;
        }
        // Если токен совпадает с анти-вариантом («джафар», «сервис»), это не wake
        for anti in &self.lexicon.anti_variants {
            if normalize_wake_text(anti) == norm_tok {
                return false;
            }
        }
        let folded_tok = collapse_sibilant_affricates(&norm_tok);
        for variant in &self.lexicon.accepted_variants {
            let norm_var = normalize_wake_text(variant);
            let folded_var = collapse_sibilant_affricates(&norm_var);
            let score = normalized_levenshtein(& norm_tok, &norm_var)
                .max(normalized_levenshtein(&folded_tok, &folded_var));
            if score >= self.lexicon.strsim_threshold {
                return true;
            }
        }
        false
    }

    fn detect_cancel_command(&self, text_after_wake: &str) -> Option<String> {
        let norm = normalize_wake_text(text_after_wake);
        let tokens: Vec<&str> = norm.split_whitespace().collect();
        // Команда отмены должна быть короткой (1–2 слова, например «стоп», «хватит», «ну стоп»),
        // чтобы не путать с запросом «почему не работает стоп-кран»
        if tokens.is_empty() || tokens.len() > 2 {
            return None;
        }
        for cancel in &self.lexicon.cancel_commands {
            let cancel_norm = normalize_wake_text(cancel);
            if !cancel_norm.is_empty() && tokens.contains(&cancel_norm.as_str()) {
                return Some(cancel_norm);
            }
        }
        None
    }
}

fn is_courtesy_filler(raw_token: &str) -> bool {
    let norm = normalize_wake_text(raw_token);
    LEADING_COURTESY_FILLERS.contains(&norm.as_str())
}

fn collapse_whitespace_preserving_tokens(raw: &str) -> String {
    let nfc: String = raw.nfc().collect();
    let mut out = String::with_capacity(nfc.len());
    let mut prev_space = true;
    for ch in nfc.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn detect_self_correction_or_negation(text: &str, warnings: &mut Vec<NormalizationWarning>) {
    let lower = normalize_wake_text(text);
    for marker in ["нет не ", "а не ", "не надо ", "отмени не ", "то есть не "] {
        if lower.contains(marker) {
            warnings.push(NormalizationWarning::ContainsSelfCorrectionOrNegation {
                fragment: marker.trim().to_string(),
            });
            break;
        }
    }
}

fn detect_ambiguous_action_parameters(text: &str, warnings: &mut Vec<NormalizationWarning>) {
    let lower = normalize_wake_text(text);
    let words: Vec<&str> = lower.split_whitespace().collect();
    let has_action_verb = words
        .iter()
        .any(|w| ACTION_VERBS_REQUIRING_TARGET.contains(w));
    if !has_action_verb {
        return;
    }
    for pron in AMBIGUOUS_PRONOUN_TARGETS {
        if words.contains(&pron) || lower.contains(pron) {
            warnings.push(NormalizationWarning::AmbiguousParameterNeedsClarification {
                detail: format!(
                    "command contains ambiguous reference '{pron}'; clarify recipient/time instead of guessing"
                ),
            });
            break;
        }
    }
}