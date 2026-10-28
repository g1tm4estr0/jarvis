// src/skills/executor.rs
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::core::events::UiEvent;
use crate::core::request::{OperationOutcome, RequestContext, RequestState};
use crate::error::CoreError;
use crate::llm::protocol::AssembledToolCall;
use crate::security::identity::IdentityContext;
use crate::security::policy::{
    ApprovalRequired, Capability, Denied, PolicyDecision, SecurityPolicy,
};
use crate::skills::catalog::SkillCatalog;
use crate::skills::types::{
    truncate_utf8_bytes, validate_value_against_schema, ApprovalRequirement, ResolvedTarget,
    SkillContext, SkillDescriptor, SkillError, SkillExecutionResult,
};
use crate::storage::db::StorageDb;
use crate::storage::repositories::{
    append_operation_event_tx, complete_operation_tx, insert_approval_tx, insert_operation_tx,
    update_request_state_tx, ApprovalRecord,
};

/// Завершённый вызов инструмента, собранный из потока LLM (шаг 1 конвейера `SkillExecutor`, п. 3 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedToolCall {
    pub call_id: String,
    pub tool_id: String,
    pub requested_version: Option<String>,
    pub raw_arguments_json: String,
}

impl CompletedToolCall {
    /// Собирает `CompletedToolCall` из `AssembledToolCall` протокола LLM.
    /// Поддерживает как каноническое имя `tool_id`, так и нотацию `tool_id@version`.
    pub fn from_assembled(call: &AssembledToolCall) -> Self {
        let (tool_id, requested_version) = match call.name.split_once('@') {
            Some((name, ver)) if !ver.trim().is_empty() => {
                (name.trim().to_string(), Some(ver.trim().to_string()))
            }
            _ => (call.name.trim().to_string(), None),
        };
        let raw_arguments_json = if call.arguments_json.is_null() {
            "{}".to_string()
        } else {
            serde_json::to_string(&call.arguments_json).unwrap_or_else(|_| "{}".to_string())
        };
        Self {
            call_id: call.id.clone(),
            tool_id,
            requested_version,
            raw_arguments_json,
        }
    }

    pub fn canonical_args_sha256(&self) -> String {
        SecurityPolicy::compute_args_sha256(&self.raw_arguments_json)
    }
}

/// Типизированный исполнитель навыков со строгим 10-шаговым конвейером (п. 3 и п. 6 `5.md`).
#[derive(Clone)]
pub struct SkillExecutor {
    catalog: SkillCatalog,
    policy: SecurityPolicy,
    storage: StorageDb,
    ui_tx: broadcast::Sender<UiEvent>,
}

impl SkillExecutor {
    pub fn new(
        catalog: SkillCatalog,
        policy: SecurityPolicy,
        storage: StorageDb,
        ui_tx: broadcast::Sender<UiEvent>,
    ) -> Self {
        Self {
            catalog,
            policy,
            storage,
            ui_tx,
        }
    }

    pub fn catalog(&self) -> &SkillCatalog {
        &self.catalog
    }

    pub fn policy(&self) -> &SecurityPolicy {
        &self.policy
    }

    fn emit_ui(&self, ev: UiEvent) {
        let _ = self.ui_tx.send(ev);
    }

    /// Выполняет 10-шаговый конвейер п. 3 `5.md`:
    /// 1) Собрать завершённый tool call (`call`).
    /// 2) Проверить `tool name` и `version` в `SkillCatalog`.
    /// 3) Разобрать сырой JSON аргументов.
    /// 4) Проверить JSON Schema аргументов (`parameters_json_schema`).
    /// 5) Проверить доменные семантические ограничения (`check_semantic_constraints`).
    /// 6) Разрешить точные цели (`resolve_targets`).
    /// 7) Проверить `capabilities` через `SecurityPolicy`.
    /// 8) Определить статус `approval`: в 5A исполняются только `Allow`; `Denied` отклоняется;
    ///    `ApprovalRequired` блокируется до 5B с явной ошибкой.
    /// 9) Исполнить навык под индивидуальным таймаутом и токеном отмены (без открытой транзакции SQLite — инвариант N8).
    /// 10) Проверить схему результата, записать исход в SQLite и вернуть `SkillExecutionResult` (п. 6 `5.md`).
    pub async fn execute_tool_call(
        &self,
        ctx: &mut RequestContext,
        identity: &IdentityContext,
        call: &CompletedToolCall,
    ) -> Result<SkillExecutionResult, SkillError> {
        let skill = self
            .catalog
            .get_version(&call.tool_id, call.requested_version.as_deref())?;
        let desc = skill.descriptor().clone();

        let parsed_args: Value = serde_json::from_str(&call.raw_arguments_json).map_err(|e| {
            SkillError::InvalidJson {
                tool_id: desc.id.clone(),
                reason: e.to_string(),
            }
        })?;

        if !parsed_args.is_object() {
            return Err(SkillError::InvalidJson {
                tool_id: desc.id.clone(),
                reason: "tool arguments must be a JSON object".to_string(),
            });
        }

        if let Err(schema_err) =
            validate_value_against_schema(&desc.parameters_json_schema, &parsed_args)
        {
            return Err(SkillError::SchemaValidationFailed {
                tool_id: desc.id.clone(),
                reason: schema_err,
            });
        }

        if let Err(sem_err) = skill.check_semantic_constraints(&parsed_args) {
            return Err(SkillError::SemanticConstraintViolation {
                tool_id: desc.id.clone(),
                reason: sem_err,
            });
        }

        let validated_args = skill
            .validate_args(&call.raw_arguments_json)
            .map_err(|e| SkillError::SemanticConstraintViolation {
                tool_id: desc.id.clone(),
                reason: e,
            })?;

        let resolved_targets = skill
            .resolve_targets(&validated_args)
            .map_err(|e| SkillError::TargetResolutionFailed {
                tool_id: desc.id.clone(),
                reason: e,
            })?;

        if resolved_targets.is_empty() {
            return Err(SkillError::TargetResolutionFailed {
                tool_id: desc.id.clone(),
                reason: "skill returned empty resolved targets list".to_string(),
            });
        }

        let canonical_args = serde_json::to_string(&validated_args)
            .unwrap_or_else(|_| call.raw_arguments_json.clone());
        let args_hash = SecurityPolicy::compute_args_sha256(&canonical_args);
        let targets_summary = format_targets_summary(&desc, &resolved_targets);

        let decision = self.evaluate_all_capabilities(
            identity,
            &desc,
            &targets_summary,
            &canonical_args,
            &args_hash,
        );

        let requires_approval = matches!(decision, PolicyDecision::ApprovalRequired(_));
        let op_id = ctx.spawn_operation_id();
        let req_id = ctx.request_id;
        let user_id = ctx.user_id;
        let skill_name = desc.id.clone();
        let args_for_db = canonical_args.clone();
        let hash_for_db = args_hash.clone();

        self.storage
            .execute_write(move |tx| {
                insert_operation_tx(
                    tx,
                    op_id,
                    req_id,
                    user_id,
                    &skill_name,
                    &args_for_db,
                    &hash_for_db,
                    requires_approval,
                )
            })
            .await
            .map_err(|e| SkillError::ExecutionFailed {
                tool_id: desc.id.clone(),
                reason: format!("storage error on operation insert: {e}"),
            })?;

        match decision {
            PolicyDecision::Denied(denied) => {
                let details = json!({
                    "denied_reason": denied.reason,
                    "capability": format!("{:?}", denied.capability),
                    "targets": resolved_targets,
                })
                .to_string();
                let _ = self
                    .storage
                    .execute_write(move |tx| {
                        complete_operation_tx(tx, op_id, OperationOutcome::Failed, &details, None)
                    })
                    .await;
                self.emit_ui(UiEvent::OperationResult {
                    operation: op_id,
                    outcome: OperationOutcome::Failed,
                });
                return Err(SkillError::PolicyDenied {
                    tool_id: desc.id,
                    capability: denied.capability,
                    reason: denied.reason,
                });
            }
            PolicyDecision::ApprovalRequired(req_info) => {
                if ctx.state.can_transition_to(RequestState::AwaitingApproval) {
                    let _ = ctx.transition_to(RequestState::AwaitingApproval);
                    let next_state = ctx.state;
                    let _ = self
                        .storage
                        .execute_write(move |tx| {
                            update_request_state_tx(tx, req_id, next_state, None, None, None)
                        })
                        .await;
                    self.emit_ui(UiEvent::RequestState {
                        request: req_id,
                        state: next_state,
                    });
                }

                let summary = format!(
                    "{} ({})",
                    req_info.target_summary, req_info.effect_summary
                );
                let now_str = jiff::Timestamp::now().to_string();
                let approval_rec = ApprovalRecord {
                    operation_id: op_id.to_string(),
                    user_id: user_id.to_string(),
                    nonce: Uuid::now_v7().to_string(),
                    summary: summary.clone(),
                    args_hash: req_info.arguments_hash_sha256.clone(),
                    status: "blocked_until_stage_5b".to_string(),
                    expires_at: now_str.clone(),
                    decided_at: None,
                    created_at: now_str,
                };
                let _ = self
                    .storage
                    .execute_write(move |tx| {
                        insert_approval_tx(tx, &approval_rec)?;
                        complete_operation_tx(
                            tx,
                            op_id,
                            OperationOutcome::Failed,
                            "{\"reason\":\"approvals_unavailable_until_stage_5b\"}",
                            None,
                        )
                    })
                    .await;
                self.emit_ui(UiEvent::ApprovalRequested {
                    operation: op_id,
                    summary: summary.clone(),
                });
                self.emit_ui(UiEvent::OperationResult {
                    operation: op_id,
                    outcome: OperationOutcome::Failed,
                });
                return Err(SkillError::ApprovalBlockedUntil5B {
                    tool_id: desc.id,
                    capability: req_info.capability,
                    summary,
                });
            }
            PolicyDecision::Allow => {}
        }

        let skill_ctx = SkillContext {
            request_id: ctx.request_id,
            operation_id: op_id,
            user_id: ctx.user_id,
            session_id: ctx.session_id,
            cancel_token: ctx.cancel_token.clone(),
        };

        let timeout_dur = Duration::from_millis(desc.timeout_ms.max(100));
        let exec_res =
            tokio::time::timeout(timeout_dur, skill.execute(validated_args, skill_ctx)).await;

        let output = match exec_res {
            Err(_elapsed) => {
                let outcome = if desc.idempotency.is_idempotent {
                    OperationOutcome::Failed
                } else {
                    OperationOutcome::UnknownOutcome
                };
                let details = json!({
                    "error": "timeout",
                    "timeout_ms": desc.timeout_ms
                })
                .to_string();
                let _ = self
                    .storage
                    .execute_write(move |tx| {
                        complete_operation_tx(tx, op_id, outcome, &details, None)
                    })
                    .await;
                self.emit_ui(UiEvent::OperationResult {
                    operation: op_id,
                    outcome,
                });
                return Err(SkillError::Timeout {
                    tool_id: desc.id,
                    timeout_ms: desc.timeout_ms,
                });
            }
            Ok(Err(core_err)) => {
                let err_msg = core_err.to_string();
                if err_msg.contains("skill_unavailable:") {
                    let details = json!({ "unavailable": err_msg }).to_string();
                    let _ = self
                        .storage
                        .execute_write(move |tx| {
                            complete_operation_tx(
                                tx,
                                op_id,
                                OperationOutcome::Failed,
                                &details,
                                None,
                            )
                        })
                        .await;
                    self.emit_ui(UiEvent::OperationResult {
                        operation: op_id,
                        outcome: OperationOutcome::Failed,
                    });
                    return Err(SkillError::SkillUnavailable {
                        tool_id: desc.id,
                        reason: err_msg,
                    });
                }

                let outcome = if matches!(core_err, CoreError::Cancelled) {
                    OperationOutcome::UnknownOutcome
                } else {
                    OperationOutcome::Failed
                };
                let details = json!({ "error": err_msg }).to_string();
                let _ = self
                    .storage
                    .execute_write(move |tx| {
                        complete_operation_tx(tx, op_id, outcome, &details, None)
                    })
                    .await;
                self.emit_ui(UiEvent::OperationResult {
                    operation: op_id,
                    outcome,
                });

                if matches!(core_err, CoreError::Cancelled) {
                    return Err(SkillError::Cancelled { tool_id: desc.id });
                }
                return Err(SkillError::ExecutionFailed {
                    tool_id: desc.id,
                    reason: err_msg,
                });
            }
            Ok(Ok(out)) => out,
        };

        let structured_output = output
            .structured_output
            .clone()
            .unwrap_or_else(|| json!({ "content": output.content }));

        if let Err(res_schema_err) =
            validate_value_against_schema(&desc.result_json_schema, &structured_output)
        {
            let details = json!({ "result_schema_error": res_schema_err }).to_string();
            let _ = self
                .storage
                .execute_write(move |tx| {
                    complete_operation_tx(tx, op_id, OperationOutcome::Failed, &details, None)
                })
                .await;
            self.emit_ui(UiEvent::OperationResult {
                operation: op_id,
                outcome: OperationOutcome::Failed,
            });
            return Err(SkillError::ResultSchemaValidationFailed {
                tool_id: desc.id,
                reason: res_schema_err,
            });
        }

        let max_bytes = desc
            .result_limits
            .max_output_bytes
            .min(ctx.tool_budget.max_tool_result_bytes);
        let mut bounded_evidence = output.evidence;
        bounded_evidence.truncate(desc.result_limits.max_items);

        let safe_summary = if output.safe_summary.trim().is_empty() {
            truncate_utf8_bytes(&output.content, 160)
        } else {
            truncate_utf8_bytes(&output.safe_summary, 240)
        };

        let result = SkillExecutionResult {
            operation_id: op_id,
            tool_id: desc.id.clone(),
            tool_version: desc.version.clone(),
            outcome: output.outcome,
            provider_reference: output.provider_reference.clone(),
            observed_effect: output.observed_effect.clone(),
            safe_summary: safe_summary.clone(),
            retryability: output.retryability,
            evidence: bounded_evidence,
            structured_output,
            contains_external_claims: output.contains_external_claims,
        };

        let details = json!({
            "tool_id": result.tool_id,
            "tool_version": result.tool_version,
            "outcome": format!("{:?}", result.outcome),
            "provider_reference": result.provider_reference,
            "observed_effect": result.observed_effect,
            "safe_summary": result.safe_summary,
            "evidence_count": result.evidence.len(),
            "max_bytes_limit": max_bytes,
            "contains_external_claims": result.contains_external_claims,
        })
        .to_string();

        let final_outcome = result.outcome;
        self.storage
            .execute_write(move |tx| {
                append_operation_event_tx(tx, op_id, "executed", &details)?;
                complete_operation_tx(tx, op_id, final_outcome, &details, None)
            })
            .await
            .map_err(|e| SkillError::ExecutionFailed {
                tool_id: desc.id,
                reason: format!("storage error on operation completion: {e}"),
            })?;

        self.emit_ui(UiEvent::OperationResult {
            operation: op_id,
            outcome: final_outcome,
        });

        Ok(result)
    }

    fn evaluate_all_capabilities(
        &self,
        identity: &IdentityContext,
        desc: &SkillDescriptor,
        targets_summary: &str,
        canonical_args: &str,
        args_hash: &str,
    ) -> PolicyDecision {
        let mut caps: Vec<Capability> = desc.capabilities.iter().copied().collect();
        if !caps.contains(&desc.required_capability) {
            caps.push(desc.required_capability);
        }

        let mut required_approval: Option<ApprovalRequired> = None;

        for cap in caps {
            let d = self.policy.evaluate(
                identity,
                cap,
                targets_summary,
                canonical_args,
                &desc.description,
            );
            match d {
                PolicyDecision::Denied(denied) => return PolicyDecision::Denied(denied),
                PolicyDecision::ApprovalRequired(req) => {
                    if required_approval.is_none() {
                        required_approval = Some(req);
                    }
                }
                PolicyDecision::Allow => {}
            }
        }

        if let Some(req) = required_approval {
            return PolicyDecision::ApprovalRequired(req);
        }

        if !matches!(desc.approval_requirement, ApprovalRequirement::Never) || !desc.read_only {
            if !identity.trust_source.is_trusted_principal() {
                return PolicyDecision::Denied(Denied {
                    capability: desc.required_capability,
                    reason: "untrusted principal cannot request approval".to_string(),
                });
            }
            return PolicyDecision::ApprovalRequired(ApprovalRequired {
                capability: desc.required_capability,
                target_summary: targets_summary.to_string(),
                arguments_hash_sha256: args_hash.to_string(),
                effect_summary: desc.description.clone(),
            });
        }

        PolicyDecision::Allow
    }
}

fn format_targets_summary(desc: &SkillDescriptor, targets: &[ResolvedTarget]) -> String {
    let joined = targets
        .iter()
        .map(|t| format!("{}:{}", t.kind, t.identifier))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} [{}]", desc.id, joined)
}