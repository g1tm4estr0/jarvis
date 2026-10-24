// src/skills/gate.rs
// TEST DOUBLE: временный pass-through gate демо-профиля (действует до этапа 5B, Ядро §5 и §6).
// Правила демо-профиля (§5 Ядра):
// 1. Низкорисковые разговорные ответы -> LowRiskStreaming + Unverified.
// 2. Фактические утверждения со ссылками на источники не озвучиваются (TextOnly),
//    текст помечается как Unverified (с явным префиксом [Unverified], если ещё не помечен).
// 3. Код, пути, таблицы и длинные перечисления -> TextOnly + Unverified.
// 4. Непроверенный значимый сегмент никогда не получает Supported на этапе 1B (инварианты N12, N13).

use crate::core::request::{GenerationId, RequestId};
use crate::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateMode {
    LowRiskConversational,
    FactualWithSourcesOrCitations,
    CodeOrStructuredText,
}

/// Временный pass-through gate (test double до этапа 5B).
#[derive(Debug, Clone, Default)]
pub struct PassThroughGate;

impl PassThroughGate {
    pub fn new_demo_profile() -> Self {
        Self
    }

    /// Классифицирует и пропускает сегмент текста в соответствии с демо-профилем Ядра §5.
    pub fn filter_segment(
        &self,
        request: RequestId,
        generation: GenerationId,
        sequence: u32,
        raw_text: &str,
        explicit_mode: Option<GateMode>,
    ) -> Option<ResponseSegment> {
        if raw_text.is_empty() {
            return None;
        }

        let detected_mode = explicit_mode.unwrap_or_else(|| Self::detect_mode(raw_text));

        let (text, speech_policy) = match detected_mode {
            GateMode::LowRiskConversational => (raw_text.to_string(), SpeechPolicy::LowRiskStreaming),
            GateMode::FactualWithSourcesOrCitations => {
                let marked = if raw_text.contains("[Unverified]") {
                    raw_text.to_string()
                } else {
                    format!("[Unverified] {raw_text}")
                };
                // Инвариант N13 и §5 Ядра: фактические утверждения со ссылками до 5B не озвучиваются.
                (marked, SpeechPolicy::TextOnly)
            }
            GateMode::CodeOrStructuredText => (raw_text.to_string(), SpeechPolicy::TextOnly),
        };

        Some(ResponseSegment {
            request,
            generation,
            sequence,
            text,
            verification_state: VerificationState::Unverified,
            speech_policy,
        })
    }

    fn detect_mode(text: &str) -> GateMode {
        if Self::looks_like_citations_or_sources(text) {
            GateMode::FactualWithSourcesOrCitations
        } else if Self::looks_like_code_or_paths(text) {
            GateMode::CodeOrStructuredText
        } else {
            GateMode::LowRiskConversational
        }
    }

    fn looks_like_citations_or_sources(text: &str) -> bool {
        let lower = text.to_lowercase();
        lower.contains("http://")
            || lower.contains("https://")
            || lower.contains("источник:")
            || lower.contains("source:")
            || lower.contains("[1]")
            || lower.contains("согласно ")
    }

    fn looks_like_code_or_paths(text: &str) -> bool {
        text.contains("```")
            || text.contains("C:\\")
            || text.contains("/src/")
            || text.lines().filter(|l| l.trim_start().starts_with('|')).count() >= 2
    }
}