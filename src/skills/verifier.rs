// src/skills/verifier.rs
use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::core::request::OperationOutcome;
use crate::skills::types::{SkillExecutionResult, VerificationState};

/// Сведения об известном проверенном источнике (из Wiki или выполненного `web.lookup` / `wiki.read`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownSourceRecord {
    pub source_id: String,
    pub exact_revision: Option<String>,
    pub exact_date: Option<String>,
    pub is_superseded: bool,
    pub is_private_restricted: bool,
    pub text_excerpt: String,
}

/// Контекст детерминированной верификации ответа (п. 7 `5.md`).
/// Не использует самопроверку той же моделью как независимое подтверждение факта.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationContext {
    pub known_sources: Vec<KnownSourceRecord>,
    pub executed_operations: Vec<SkillExecutionResult>,
    pub unverified_or_rejected_tool_args: Vec<String>,
    pub forbidden_disclosure_patterns: Vec<String>,
}

impl VerificationContext {
    pub fn record_skill_result(&mut self, result: SkillExecutionResult) {
        for ev in &result.evidence {
            let already_known = self
                .known_sources
                .iter()
                .any(|s| s.source_id == ev.source_id || s.source_id == ev.evidence_id);
            if !already_known {
                self.known_sources.push(KnownSourceRecord {
                    source_id: ev.source_id.clone(),
                    exact_revision: None,
                    exact_date: None,
                    is_superseded: false,
                    is_private_restricted: false,
                    text_excerpt: format!("{} {}", ev.locator_summary, result.safe_summary),
                });
            }
            if ev.evidence_id != ev.source_id {
                let ev_known = self
                    .known_sources
                    .iter()
                    .any(|s| s.source_id == ev.evidence_id);
                if !ev_known {
                    self.known_sources.push(KnownSourceRecord {
                        source_id: ev.evidence_id.clone(),
                        exact_revision: None,
                        exact_date: None,
                        is_superseded: false,
                        is_private_restricted: false,
                        text_excerpt: format!("{} {}", ev.locator_summary, result.safe_summary),
                    });
                }
            }
        }
        self.executed_operations.push(result);
    }

    pub fn record_rejected_or_unverified_args(&mut self, summary_or_arg: impl Into<String>) {
        let s = summary_or_arg.into();
        if !s.trim().is_empty() {
            self.unverified_or_rejected_tool_args.push(s);
        }
    }
}

/// Конкретное нарушение, обнаруженное детерминированным верификатором (п. 7 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationViolation {
    /// Ссылка на несуществующий / выдуманный `source_id`.
    FabricatedOrMissingSourceId { source_id: String },
    /// Операция без `OperationOutcome::Succeeded` выдана в ответе за успешно выполненную (инварианты N3, N11).
    NonSucceededOperationClaimedAsDone {
        operation_id: String,
        actual_outcome: String,
    },
    /// Расхождение точного ID, даты или ревизии с источником.
    ExactMetadataMismatch {
        field: String,
        expected: String,
        found: String,
    },
    /// Устаревшее (`Superseded`) утверждение использовано как текущий факт.
    SupersededClaimUsedAsCurrent { source_id: String },
    /// Превышена политика раскрытия данных (`disclosure policy`).
    DisclosurePolicyExceeded { matched_pattern: String },
    /// В ответе фигурируют непроверенные или отклонённые аргументы вызова инструмента.
    UnverifiedToolArgsPresent { detail: String },
    /// Недостаточное лексическое/сущностное пересечение утверждения с текстом доказательств.
    InsufficientEvidenceOverlap { segment_preview: String },
}

/// Итоговый отчёт детерминированной проверки сегмента (п. 7 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub verification_state: VerificationState,
    pub violations: Vec<VerificationViolation>,
    pub cited_source_ids: Vec<String>,
    pub claims_action_completed: bool,
}

impl VerificationReport {
    pub fn is_clean_supported(&self) -> bool {
        self.violations.is_empty() && self.verification_state == VerificationState::Supported
    }
}

/// Детерминированный верификатор утверждений и результатов действий (п. 7 `5.md`).
#[derive(Debug, Clone, Default)]
pub struct ClaimVerifier;

impl ClaimVerifier {
    pub fn new() -> Self {
        Self
    }

    /// Выполняет 6 детерминированных проверок + эвристику соответствия доказательств (п. 7 `5.md`):
    /// 1. Существуют ли `source IDs`.
    /// 2. Не выдана ли операция без `Succeeded` за выполненную.
    /// 3. Совпадают ли точные IDs, даты и версии (`rev:` / `date:`).
    /// 4. Не использованы ли `superseded` claims как текущие.
    /// 5. Не превышен ли `disclosure policy`.
    /// 6. Не осталось ли непроверенных `tool args`.
    pub fn verify_segment(
        &self,
        segment_text: &str,
        ctx: &VerificationContext,
    ) -> VerificationReport {
        let mut violations = Vec::new();
        let cited_source_ids = Self::extract_cited_source_ids(segment_text);
        let claims_action_completed = Self::text_claims_action_completed(segment_text);

        // Проверка 5: Disclosure policy (секреты и приватные источники)
        for pattern in &ctx.forbidden_disclosure_patterns {
            if !pattern.is_empty() && segment_text.contains(pattern) {
                violations.push(VerificationViolation::DisclosurePolicyExceeded {
                    matched_pattern: "[REDACTED_SECRET_PATTERN]".to_string(),
                });
            }
        }

        // Проверка 6: Непроверенные или отклонённые tool args, выданные за применённые
        for bad_arg in &ctx.unverified_or_rejected_tool_args {
            if !bad_arg.is_empty() && segment_text.contains(bad_arg) && claims_action_completed {
                violations.push(VerificationViolation::UnverifiedToolArgsPresent {
                    detail: bad_arg.clone(),
                });
            }
        }

        // Проверка 2: Не выдана ли операция без Succeeded за выполненную (инварианты N3, N11)
        if claims_action_completed {
            if ctx.executed_operations.is_empty() {
                violations.push(VerificationViolation::NonSucceededOperationClaimedAsDone {
                    operation_id: "none".to_string(),
                    actual_outcome: "no_executed_operation".to_string(),
                });
            } else {
                for op in &ctx.executed_operations {
                    if op.outcome != OperationOutcome::Succeeded {
                        violations.push(
                            VerificationViolation::NonSucceededOperationClaimedAsDone {
                                operation_id: op.operation_id.to_string(),
                                actual_outcome: format!("{:?}", op.outcome),
                            },
                        );
                    }
                }
            }
        }

        // Проверка 1, 3, 4: Существование source IDs, точные даты/версии и отсутствие Superseded
        let mut matched_known_sources = Vec::new();
        for cited_id in &cited_source_ids {
            match ctx.known_sources.iter().find(|s| &s.source_id == cited_id) {
                None => {
                    violations.push(VerificationViolation::FabricatedOrMissingSourceId {
                        source_id: cited_id.clone(),
                    });
                }
                Some(src) => {
                    if src.is_private_restricted {
                        violations.push(VerificationViolation::DisclosurePolicyExceeded {
                            matched_pattern: format!("restricted_source:{}", src.source_id),
                        });
                    }
                    if src.is_superseded && !Self::text_explicitly_marks_historical(segment_text) {
                        violations.push(VerificationViolation::SupersededClaimUsedAsCurrent {
                            source_id: src.source_id.clone(),
                        });
                    }
                    if let Some(expected_rev) = &src.exact_revision {
                        if let Some(found_rev) = Self::extract_mentioned_revision(segment_text) {
                            if &found_rev != expected_rev {
                                violations.push(VerificationViolation::ExactMetadataMismatch {
                                    field: format!("revision({})", src.source_id),
                                    expected: expected_rev.clone(),
                                    found: found_rev,
                                });
                            }
                        }
                    }
                    if let Some(expected_date) = &src.exact_date {
                        if let Some(found_date) = Self::extract_iso_date(segment_text) {
                            if &found_date != expected_date {
                                violations.push(VerificationViolation::ExactMetadataMismatch {
                                    field: format!("date({})", src.source_id),
                                    expected: expected_date.clone(),
                                    found: found_date,
                                });
                            }
                        }
                    }
                    matched_known_sources.push(src);
                }
            }
        }

        // Эвристика семантического соответствия доказательств (без LLM-самопроверки)
        if !matched_known_sources.is_empty() && violations.is_empty() {
            let combined_evidence: String = matched_known_sources
                .iter()
                .map(|s| s.text_excerpt.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            if !Self::has_sufficient_evidence_overlap(segment_text, &combined_evidence) {
                let preview: String = segment_text.chars().take(80).collect();
                violations.push(VerificationViolation::InsufficientEvidenceOverlap {
                    segment_preview: preview,
                });
            }
        }

        let verification_state = if !violations.is_empty() {
            if violations.iter().any(|v| {
                matches!(
                    v,
                    VerificationViolation::FabricatedOrMissingSourceId { .. }
                        | VerificationViolation::NonSucceededOperationClaimedAsDone { .. }
                        | VerificationViolation::ExactMetadataMismatch { .. }
                        | VerificationViolation::SupersededClaimUsedAsCurrent { .. }
                )
            }) {
                VerificationState::Disputed
            } else {
                VerificationState::Unverified
            }
        } else if (!matched_known_sources.is_empty())
            || (claims_action_completed
                && !ctx.executed_operations.is_empty()
                && ctx
                    .executed_operations
                    .iter()
                    .all(|op| op.outcome == OperationOutcome::Succeeded))
        {
            // Инвариант N12 и §6 Ядра: Supported назначается только кодом по проверенному основанию
            VerificationState::Supported
        } else if Self::looks_like_assumption(segment_text) {
            VerificationState::Assumption
        } else {
            VerificationState::Unverified
        };

        VerificationReport {
            verification_state,
            violations,
            cited_source_ids,
            claims_action_completed,
        }
    }

    /// Извлекает явные ссылки на источники вида `[source:ID]`, `[src:ID]`, `[cite:ID]`, `source_id=ID`.
    pub fn extract_cited_source_ids(text: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        for prefix in ["[source:", "[src:", "[cite:", "[evidence:"] {
            let mut rest = text;
            while let Some(pos) = rest.find(prefix) {
                let after = &rest[pos + prefix.len()..];
                if let Some(end) = after.find(']') {
                    let id = after[..end].trim();
                    if !id.is_empty() {
                        out.insert(id.to_string());
                    }
                    rest = &after[end + 1..];
                } else {
                    break;
                }
            }
        }
        out.into_iter().collect()
    }

    pub fn text_claims_action_completed(text: &str) -> bool {
        let lower = text.to_lowercase();
        let markers = [
            "успешно отправлено",
            "сообщение отправлено",
            "уведомление отправлено",
            "файл удалён",
            "файл удален",
            "изменения сохранены",
            "операция выполнена",
            "действие выполнено",
            "я отправил",
            "я удалил",
            "successfully sent",
            "action completed",
        ];
        markers.iter().any(|m| lower.contains(m))
    }

    fn text_explicitly_marks_historical(text: &str) -> bool {
        let lower = text.to_lowercase();
        lower.contains("ранее ")
            || lower.contains("устаревш")
            || lower.contains("в старой версии")
            || lower.contains("superseded")
            || lower.contains("историческ")
    }

    fn looks_like_assumption(text: &str) -> bool {
        let lower = text.to_lowercase();
        lower.contains("предполагаю")
            || lower.contains("вероятно")
            || lower.contains("возможно")
            || lower.contains("допущение:")
    }

    fn extract_mentioned_revision(text: &str) -> Option<String> {
        for marker in ["rev=", "rev:", "revision=", "ревизия "] {
            if let Some(pos) = text.to_lowercase().find(marker) {
                let after = &text[pos + marker.len()..];
                let token: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                if !token.is_empty() {
                    return Some(token);
                }
            }
        }
        None
    }

    fn extract_iso_date(text: &str) -> Option<String> {
        let bytes = text.as_bytes();
        if bytes.len() < 10 {
            return None;
        }
        for i in 0..=(bytes.len() - 10) {
            let s = &bytes[i..i + 10];
            if s[0].is_ascii_digit()
                && s[1].is_ascii_digit()
                && s[2].is_ascii_digit()
                && s[3].is_ascii_digit()
                && s[4] == b'-'
                && s[5].is_ascii_digit()
                && s[6].is_ascii_digit()
                && s[7] == b'-'
                && s[8].is_ascii_digit()
                && s[9].is_ascii_digit()
            {
                if let Ok(date_str) = std::str::from_utf8(s) {
                    return Some(date_str.to_string());
                }
            }
        }
        None
    }

    /// Проверяет, что значимые токены/числа утверждения пересекаются с текстом источника.
    fn has_sufficient_evidence_overlap(claim_text: &str, evidence_text: &str) -> bool {
        if evidence_text.trim().is_empty() {
            return false;
        }
        let claim_tokens = Self::significant_tokens(claim_text);
        if claim_tokens.is_empty() {
            return true;
        }
        let evidence_tokens = Self::significant_tokens(evidence_text);
        let matched = claim_tokens
            .iter()
            .filter(|tok| {
                evidence_tokens
                    .iter()
                    .any(|ev| ev == *tok || ev.starts_with(*tok) || tok.starts_with(ev))
            })
            .count();
        matched >= 1
    }

    fn significant_tokens(s: &str) -> HashSet<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .map(|w| w.trim().to_lowercase())
            .filter(|w| {
                w.chars().count() >= 4
                    && !matches!(
                        w.as_str(),
                        "source"
                            | "src"
                            | "cite"
                            | "evidence"
                            | "источник"
                            | "согласно"
                            | "данным"
                            | "этот"
                            | "была"
                            | "были"
                    )
            })
            .collect()
    }
}