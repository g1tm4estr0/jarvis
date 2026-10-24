// src/wiki/provenance.rs
use std::fmt::Write as _;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::StorageError;
use crate::skills::types::VerificationState;
use crate::wiki::models::{
    DeterministicClaimSpec, EvidenceRole, FragmentId, FragmentLocator, RelationEndpointKind,
    RelationType, SnapshotId, SourceFragment, SourceKind, VerificationBasis,
};

/// Нормализует переводы строк (`\r\n` -> `\n`) для платформонезависимого хеширования на Windows.
pub fn normalize_line_endings(input: &str) -> String {
    if input.contains("\r\n") {
        input.replace("\r\n", "\n")
    } else {
        input.to_string()
    }
}

/// Вычисляет SHA-256 hex от нормализованного текста.
pub fn compute_content_sha256(text: &str) -> String {
    let normalized = normalize_line_endings(text);
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Проверяет и нормализует `origin_uri` в соответствии с типом источника (п. 2).
pub fn validate_origin_uri(kind: SourceKind, origin_uri: &str) -> Result<String, StorageError> {
    let trimmed = origin_uri.trim();
    if trimmed.is_empty() {
        return Err(StorageError::Conflict(
            "origin_uri must not be empty".to_string(),
        ));
    }
    if trimmed.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
        return Err(StorageError::Conflict(
            "origin_uri contains control characters".to_string(),
        ));
    }

    match kind {
        SourceKind::Web => {
            if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
                return Err(StorageError::Conflict(format!(
                    "web source origin_uri must start with http:// or https://, got '{trimmed}'"
                )));
            }
        }
        SourceKind::User => {
            if !(trimmed.starts_with("user://") || trimmed.starts_with("session://")) {
                return Err(StorageError::Conflict(format!(
                    "user source origin_uri must start with user:// or session://, got '{trimmed}'"
                )));
            }
        }
        SourceKind::LocalDocument | SourceKind::MarkdownImport => {
            // Допускаются file:// URI или нормализованные относительные/локальные пути без traversal `..`
            if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
                return Err(StorageError::Conflict(format!(
                    "local/import origin_uri must not contain parent traversal '..': '{trimmed}'"
                )));
            }
        }
    }

    Ok(trimmed.to_string())
}

/// Находит точное вхождение цитаты `quote` в нормализованном тексте снимка и создаёт `SourceFragment`.
/// По п. 2: проверяемая цитата должна быть точной подстрокой снимка с байтовыми координатами.
pub fn locate_exact_fragment(
    snapshot_id: SnapshotId,
    snapshot_normalized_text: &str,
    quote: &str,
    section_anchor: Option<String>,
) -> Result<SourceFragment, StorageError> {
    let normalized_quote = normalize_line_endings(quote);
    let trimmed_quote = normalized_quote.trim();
    if trimmed_quote.is_empty() {
        return Err(StorageError::Conflict(
            "fragment quote must not be empty".to_string(),
        ));
    }

    let byte_start = snapshot_normalized_text
        .find(trimmed_quote)
        .ok_or_else(|| {
            StorageError::Conflict(format!(
                "exact quote not found in source snapshot {snapshot_id}: '{trimmed_quote}'"
            ))
        })?;
    let byte_end = byte_start + trimmed_quote.len();
    let fragment_hash = compute_content_sha256(trimmed_quote);

    Ok(SourceFragment {
        fragment_id: FragmentId::new_v7(),
        snapshot_id,
        exact_text: trimmed_quote.to_string(),
        locator: FragmentLocator {
            byte_start,
            byte_end,
            section_anchor,
        },
        fragment_hash,
    })
}

/// Проверяет и вычисляет допустимый статус верификации и его основание (`VerificationBasis`).
///
/// Обязательные правила п. 3 и инварианта N12:
/// 1. LLM сама не может назначать себе `Supported` (`produced_by_llm == true` + `Supported` -> ошибка).
/// 2. Сообщение пользователя о предпочтении (`is_owner_preference_or_decision` или `SourceKind::User`)
///    НЕ является подтверждением произвольного внешнего факта (`scope == "external_fact"`).
/// 3. Статус `Supported` требует непустого описанного основания (`verification_rationale`) и
///    поддерживающего фрагмента (`EvidenceRole::Supports`).
pub fn resolve_claim_verification(
    source_kind: SourceKind,
    spec: &DeterministicClaimSpec,
    verified_fragment_id: FragmentId,
) -> Result<(VerificationState, VerificationBasis), StorageError> {
    if spec.text.trim().is_empty() || spec.subject.trim().is_empty() || spec.scope.trim().is_empty()
    {
        return Err(StorageError::Conflict(
            "claim text, subject, and scope must not be empty".to_string(),
        ));
    }

    // Инвариант N12: результат LLM даёт максимум Unverified или Assumption;
    // сама LLM не может выдать Supported.
    if spec.produced_by_llm && spec.verification_status == VerificationState::Supported {
        return Err(StorageError::Conflict(
            "invariant N12 violation: LLM output cannot assign VerificationState::Supported"
                .to_string(),
        ));
    }

    match spec.verification_status {
        VerificationState::Unverified | VerificationState::Assumption => {
            Ok((spec.verification_status, VerificationBasis::None))
        }
        VerificationState::Disputed => {
            let summary = spec
                .verification_rationale
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("conflicting evidence recorded")
                .to_string();
            Ok((
                VerificationState::Disputed,
                VerificationBasis::DisputedEvidence { summary },
            ))
        }
        VerificationState::Supported => {
            if spec.evidence_role != EvidenceRole::Supports {
                return Err(StorageError::Conflict(
                    "VerificationState::Supported requires EvidenceRole::Supports".to_string(),
                ));
            }

            let rationale = spec
                .verification_rationale
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    StorageError::Conflict(
                        "VerificationState::Supported requires a non-empty verification_rationale"
                            .to_string(),
                    )
                })?
                .to_string();

            let scope_norm = spec.scope.trim().to_ascii_lowercase();
            let is_external_fact = scope_norm == "external_fact"
                || scope_norm.starts_with("external:")
                || scope_norm == "world_fact";

            // Пункт 3: «Сообщение пользователя о предпочтении не является подтверждением произвольного внешнего факта».
            if (spec.is_owner_preference_or_decision || source_kind == SourceKind::User)
                && is_external_fact
            {
                return Err(StorageError::Conflict(
                    "user preference or unverified user statement cannot mark an external fact as Supported"
                        .to_string(),
                ));
            }

            if spec.is_owner_preference_or_decision {
                Ok((
                    VerificationState::Supported,
                    VerificationBasis::OwnerPreferenceOrDecision { rationale },
                ))
            } else {
                Ok((
                    VerificationState::Supported,
                    VerificationBasis::VerifiedFragment {
                        fragment_id: verified_fragment_id,
                        rationale,
                    },
                ))
            }
        }
    }
}

/// Проверяет допустимость типов узлов для `RelationType` и нормализует симметричные связи (п. 4).
///
/// Правила п. 4:
/// - Не смешивать связь страницы с доказательной связью утверждения:
///   - Связи только между страницами (`Page -> Page`): `RelatedTo`, `DependsOn`, `DecidedInProject`, `DescribesProcedure`.
///   - Связи только между утверждениями (`Claim -> Claim`): `SupportedBy`, `Contradicts`, `Supersedes`.
/// - Симметричные связи (`RelatedTo` между страницами, `Contradicts` между утверждениями)
///   канонически упорядочиваются по `Uuid` (`source_id <= target_id`), чтобы исключить дубли `(A, B)` и `(B, A)`.
pub fn validate_and_normalize_relation(
    relation_type: RelationType,
    source_kind: RelationEndpointKind,
    source_id: Uuid,
    target_kind: RelationEndpointKind,
    target_id: Uuid,
) -> Result<(RelationType, RelationEndpointKind, Uuid, RelationEndpointKind, Uuid), StorageError> {
    if source_id == target_id && source_kind == target_kind {
        return Err(StorageError::Conflict(
            "self-referential relation on the same entity is not allowed".to_string(),
        ));
    }

    match relation_type {
        RelationType::RelatedTo
        | RelationType::DependsOn
        | RelationType::DecidedInProject
        | RelationType::DescribesProcedure => {
            if source_kind != RelationEndpointKind::Page
                || target_kind != RelationEndpointKind::Page
            {
                return Err(StorageError::Conflict(format!(
                    "relation {relation_type:?} is only valid between Page and Page (got {source_kind:?} -> {target_kind:?})"
                )));
            }
        }
        RelationType::SupportedBy | RelationType::Contradicts | RelationType::Supersedes => {
            if source_kind != RelationEndpointKind::Claim
                || target_kind != RelationEndpointKind::Claim
            {
                return Err(StorageError::Conflict(format!(
                    "relation {relation_type:?} is only valid between Claim and Claim (got {source_kind:?} -> {target_kind:?})"
                )));
            }
        }
    }

    let is_symmetric = matches!(
        relation_type,
        RelationType::RelatedTo | RelationType::Contradicts
    );

    if is_symmetric && source_id > target_id {
        Ok((relation_type, target_kind, target_id, source_kind, source_id))
    } else {
        Ok((relation_type, source_kind, source_id, target_kind, target_id))
    }
}

pub fn verification_state_to_str(state: VerificationState) -> &'static str {
    match state {
        VerificationState::Unverified => "unverified",
        VerificationState::Assumption => "assumption",
        VerificationState::Supported => "supported",
        VerificationState::Disputed => "disputed",
    }
}

pub fn verification_state_from_str(s: &str) -> Option<VerificationState> {
    match s {
        "unverified" => Some(VerificationState::Unverified),
        "assumption" => Some(VerificationState::Assumption),
        "supported" => Some(VerificationState::Supported),
        "disputed" => Some(VerificationState::Disputed),
        _ => None,
    }
}

pub fn relation_type_to_str(rel: RelationType) -> &'static str {
    match rel {
        RelationType::RelatedTo => "related_to",
        RelationType::DependsOn => "depends_on",
        RelationType::SupportedBy => "supported_by",
        RelationType::Contradicts => "contradicts",
        RelationType::Supersedes => "supersedes",
        RelationType::DecidedInProject => "decided_in_project",
        RelationType::DescribesProcedure => "describes_procedure",
    }
}

pub fn relation_type_from_str(s: &str) -> Option<RelationType> {
    match s {
        "related_to" => Some(RelationType::RelatedTo),
        "depends_on" => Some(RelationType::DependsOn),
        "supported_by" => Some(RelationType::SupportedBy),
        "contradicts" => Some(RelationType::Contradicts),
        "supersedes" => Some(RelationType::Supersedes),
        "decided_in_project" => Some(RelationType::DecidedInProject),
        "describes_procedure" => Some(RelationType::DescribesProcedure),
        _ => None,
    }
}

pub fn endpoint_kind_to_str(kind: RelationEndpointKind) -> &'static str {
    match kind {
        RelationEndpointKind::Page => "page",
        RelationEndpointKind::Claim => "claim",
    }
}

pub fn endpoint_kind_from_str(s: &str) -> Option<RelationEndpointKind> {
    match s {
        "page" => Some(RelationEndpointKind::Page),
        "claim" => Some(RelationEndpointKind::Claim),
        _ => None,
    }
}