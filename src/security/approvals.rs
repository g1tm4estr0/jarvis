// src/security/approvals.rs
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::request::{OperationId, UserId};

/// Решение владельца по запросу подтверждения (Ядро §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalVote {
    Approve,
    Reject,
}

/// Каноническая структура подтверждения из Ядра §6 (полная подсистема подтверждений — этап 5B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    pub operation: OperationId,
    pub user: UserId,
    pub vote: ApprovalVote,
    pub nonce: Uuid,
    #[serde(with = "crate::core::request::jiff_timestamp_serde")]
    pub decided_at: jiff::Timestamp,
}

impl ApprovalDecision {
    pub fn new(
        operation: OperationId,
        user: UserId,
        vote: ApprovalVote,
        nonce: Uuid,
        decided_at: jiff::Timestamp,
    ) -> Self {
        Self {
            operation,
            user,
            vote,
            nonce,
            decided_at,
        }
    }
}