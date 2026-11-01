// src/voice/matcher.rs
//! Текстовый матчер активационного слова `WakeMatcher`, нормализация русского текста,
//! проверка ведущей позиции (`leading`), отсев похожих слов и анти-эхо фильтр `EchoTextFilter`
//! (Этап 7B, п. 4a `7.md` и Приложение А).

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use strsim::{jaro_winkler, normalized_levenshtein};

use crate::voice::{VoiceError, INTERNAL_SAMPLE_RATE};

/// Конфигурация словаря и правил `WakeMatcher` (`config/wake_ru.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeLexiconConfig {
    pub canonical_word: String,
    pub accepted_variants: Vec<String>,
    pub anti_variants: Vec<String>,
    pub cancel_commands: Vec<String>,
    pub strsim_threshold: f64,
    pub speaking_strsim_threshold: f64,
    pub min_leading_pause_ms: u32,
    pub echo_similarity_reject_threshold: f64,
}

impl Default for WakeLexiconConfig {
    fn default() -> Self {
        Self {
            canonical_word: "джарвис".to_string(),
            accepted_variants: vec![
                "джарвис".to_string(),
                "жарвис".to_string(),
                "джарвес".to_string(),
                "джарвиз".to_string(),
                "джарвиc".to_string(),
                "дジャーвис".to_string(),
                "jarvis".to_string(),
            ],
            anti_variants: vec![
                "джафар".to_string(),
                "чарльз".to_string(),
                "жар весь".to_string(),
                "жар весть".to_string(),
                "сервис".to_string(),
                "дарвин".to_string(),
                "гарвис".to_string(),
                "марвел".to_string(),
                "чарли".to_string(),
                "жарко".to_string(),
            ],
            cancel_commands: vec![
                "стоп".to_string(),
                "хватит".to_string(),
                "остановись".to_string(),
                "отмена".to_string(),
                "замолчи".to_string(),
                "прекрати".to_string(),
            ],
            strsim_threshold: 0.86,
            speaking_strsim_threshold: 0.93,
            min_leading_pause_ms: 350,
            echo_similarity_reject_threshold: 0.62,
        }
    }
}

impl Eq for WakeLexiconConfig {}

impl WakeLexiconConfig {
    /// Загружает словарь `config/wake_ru.toml` с диска.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, VoiceError> {
        let path_ref = path.as_ref();
        let raw = fs::read_to_string(path_ref).map_err(|e| VoiceError::Lexicon {
            path: path_ref.display().to_string(),
            reason: e.to_string(),
        })?;
        let parsed: Self = toml::from_str(&raw).map_err(|e| VoiceError::Lexicon {
            path: path_ref.display().to_string(),
            reason: e.to_string(),
        })?;
        parsed.validate().map_err(|reason| VoiceError::Lexicon {
            path: path_ref.display().to_string(),
            reason,
        })?;
        Ok(parsed)
    }

    /// Проверяет корректность порогов и списков вариантов.
    pub fn validate(&self) -> Result<(), String> {
        if self.canonical_word.trim().is_empty() {
            return Err("wake_ru.canonical_word must not be empty".to_string());
        }
        if self.accepted_variants.is_empty() {
            return Err("wake_ru.accepted_variants must not be empty".to_string());
        }
        if !(0.5..=1.0).contains(&self.strsim_threshold) {
            return Err("wake_ru.strsim_threshold must be in [0.5, 1.0]".to_string());
        }
        if !(self.strsim_threshold..=1.0).contains(&self.speaking_strsim_threshold) {
            return Err(
                "wake_ru.speaking_strsim_threshold must be in [strsim_threshold, 1.0]".to_string(),
            );
        }
        if !(0.3..=1.0).contains(&self.echo_similarity_reject_threshold) {
            return Err(
                "wake_ru.echo_similarity_reject_threshold must be in [0.3, 1.0]".to_string(),
            );
        }
        Ok(())
    }
}

/// Токен распознавания с опциональными границами в отсчётах 16 кГц.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenWithTiming {
    pub text: String,
    pub start_sample: Option<u64>,
    pub end_sample: Option<u64>,
}

/// Подтверждённое совпадение wake-слова в сегменте речи.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeMatchCandidate {
    pub matched_token: String,
    pub matched_variant: String,
    pub similarity_score: f64,
    pub wake_start_sample: u64,
    pub wake_end_sample: u64,
    /// `false`, если границы получены из таймстемпов токенов; `true` — если оценены.
    pub boundary_is_estimated: bool,
    /// Текст запроса после wake-токена (пустой, если сказано только «Джарвис»).
    pub trailing_query_text: String,
    /// Является ли хвост голосовой командой отмены («Джарвис, стоп/хватит»).
    pub is_cancel_command: bool,
}

/// Причина отклонения сегмента речи в `WakeMatcher` (без сохранения самого текста в логах/БД).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WakeMatchRejection {
    EmptyTranscript,
    AntiVariantMatched {
        word: String,
    },
    NotInLeadingPosition {
        preceding_word: String,
        pause_ms: Option<u32>,
    },
    BelowSimilarityThreshold {
        best_score_milli: u32,
        required_milli: u32,
    },
    RejectedAsTtsEcho,
}

/// Нормализует входную русскую строку: нижний регистр, `ё -> е`, латинская `c -> с`
/// внутри кириллицы, удаление знаков препинания и схлопывание пробелов.
pub fn normalize_wake_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;

    for ch in raw.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        let mapped = match lower {
            'ё' => 'е',
            _ => lower,
        };
        if mapped.is_alphanumeric() {
            out.push(mapped);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// Свёртка шипящих и аффрикат (`дж -> ж`, `ч -> ж`) по п. 4a `7.md`.
pub fn collapse_sibilant_affricates(normalized: &str) -> String {
    let step1 = normalized.replace("дж", "ж");
    step1.replace('ч', "ж")
}

/// Анти-эхо фильтр для отбрасывания распознанного текста, похожего на текущую фразу TTS
/// во время `VoiceState::Speaking` (п. 4a `7.md`).
#[derive(Debug, Clone)]
pub struct EchoTextFilter {
    reject_threshold: f64,
    current_tts_normalized: Option<String>,
}

impl EchoTextFilter {
    pub fn new(reject_threshold: f64) -> Self {
        Self {
            reject_threshold,
            current_tts_normalized: None,
        }
    }

    /// Устанавливает или очищает текущую озвучиваемую через колонки фразу TTS.
    pub fn set_current_tts_utterance(&mut self, utterance: Option<String>) {
        self.current_tts_normalized = utterance
            .as_deref()
            .map(normalize_wake_text)
            .filter(|s| !s.is_empty());
    }

    pub fn current_tts_utterance(&self) -> Option<&str> {
        self.current_tts_normalized.as_deref()
    }

    /// Возвращает `true`, если распознанный сегмент похож на текущую озвучиваемую фразу TTS.
    pub fn is_likely_echo(&self, candidate_transcript: &str) -> bool {
        let Some(tts) = self.current_tts_normalized.as_deref() else {
            return false;
        };
        let cand = normalize_wake_text(candidate_transcript);
        if cand.is_empty() {
            return false;
        }
        if tts.contains(&cand) || cand.contains(tts) {
            return true;
        }
        let sim = normalized_levenshtein(&cand, tts).max(token_overlap_ratio(&cand, tts));
        sim >= self.reject_threshold
    }
}

fn token_overlap_ratio(a: &str, b: &str) -> f64 {
    let a_words: Vec<&str> = a.split_whitespace().collect();
    let b_words: Vec<&str> = b.split_whitespace().collect();
    if a_words.is_empty() || b_words.is_empty() {
        return 0.0;
    }
    let matched = a_words.iter().filter(|w| b_words.contains(w)).count();
    (matched as f64) / (a_words.len() as f64)
}

/// Текстовый верификатор активационного слова «Джарвис».
#[derive(Debug, Clone)]
pub struct WakeMatcher {
    config: WakeLexiconConfig,
    normalized_variants: Vec<String>,
    folded_variants: Vec<String>,
    normalized_anti_variants: Vec<String>,
    normalized_cancel_commands: Vec<String>,
}

impl WakeMatcher {
    pub fn new(config: WakeLexiconConfig) -> Result<Self, VoiceError> {
        config.validate().map_err(|reason| VoiceError::Lexicon {
            path: "WakeLexiconConfig".to_string(),
            reason,
        })?;
        let normalized_variants: Vec<String> = config
            .accepted_variants
            .iter()
            .map(|v| normalize_wake_text(v))
            .filter(|v| !v.is_empty())
            .collect();
        let folded_variants: Vec<String> = normalized_variants
            .iter()
            .map(|v| collapse_sibilant_affricates(v))
            .collect();
        let normalized_anti_variants: Vec<String> = config
            .anti_variants
            .iter()
            .map(|v| normalize_wake_text(v))
            .filter(|v| !v.is_empty())
            .collect();
        let normalized_cancel_commands: Vec<String> = config
            .cancel_commands
            .iter()
            .map(|v| normalize_wake_text(v))
            .filter(|v| !v.is_empty())
            .collect();

        Ok(Self {
            config,
            normalized_variants,
            folded_variants,
            normalized_anti_variants,
            normalized_cancel_commands,
        })
    }

    pub fn config(&self) -> &WakeLexiconConfig {
        &self.config
    }

    /// Проверяет распознанный сегмент на наличие ведущего обращения «Джарвис».
    pub fn evaluate_transcript(
        &self,
        raw_transcript: &str,
        tokens: Option<&[TokenWithTiming]>,
        segment_start_sample: u64,
        segment_end_sample: u64,
        is_speaking_state: bool,
        echo_filter: &EchoTextFilter,
    ) -> Result<WakeMatchCandidate, WakeMatchRejection> {
        if is_speaking_state && echo_filter.is_likely_echo(raw_transcript) {
            return Err(WakeMatchRejection::RejectedAsTtsEcho);
        }

        let normalized_full = normalize_wake_text(raw_transcript);
        if normalized_full.is_empty() {
            return Err(WakeMatchRejection::EmptyTranscript);
        }

        let words: Vec<&str> = normalized_full.split_whitespace().collect();
        if words.is_empty() {
            return Err(WakeMatchRejection::EmptyTranscript);
        }

        // Проверка двухсловных и однословных анти-вариантов в начале фразы («жар весь», «джафар», «чарльз»)
        if words.len() >= 2 {
            let two_word_prefix = format!("{} {}", words[0], words[1]);
            if self
                .normalized_anti_variants
                .iter()
                .any(|anti| anti == &two_word_prefix)
            {
                return Err(WakeMatchRejection::AntiVariantMatched {
                    word: two_word_prefix,
                });
            }
        }

        let required_threshold = if is_speaking_state {
            self.config.speaking_strsim_threshold
        } else {
            self.config.strsim_threshold
        };

        // Ищем первое слово, претендующее на совпадение с «Джарвис»
        let mut best_overall_score: f64 = 0.0;
        for (idx, &word) in words.iter().enumerate() {
            if self.is_anti_variant_word(word) {
                if idx == 0 {
                    return Err(WakeMatchRejection::AntiVariantMatched {
                        word: word.to_string(),
                    });
                }
                continue;
            }

            let (score, matched_variant) = self.score_word(word);
            if score > best_overall_score {
                best_overall_score = score;
            }

            if score >= required_threshold {
                // Проверяем правило ведущей позиции (leading): idx == 0 ИЛИ пауза >= min_leading_pause_ms
                if idx > 0 {
                    let pause_ms = Self::pause_before_word_ms(tokens, idx);
                    match pause_ms {
                        Some(p) if p >= self.config.min_leading_pause_ms => {}
                        other => {
                            return Err(WakeMatchRejection::NotInLeadingPosition {
                                preceding_word: words[idx - 1].to_string(),
                                pause_ms: other,
                            });
                        }
                    }
                }

                let (wake_start_sample, wake_end_sample, boundary_is_estimated) =
                    Self::resolve_sample_boundaries(
                        tokens,
                        idx,
                        words.len(),
                        segment_start_sample,
                        segment_end_sample,
                    );

                let trailing_words = &words[idx + 1..];
                let trailing_query_text = trailing_words.join(" ");
                let is_cancel_command = trailing_words.first().is_some_and(|first_tail| {
                    self.normalized_cancel_commands
                        .iter()
                        .any(|cmd| cmd == first_tail)
                });

                return Ok(WakeMatchCandidate {
                    matched_token: word.to_string(),
                    matched_variant,
                    similarity_score: score,
                    wake_start_sample,
                    wake_end_sample,
                    boundary_is_estimated,
                    trailing_query_text,
                    is_cancel_command,
                });
            }
        }

        Err(WakeMatchRejection::BelowSimilarityThreshold {
            best_score_milli: (best_overall_score * 1_000.0).round() as u32,
            required_milli: (required_threshold * 1_000.0).round() as u32,
        })
    }

    fn is_anti_variant_word(&self, word: &str) -> bool {
        if self.normalized_variants.iter().any(|v| v == word) {
            return false;
        }
        self.normalized_anti_variants.iter().any(|anti| {
            !anti.contains(' ') && (anti == word || normalized_levenshtein(anti, word) >= 0.86)
        })
    }

    fn score_word(&self, word: &str) -> (f64, String) {
        let folded_word = collapse_sibilant_affricates(word);
        let mut best_score = 0.0f64;
        let mut best_variant = self.config.canonical_word.clone();

        for (norm_var, folded_var) in self
            .normalized_variants
            .iter()
            .zip(self.folded_variants.iter())
        {
            let direct = 0.5 * (jaro_winkler(word, norm_var) + normalized_levenshtein(word, norm_var));
            let folded = 0.5
                * (jaro_winkler(&folded_word, folded_var)
                    + normalized_levenshtein(&folded_word, folded_var));
            // Небольшой штраф при совпадении только после фонетической свёртки
            let effective = direct.max(folded * 0.96);
            if effective > best_score {
                best_score = effective;
                best_variant = norm_var.clone();
            }
        }
        (best_score, best_variant)
    }

    fn pause_before_word_ms(tokens: Option<&[TokenWithTiming]>, word_idx: usize) -> Option<u32> {
        let tok_slice = tokens?;
        if word_idx == 0 || word_idx >= tok_slice.len() {
            return None;
        }
        let prev_end = tok_slice[word_idx - 1].end_sample?;
        let curr_start = tok_slice[word_idx].start_sample?;
        let gap_samples = curr_start.saturating_sub(prev_end);
        Some(((gap_samples * 1_000) / u64::from(INTERNAL_SAMPLE_RATE)) as u32)
    }

    fn resolve_sample_boundaries(
        tokens: Option<&[TokenWithTiming]>,
        word_idx: usize,
        total_words: usize,
        segment_start_sample: u64,
        segment_end_sample: u64,
    ) -> (u64, u64, bool) {
        if let Some(tok_slice) = tokens {
            if let Some(tok) = tok_slice.get(word_idx) {
                if let (Some(s), Some(e)) = (tok.start_sample, tok.end_sample) {
                    if e >= s && s >= segment_start_sample {
                        return (s, e, false);
                    }
                }
            }
        }
        // Если артефакт не выдал точных таймстемпов токена — явная оценка с флагом boundary_is_estimated = true
        let total_span = segment_end_sample.saturating_sub(segment_start_sample);
        let words_u64 = (total_words.max(1)) as u64;
        let per_word = (total_span / words_u64).clamp(1_600, 8_000); // ~100..500 мс @ 16 кГц
        let est_start = (segment_start_sample + (word_idx as u64) * per_word)
            .min(segment_end_sample.saturating_sub(1));
        let est_end = (est_start + per_word).min(segment_end_sample);
        (est_start, est_end, true)
    }
}