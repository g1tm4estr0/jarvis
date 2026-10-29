// src/skills/lifecycle.rs
use serde::{Deserialize, Serialize};

use crate::core::request::{OperationId, OperationOutcome};
use crate::skills::types::SkillError;

/// Полный автомат состояний операции (п. 4 `5.md`):
/// Draft -> Resolved -> AwaitingApproval -> Approved ->
/// Executing -> Succeeded / Failed / Partial / UnknownOutcome.
/// Дополнительные терминальные до запуска: Rejected, Expired, CancelledBeforeExecution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OperationLifecycleState {
    Draft,
    Resolved,
    AwaitingApproval,
    Approved,
    Executing,
    Succeeded,
    Failed,
    Partial,
    UnknownOutcome,
    Rejected,
    Expired,
    CancelledBeforeExecution,
}

impl OperationLifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            OperationLifecycleState::Draft => "draft",
            OperationLifecycleState::Resolved => "resolved",
            OperationLifecycleState::AwaitingApproval => "awaiting_approval",
            OperationLifecycleState::Approved => "approved",
            OperationLifecycleState::Executing => "executing",
            OperationLifecycleState::Succeeded => "succeeded",
            OperationLifecycleState::Failed => "failed",
            OperationLifecycleState::Partial => "partial",
            OperationLifecycleState::UnknownOutcome => "unknown_outcome",
            OperationLifecycleState::Rejected => "rejected",
            OperationLifecycleState::Expired => "expired",
            OperationLifecycleState::CancelledBeforeExecution => "cancelled_before_execution",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            OperationLifecycleState::Succeeded
                | OperationLifecycleState::Failed
                | OperationLifecycleState::Partial
                | OperationLifecycleState::UnknownOutcome
                | OperationLifecycleState::Rejected
                | OperationLifecycleState::Expired
                | OperationLifecycleState::CancelledBeforeExecution
        )
    }

    /// Проверяет, зафиксирован ли успешный (или частичный) коммит действия (инвариант N4).
    pub fn is_committed_success(self) -> bool {
        matches!(
            self,
            OperationLifecycleState::Succeeded | OperationLifecycleState::Partial
        )
    }

    pub fn can_transition_to(self, next: OperationLifecycleState) -> bool {
        // Инвариант N4: терминальное состояние (особенно Succeeded) никогда не переписывается
        // в другое состояние (в том числе в CancelledBeforeExecution при отмене ответа).
        if self.is_terminal() {
            return false;
        }

        match (self, next) {
            // Из Draft можно перейти в Resolved либо отменить/провалить на валидации до запуска
            (OperationLifecycleState::Draft, OperationLifecycleState::Resolved)
            | (OperationLifecycleState::Draft, OperationLifecycleState::Failed)
            | (
                OperationLifecycleState::Draft,
                OperationLifecycleState::CancelledBeforeExecution,
            ) => true,

            // Из Resolved: либо требуется подтверждение (AwaitingApproval),
            // либо операция разрешена policy без подтверждения и переходит в Executing,
            // либо отклонена policy (Rejected / Failed), либо отменена до запуска
            (OperationLifecycleState::Resolved, OperationLifecycleState::AwaitingApproval)
            | (OperationLifecycleState::Resolved, OperationLifecycleState::Executing)
            | (OperationLifecycleState::Resolved, OperationLifecycleState::Rejected)
            | (OperationLifecycleState::Resolved, OperationLifecycleState::Failed)
            | (
                OperationLifecycleState::Resolved,
                OperationLifecycleState::CancelledBeforeExecution,
            ) => true,

            // Из AwaitingApproval: владельцем принято решение (Approved / Rejected),
            // истёк TTL (Expired) или запрос отменён пользователем до запуска (CancelledBeforeExecution)
            (OperationLifecycleState::AwaitingApproval, OperationLifecycleState::Approved)
            | (OperationLifecycleState::AwaitingApproval, OperationLifecycleState::Rejected)
            | (OperationLifecycleState::AwaitingApproval, OperationLifecycleState::Expired)
            | (
                OperationLifecycleState::AwaitingApproval,
                OperationLifecycleState::CancelledBeforeExecution,
            ) => true,

            // Из Approved: после повторной валидации переход в Executing,
            // либо отказ при расхождении версий/diff/policy (Rejected / Failed),
            // либо отмена до фактического старта (CancelledBeforeExecution)
            (OperationLifecycleState::Approved, OperationLifecycleState::Executing)
            | (OperationLifecycleState::Approved, OperationLifecycleState::Rejected)
            | (OperationLifecycleState::Approved, OperationLifecycleState::Failed)
            | (
                OperationLifecycleState::Approved,
                OperationLifecycleState::CancelledBeforeExecution,
            ) => true,

            // Из Executing: только наблюдаемый исход исполнения (Succeeded / Failed / Partial / UnknownOutcome).
            // Переход в CancelledBeforeExecution из Executing запрещён: исполнение уже началось!
            (OperationLifecycleState::Executing, OperationLifecycleState::Succeeded)
            | (OperationLifecycleState::Executing, OperationLifecycleState::Failed)
            | (OperationLifecycleState::Executing, OperationLifecycleState::Partial)
            | (OperationLifecycleState::Executing, OperationLifecycleState::UnknownOutcome) => true,

            _ => false,
        }
    }

    /// Отображает терминальное состояние жизненного цикла в канонический `OperationOutcome` (Ядро §6).
    pub fn to_operation_outcome(self) -> Option<OperationOutcome> {
        match self {
            OperationLifecycleState::Succeeded => Some(OperationOutcome::Succeeded),
            OperationLifecycleState::Partial => Some(OperationOutcome::Partial),
            OperationLifecycleState::UnknownOutcome => Some(OperationOutcome::UnknownOutcome),
            OperationLifecycleState::Failed
            | OperationLifecycleState::Rejected
            | OperationLifecycleState::Expired
            | OperationLifecycleState::CancelledBeforeExecution => Some(OperationOutcome::Failed),
            OperationLifecycleState::Draft
            | OperationLifecycleState::Resolved
            | OperationLifecycleState::AwaitingApproval
            | OperationLifecycleState::Approved
            | OperationLifecycleState::Executing => None,
        }
    }
}

/// Запись перехода в истории жизненного цикла операции.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationLifecycleStep {
    pub state: OperationLifecycleState,
    pub reason: String,
}

/// Трекер жизненного цикла конкретной операции с защитой инварианта N4.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationLifecycleTracker {
    pub operation_id: OperationId,
    pub tool_id: String,
    pub state: OperationLifecycleState,
    pub history: Vec<OperationLifecycleStep>,
}

impl OperationLifecycleTracker {
    pub fn new_draft(operation_id: OperationId, tool_id: impl Into<String>) -> Self {
        let tool_id = tool_id.into();
        Self {
            operation_id,
            tool_id,
            state: OperationLifecycleState::Draft,
            history: vec![OperationLifecycleStep {
                state: OperationLifecycleState::Draft,
                reason: "operation draft created".to_string(),
            }],
        }
    }

    pub fn transition(
        &mut self,
        next: OperationLifecycleState,
        reason: impl Into<String>,
    ) -> Result<OperationLifecycleState, SkillError> {
        let reason_str = reason.into();
        if !self.state.can_transition_to(next) {
            return Err(SkillError::ExecutionFailed {
                tool_id: self.tool_id.clone(),
                reason: format!(
                    "invalid operation lifecycle transition for {}: {} -> {} ({})",
                    self.operation_id,
                    self.state.as_str(),
                    next.as_str(),
                    reason_str
                ),
            });
        }
        self.state = next;
        self.history.push(OperationLifecycleStep {
            state: next,
            reason: reason_str,
        });
        Ok(self.state)
    }

    /// Применяет сигнал отмены к операции с соблюдением п. 4 `5.md` и инварианта N4:
    /// - Если операция уже в терминальном состоянии (включая `Succeeded`), состояние НЕ меняется.
    /// - Если операция ещё не вошла в `Executing` (`Draft`, `Resolved`, `AwaitingApproval`, `Approved`),
    ///   она переходит в `CancelledBeforeExecution`.
    /// - Если операция находится в `Executing`: для идемпотентного read-only навыка фиксируется `Failed`,
    ///   а для неидемпотентного действия — `UnknownOutcome` (так как внешний эффект уже мог произойти).
    pub fn apply_cancellation(&mut self, is_idempotent: bool) -> OperationLifecycleState {
        if self.state.is_terminal() {
            return self.state;
        }
        let target = if self.state == OperationLifecycleState::Executing {
            if is_idempotent {
                OperationLifecycleState::Failed
            } else {
                OperationLifecycleState::UnknownOutcome
            }
        } else {
            OperationLifecycleState::CancelledBeforeExecution
        };

        let _ = self.transition(target, "cancelled by control path");
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_approval_lifecycle_transitions_succeed() {
        let op_id = OperationId::new_v7();
        let mut tracker = OperationLifecycleTracker::new_draft(op_id, "telegram.notify_owner");
        assert_eq!(tracker.state, OperationLifecycleState::Draft);

        tracker
            .transition(OperationLifecycleState::Resolved, "targets resolved")
            .unwrap();
        tracker
            .transition(
                OperationLifecycleState::AwaitingApproval,
                "policy requires owner approval",
            )
            .unwrap();
        tracker
            .transition(OperationLifecycleState::Approved, "owner approved")
            .unwrap();
        tracker
            .transition(
                OperationLifecycleState::Executing,
                "post-approval checks passed",
            )
            .unwrap();
        tracker
            .transition(
                OperationLifecycleState::Succeeded,
                "provider confirmed delivery",
            )
            .unwrap();

        assert_eq!(tracker.state, OperationLifecycleState::Succeeded);
        assert_eq!(
            tracker.state.to_operation_outcome(),
            Some(OperationOutcome::Succeeded)
        );
    }

    #[test]
    fn invariant_n4_cancellation_after_commit_never_overwrites_succeeded() {
        let op_id = OperationId::new_v7();
        let mut tracker = OperationLifecycleTracker::new_draft(op_id, "telegram.notify_owner");
        tracker
            .transition(OperationLifecycleState::Resolved, "resolved")
            .unwrap();
        tracker
            .transition(OperationLifecycleState::Executing, "executing")
            .unwrap();
        tracker
            .transition(OperationLifecycleState::Succeeded, "committed")
            .unwrap();

        // Пользователь отменяет запрос после того, как действие уже выполнено
        let after_cancel = tracker.apply_cancellation(false);
        assert_eq!(after_cancel, OperationLifecycleState::Succeeded);
        assert!(tracker
            .transition(
                OperationLifecycleState::CancelledBeforeExecution,
                "late cancel attempt"
            )
            .is_err());
    }

    #[test]
    fn cancellation_before_and_during_execution_distinguishes_states() {
        let op1 = OperationId::new_v7();
        let mut t1 = OperationLifecycleTracker::new_draft(op1, "telegram.notify_owner");
        t1.transition(OperationLifecycleState::Resolved, "resolved")
            .unwrap();
        t1.transition(OperationLifecycleState::AwaitingApproval, "waiting")
            .unwrap();
        assert_eq!(
            t1.apply_cancellation(false),
            OperationLifecycleState::CancelledBeforeExecution
        );

        let op2 = OperationId::new_v7();
        let mut t2 = OperationLifecycleTracker::new_draft(op2, "telegram.notify_owner");
        t2.transition(OperationLifecycleState::Resolved, "resolved")
            .unwrap();
        t2.transition(OperationLifecycleState::Executing, "started network call")
            .unwrap();
        // Неидемпотентная внешняя операция при обрыве во время Executing -> UnknownOutcome
        assert_eq!(
            t2.apply_cancellation(false),
            OperationLifecycleState::UnknownOutcome
        );
    }
}