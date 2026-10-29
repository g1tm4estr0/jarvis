// src/skills/gate.rs
// Шлюз публикации ответов (skills::gate):
// - Сохраняет `GateMode` и `PassThroughGate` для полной обратной совместимости с этапами 1B–5A.
// - Реализует полный `PublicationGate` и `ResponsePolicy` этапа 5B (п. 8 `5.md`, Ядро §6, инварианты N11, N12, N13).

use serde::{Deserialize, Serialize};

use crate::core::request::{GenerationId, RequestId};
use crate::skills::types::{ResponseSegment, SpeechPolicy, VerificationState};
use crate::skills::verifier::{ClaimVerifier, VerificationContext, VerificationViolation};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateMode {
    LowRiskConversational,
    FactualWithSourcesOrCitations,
    CodeOrStructuredText,
}

/// Четыре класса политики публикации ответа (п. 8 `5.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResponsePolicy {
    /// Низкорисковый разговорный ответ -> `SpeechPolicy::LowRiskStreaming`.
    LowRiskConversationalStreaming,
    /// Фактический ответ, опирающийся на доказательства -> `SpeechPolicy::VerifyBeforeSpeak`
    /// (или `SpeechPolicy::TextOnly`, если проверка не пройдена / содержит код/таблицы).
    EvidenceGatedFactual,
    /// Отчёт о результате действия только после наблюдаемого `OperationOutcome::Succeeded` ->
    /// `SpeechPolicy::VerifyBeforeSpeak` (при непройденной проверке -> `SpeechPolicy::TextOnly`).
    ActionResultAfterObserved,
    /// Высокозначимый вывод после обязательной детерминированной проверки ->
    /// `SpeechPolicy::VerifyBeforeSpeak` (при непройденной проверке -> `SpeechPolicy::TextOnly`).
    HighImpactAfterVerification,
}

/// Временный pass-through gate демо-профиля (сохранён для обратной совместимости с тестами 1B–5A).
#[derive(Debug, Clone, Default)]
pub struct PassThroughGate {
    publication_gate: PublicationGate,
}

impl PassThroughGate {
    pub fn new_demo_profile() -> Self {
        Self {
            publication_gate: PublicationGate::new(ClaimVerifier::new()),
        }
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
            GateMode::LowRiskConversational => {
                (raw_text.to_string(), SpeechPolicy::LowRiskStreaming)
            }
            GateMode::FactualWithSourcesOrCitations => {
                let marked = if raw_text.contains("[Unverified]") {
                    raw_text.to_string()
                } else {
                    format!("[Unverified] {raw_text}")
                };
                // Инвариант N13 и §5 Ядра: непроверенные фактические утверждения со ссылками не озвучиваются.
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

    /// Делегирует полную проверку этапа 5B в `PublicationGate`.
    pub fn filter_segment_verified(
        &self,
        request: RequestId,
        generation: GenerationId,
        sequence: u32,
        raw_text: &str,
        explicit_policy: Option<ResponsePolicy>,
        verification_ctx: &VerificationContext,
    ) -> Option<ResponseSegment> {
        self.publication_gate.evaluate_and_build_segment(
            request,
            generation,
            sequence,
            raw_text,
            explicit_policy,
            verification_ctx,
        )
    }

    pub fn detect_mode(text: &str) -> GateMode {
        if Self::looks_like_citations_or_sources(text) {
            GateMode::FactualWithSourcesOrCitations
        } else if Self::looks_like_code_or_paths(text) {
            GateMode::CodeOrStructuredText
        } else {
            GateMode::LowRiskConversational
        }
    }

    pub fn looks_like_citations_or_sources(text: &str) -> bool {
        let lower = text.to_lowercase();
        lower.contains("http://")
            || lower.contains("https://")
            || lower.contains("источник:")
            || lower.contains("source:")
            || lower.contains("[source:")
            || lower.contains("[src:")
            || lower.contains("[cite:")
            || lower.contains("[1]")
            || lower.contains("согласно ")
    }

    pub fn looks_like_code_or_paths(text: &str) -> bool {
        text.contains("```")
            || text.contains("C:\\")
            || text.contains("/src/")
            || text.lines().filter(|l| l.trim_start().starts_with('|')).count() >= 2
            || text.lines().count() >= 8
    }
}

/// Полный шлюз публикации этапа 5B (п. 8 `5.md`, Ядро §6).
/// Единственный выход к экрану (сайт/оверлей/Telegram/CLI) и к TTS.
#[derive(Debug, Clone, Default)]
pub struct PublicationGate {
    verifier: ClaimVerifier,
}

impl PublicationGate {
    pub fn new(verifier: ClaimVerifier) -> Self {
        Self { verifier }
    }

    pub fn verifier(&self) -> &ClaimVerifier {
        &self.verifier
    }

    /// Определяет `ResponsePolicy` для сегмента (п. 8 `5.md`).
    pub fn classify_policy(
        &self,
        raw_text: &str,
        explicit: Option<ResponsePolicy>,
    ) -> ResponsePolicy {
        if let Some(p) = explicit {
            return p;
        }
        if ClaimVerifier::text_claims_action_completed(raw_text) {
            ResponsePolicy::ActionResultAfterObserved
        } else if Self::looks_like_high_impact_advice(raw_text) {
            ResponsePolicy::HighImpactAfterVerification
        } else if PassThroughGate::looks_like_citations_or_sources(raw_text) {
            ResponsePolicy::EvidenceGatedFactual
        } else {
            ResponsePolicy::LowRiskConversationalStreaming
        }
    }

    /// Проверяет сегмент ДО эмиссии и назначает `verification_state` и `speech_policy` (п. 8 `5.md`, N11, N12, N13).
    /// Непроверенная значимая фраза никогда не получает `LowRiskStreaming` или `VerifyBeforeSpeak`.
    pub fn evaluate_and_build_segment(
        &self,
        request: RequestId,
        generation: GenerationId,
        sequence: u32,
        raw_text: &str,
        explicit_policy: Option<ResponsePolicy>,
        verification_ctx: &VerificationContext,
    ) -> Option<ResponseSegment> {
        if raw_text.is_empty() {
            return None;
        }

        let policy = self.classify_policy(raw_text, explicit_policy);
        let report = self.verifier.verify_segment(raw_text, verification_ctx);

        // Если обнаружена утечка секретов/приватных данных — редактируем чувствительные паттерны до публикации.
        let mut sanitized_text = raw_text.to_string();
        for pat in &verification_ctx.forbidden_disclosure_patterns {
            if !pat.is_empty() && sanitized_text.contains(pat) {
                sanitized_text = sanitized_text.replace(pat, "[REDACTED]");
            }
        }

        let is_unsuitable_for_tts = PassThroughGate::looks_like_code_or_paths(&sanitized_text);

        let (final_text, verification_state, speech_policy) = match policy {
            ResponsePolicy::LowRiskConversationalStreaming => {
                if !report.violations.is_empty() {
                    let marked = Self::prepend_marker_if_needed(&sanitized_text, "[Unverified]");
                    (marked, report.verification_state, SpeechPolicy::TextOnly)
                } else if is_unsuitable_for_tts {
                    (
                        sanitized_text,
                        report.verification_state,
                        SpeechPolicy::TextOnly,
                    )
                } else {
                    (
                        sanitized_text,
                        report.verification_state,
                        SpeechPolicy::LowRiskStreaming,
                    )
                }
            }
            ResponsePolicy::EvidenceGatedFactual | ResponsePolicy::HighImpactAfterVerification => {
                if report.is_clean_supported() {
                    let sp = if is_unsuitable_for_tts {
                        SpeechPolicy::TextOnly
                    } else {
                        SpeechPolicy::VerifyBeforeSpeak
                    };
                    (sanitized_text, VerificationState::Supported, sp)
                } else {
                    let marker = if report.verification_state == VerificationState::Disputed {
                        "[Disputed]"
                    } else {
                        "[Unverified]"
                    };
                    let marked = Self::prepend_marker_if_needed(&sanitized_text, marker);
                    // Инвариант N13: непроверенный значимый сегмент НЕ озвучивается (TextOnly).
                    (marked, report.verification_state, SpeechPolicy::TextOnly)
                }
            }
            ResponsePolicy::ActionResultAfterObserved => {
                let has_false_success_claim = report.violations.iter().any(|v| {
                    matches!(
                        v,
                        VerificationViolation::NonSucceededOperationClaimedAsDone { .. }
                            | VerificationViolation::UnverifiedToolArgsPresent { .. }
                    )
                });
                if has_false_success_claim {
                    // Инвариант N11: ошибка или неопределённый исход (UnknownOutcome / Failed)
                    // никогда не отображаются как успех.
                    let warning = "[ActionNotConfirmed: действие НЕ подтверждено как выполненное]";
                    let safe_text = Self::prepend_marker_if_needed(&sanitized_text, warning);
                    (safe_text, VerificationState::Disputed, SpeechPolicy::TextOnly)
                } else if report.is_clean_supported() {
                    let sp = if is_unsuitable_for_tts {
                        SpeechPolicy::TextOnly
                    } else {
                        SpeechPolicy::VerifyBeforeSpeak
                    };
                    (sanitized_text, VerificationState::Supported, sp)
                } else {
                    let marked = Self::prepend_marker_if_needed(&sanitized_text, "[Unverified]");
                    (marked, report.verification_state, SpeechPolicy::TextOnly)
                }
            }
        };

        Some(ResponseSegment {
            request,
            generation,
            sequence,
            text: final_text,
            verification_state,
            speech_policy,
        })
    }

    fn prepend_marker_if_needed(text: &str, marker: &str) -> String {
        if text.contains(marker) {
            text.to_string()
        } else {
            format!("{marker} {text}")
        }
    }

    fn looks_like_high_impact_advice(text: &str) -> bool {
        let lower = text.to_lowercase();
        lower.contains("удалить все")
            || lower.contains("форматировать")
            || lower.contains("перевести средства")
            || lower.contains("безопасность:")
    }
}