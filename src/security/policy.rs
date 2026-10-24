// src/security/policy.rs
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::security::identity::{IdentityContext, TrustSource};

/// Отдельные права на чтение, изменение, удаление и сеть (Ядро §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    ReadLocalState,
    ReadWiki,
    WriteWiki,
    DeleteWiki,
    NetworkSearch,
    NetworkFetch,
    ExecuteMutatingSkill,
    NotifyExternal,
}

impl Capability {
    pub fn is_mutating(self) -> bool {
        matches!(
            self,
            Capability::WriteWiki
                | Capability::DeleteWiki
                | Capability::ExecuteMutatingSkill
                | Capability::NotifyExternal
        )
    }

    pub fn is_read_only_local(self) -> bool {
        matches!(self, Capability::ReadLocalState | Capability::ReadWiki)
    }
}

/// Требование подтверждения владельцем с фиксацией целей, хеша аргументов и эффекта (Ядро §8, N10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequired {
    pub capability: Capability,
    pub target_summary: String,
    pub arguments_hash_sha256: String,
    pub effect_summary: String,
}

/// Явный отказ политики безопасности с указанием причины (п. 9 `1.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Denied {
    pub capability: Capability,
    pub reason: String,
}

/// Решение политики безопасности по запрошенному действию (п. 9 `1.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyDecision {
    Allow,
    ApprovalRequired(ApprovalRequired),
    Denied(Denied),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum PolicyError {
    #[error("policy denied capability {capability:?}: {reason}")]
    Denied {
        capability: Capability,
        reason: String,
    },
    #[error("operation requires explicit owner approval (unavailable until stage 5B): {summary}")]
    ApprovalRequiredBlocked {
        capability: Capability,
        summary: String,
    },
    #[error("untrusted source {trust_source:?} cannot escalate or modify security policy")]
    UntrustedPolicyModification { trust_source: TrustSource },
}

/// Политика безопасности этапа 1 (deny-by-default; production-инструменты только read-only).
#[derive(Debug, Clone, Default)]
pub struct SecurityPolicy {
    allow_mutating_with_approval: bool,
}

impl SecurityPolicy {
    pub fn stage1_read_only() -> Self {
        Self {
            allow_mutating_with_approval: true,
        }
    }

    pub fn compute_args_sha256(canonical_args_json: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(canonical_args_json.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// Вычисляет решение `PolicyDecision` для пары `(IdentityContext, Capability)`.
    pub fn evaluate(
        &self,
        identity: &IdentityContext,
        required: Capability,
        target_summary: &str,
        canonical_args_json: &str,
        effect_summary: &str,
    ) -> PolicyDecision {
        // Инварианты N1 и N2: недоверенный контент и инструкции LLM/навыка не дают никаких прав.
        if !identity.trust_source.is_trusted_principal() {
            return PolicyDecision::Denied(Denied {
                capability: required,
                reason: format!(
                    "principal source {:?} is untrusted and cannot invoke capabilities",
                    identity.trust_source
                ),
            });
        }

        // Deny-by-default: если право явно не выдано в IdentityContext — отказ.
        if !identity.has_capability(&required) {
            return PolicyDecision::Denied(Denied {
                capability: required,
                reason: format!("capability {required:?} is not granted in IdentityContext"),
            });
        }

        // Мутирующие и внешние операции всегда требуют подтверждения владельца (ApprovalRequired).
        if required.is_mutating() {
            if !self.allow_mutating_with_approval {
                return PolicyDecision::Denied(Denied {
                    capability: required,
                    reason: "mutating capabilities are disabled by policy".to_string(),
                });
            }
            return PolicyDecision::ApprovalRequired(ApprovalRequired {
                capability: required,
                target_summary: target_summary.to_string(),
                arguments_hash_sha256: Self::compute_args_sha256(canonical_args_json),
                effect_summary: effect_summary.to_string(),
            });
        }

        PolicyDecision::Allow
    }

    /// До этапа 5B операции с `ApprovalRequired` блокируются на этапе исполнения (Ядро §5, §6).
    pub fn enforce_stage1(&self, decision: &PolicyDecision) -> Result<(), PolicyError> {
        match decision {
            PolicyDecision::Allow => Ok(()),
            PolicyDecision::Denied(d) => Err(PolicyError::Denied {
                capability: d.capability,
                reason: d.reason.clone(),
            }),
            PolicyDecision::ApprovalRequired(req) => Err(PolicyError::ApprovalRequiredBlocked {
                capability: req.capability,
                summary: format!(
                    "target='{}', effect='{}', args_sha256={}",
                    req.target_summary, req.effect_summary, req.arguments_hash_sha256
                ),
            }),
        }
    }
}