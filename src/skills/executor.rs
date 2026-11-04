// src/skills/executor.rs
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::core::events::UiEvent;
use crate::core::request::{OperationId, OperationOutcome, RequestContext, RequestState};
use crate::error::CoreError;
use crate::llm::protocol::AssembledToolCall;
use crate::security::approvals::{
    canonicalize_json_str, canonicalize_json_value, sha256_hex, ApprovalManager, ApprovalPayload,
    ApprovalVote, PostApprovalCheckInput,
};
use crate::security::identity::IdentityContext;
use crate::security::policy::{
    ApprovalRequired, Capability, Denied, PolicyDecision, SecurityPolicy,
};
use crate::skills::catalog::SkillCatalog;
use crate::skills::lifecycle::{OperationLifecycleState, OperationLifecycleTracker};
use crate::skills::types::{
    truncate_utf8_bytes, validate_value_against_schema, ApprovalRequirement, ResolvedTarget,
    SkillContext, SkillDescriptor, SkillError, SkillExecutionResult,
};
use crate::storage::db::StorageDb;
use crate::storage::repositories::{
    append_operation_event_tx, complete_operation_tx, insert_approval_tx, insert_operation_tx,
    update_approval_status_tx, update_request_state_tx, ApprovalRecord,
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
        let canonical = canonicalize_json_str(&self.raw_arguments_json);
        sha256_hex(canonical.as_bytes())
    }
}

/// Типизированный исполнитель навыков со строгим 10-шаговым конвейером (п. 3–6 `5.md`).
#[derive(Clone)]
pub struct SkillExecutor {
    catalog: SkillCatalog,
    policy: SecurityPolicy,
    storage: StorageDb,
    ui_tx: broadcast::Sender<UiEvent>,
    approval_manager: Option<ApprovalManager>,
}

impl SkillExecutor {
    /// Конструктор этапа 5A (без `ApprovalManager` блокирует `ApprovalRequired` как `ApprovalBlockedUntil5B`).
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
            approval_manager: None,
        }
    }

    /// Конструктор этапа 5B с подключённым `ApprovalManager` для интерактивных подтверждений владельца.
    pub fn with_approval_manager(mut self, approval_manager: ApprovalManager) -> Self {
        self.approval_manager = Some(approval_manager);
        self
    }

    pub fn approval_manager(&self) -> Option<&ApprovalManager> {
        self.approval_manager.as_ref()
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

    /// Выполняет 10-шаговый конвейер п. 3–6 `5.md` с полным жизненным циклом `OperationLifecycleTracker`:
    /// `Draft -> Resolved -> AwaitingApproval -> Approved -> Executing -> Succeeded/Failed/Partial/UnknownOutcome`
    /// (+ терминальные `Rejected`, `Expired`, `CancelledBeforeExecution`).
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

        let canonical_args = canonicalize_json_value(&validated_args);
        let args_hash = sha256_hex(canonical_args.as_bytes());
        let targets_summary = format_targets_summary(&desc, &resolved_targets);

        let conditional_requires_approval = skill.requires_approval_for_call(&validated_args);
        let decision = self.evaluate_all_capabilities(
            identity,
            &desc,
            conditional_requires_approval,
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

        let mut lifecycle = OperationLifecycleTracker::new_draft(op_id, desc.id.clone());
        let _ = lifecycle.transition(
            OperationLifecycleState::Resolved,
            format!("targets resolved: {targets_summary}"),
        );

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
                )?;
                append_operation_event_tx(tx, op_id, "lifecycle:resolved", &args_for_db)
            })
            .await
            .map_err(|e| SkillError::ExecutionFailed {
                tool_id: desc.id.clone(),
                reason: format!("storage error on operation insert: {e}"),
            })?;

        if ctx.cancel_token.is_cancelled() {
            let term_state = lifecycle.apply_cancellation(desc.idempotency.is_idempotent);
            self.persist_lifecycle_terminal(
                op_id,
                term_state,
                json!({ "reason": "cancelled_before_execution" }).to_string(),
            )
            .await;
            return Err(SkillError::CancelledBeforeExecution { tool_id: desc.id });
        }

        match decision {
            PolicyDecision::Denied(denied) => {
                let _ = lifecycle.transition(
                    OperationLifecycleState::Rejected,
                    format!("policy denied: {}", denied.reason),
                );
                let details = json!({
                    "lifecycle": lifecycle.state.as_str(),
                    "denied_reason": denied.reason,
                    "capability": format!("{:?}", denied.capability),
                    "targets": resolved_targets,
                })
                .to_string();
                self.persist_lifecycle_terminal(op_id, lifecycle.state, details)
                    .await;
                return Err(SkillError::PolicyDenied {
                    tool_id: desc.id,
                    capability: denied.capability,
                    reason: denied.reason,
                });
            }
            PolicyDecision::ApprovalRequired(req_info) => {
                let _ = lifecycle.transition(
                    OperationLifecycleState::AwaitingApproval,
                    "awaiting owner approval",
                );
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

                // Если ApprovalManager не подключён (режим 5A) — сохраняем совместимость с тестами 5A
                let Some(approval_mgr) = &self.approval_manager else {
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
                };

                // Полный поток подтверждения Части 5B (п. 5 `5.md`, инварианты N8, N9, N10)
                let preview = skill.build_approval_preview(&validated_args, &resolved_targets);
                let expected_rev = skill.expected_resource_revision(&validated_args);
                let content_hashes = skill.content_attachment_hashes(&validated_args);
                let is_reversible = skill.is_reversible_low_risk();
                let nonce = Uuid::now_v7();
                let now_ts = jiff::Timestamp::now();
                let ttl = if is_reversible {
                    approval_mgr.voice_ttl()
                } else {
                    approval_mgr.default_ttl()
                };
                let expires_at = now_ts
                    .checked_add(jiff::Span::new().seconds(ttl.as_secs() as i64))
                    .unwrap_or(now_ts);

                let payload = ApprovalPayload::new(
                    user_id,
                    op_id,
                    desc.id.clone(),
                    desc.version.clone(),
                    req_info.capability,
                    desc.side_effect_class,
                    desc.approval_requirement,
                    is_reversible,
                    resolved_targets.clone(),
                    &validated_args,
                    expected_rev,
                    content_hashes,
                    preview.clone(),
                    None,
                    expires_at,
                    nonce,
                );

                let human_summary = format!(
                    "{} [hash={}]",
                    preview.format_human_summary(&desc.id, &desc.version),
                    &payload.exact_operation_hash[..12]
                );

                let approval_rec = ApprovalRecord {
                    operation_id: op_id.to_string(),
                    user_id: user_id.to_string(),
                    nonce: nonce.to_string(),
                    summary: human_summary.clone(),
                    args_hash: payload.exact_operation_hash.clone(),
                    status: "pending".to_string(),
                    expires_at: expires_at.to_string(),
                    decided_at: None,
                    created_at: now_ts.to_string(),
                };

                self.storage
                    .execute_write(move |tx| {
                        insert_approval_tx(tx, &approval_rec)?;
                        append_operation_event_tx(
                            tx,
                            op_id,
                            "lifecycle:awaiting_approval",
                            &approval_rec.summary,
                        )
                    })
                    .await
                    .map_err(|e| SkillError::ExecutionFailed {
                        tool_id: desc.id.clone(),
                        reason: format!("failed to persist pending approval: {e}"),
                    })?;

                let rx = approval_mgr.register_pending(payload.clone());
                self.emit_ui(UiEvent::ApprovalRequested {
                    operation: op_id,
                    summary: human_summary,
                });

                // Ожидание решения владельца БЕЗ транзакции SQLite (N8) и БЕЗ LLM permit (N9)
                let wait_res = tokio::select! {
                    _ = ctx.cancel_token.cancelled() => {
                        let _ = approval_mgr.remove_pending(op_id);
                        Err(SkillError::CancelledBeforeExecution { tool_id: desc.id.clone() })
                    }
                    _ = tokio::time::sleep(ttl) => {
                        let _ = approval_mgr.remove_pending(op_id);
                        Err(SkillError::ApprovalExpired {
                            tool_id: desc.id.clone(),
                            operation_id: op_id,
                        })
                    }
                    decision_res = rx => {
                        match decision_res {
                            Ok(d) => Ok(d),
                            Err(_) => Err(SkillError::ApprovalExpired {
                                tool_id: desc.id.clone(),
                                operation_id: op_id,
                            }),
                        }
                    }
                };

                let owner_decision = match wait_res {
                    Err(err) => {
                        let (next_lc, db_status) = match &err {
                            SkillError::CancelledBeforeExecution { .. } => (
                                OperationLifecycleState::CancelledBeforeExecution,
                                "cancelled_before_execution",
                            ),
                            _ => (OperationLifecycleState::Expired, "expired"),
                        };
                        let _ = lifecycle.transition(next_lc, db_status);
                        let now_s = jiff::Timestamp::now().to_string();
                        let status_owned = db_status.to_string();
                        let _ = self
                            .storage
                            .execute_write(move |tx| {
                                update_approval_status_tx(
                                    tx,
                                    op_id,
                                    &status_owned,
                                    Some(&now_s),
                                )
                            })
                            .await;
                        self.persist_lifecycle_terminal(
                            op_id,
                            lifecycle.state,
                            json!({ "approval_status": db_status }).to_string(),
                        )
                        .await;
                        return Err(err);
                    }
                    Ok(d) => d,
                };

                let decided_str = owner_decision.decided_at.to_string();
                if owner_decision.vote == ApprovalVote::Reject {
                    let _ = lifecycle.transition(
                        OperationLifecycleState::Rejected,
                        "owner explicitly rejected operation",
                    );
                    let _ = self
                        .storage
                        .execute_write(move |tx| {
                            update_approval_status_tx(tx, op_id, "rejected", Some(&decided_str))
                        })
                        .await;
                    self.persist_lifecycle_terminal(
                        op_id,
                        lifecycle.state,
                        json!({ "approval_vote": "reject" }).to_string(),
                    )
                    .await;
                    return Err(SkillError::ApprovalRejected {
                        tool_id: desc.id,
                        operation_id: op_id,
                    });
                }

                let _ = lifecycle.transition(
                    OperationLifecycleState::Approved,
                    "owner approved operation",
                );
                let _ = self
                    .storage
                    .execute_write(move |tx| {
                        update_approval_status_tx(tx, op_id, "approved", Some(&decided_str))?;
                        append_operation_event_tx(tx, op_id, "lifecycle:approved", &decided_str)
                    })
                    .await;

                // Шаг 8b (п. 5 `5.md`, N10): повторно разрешаем цели, ревизию, хеши контента/diff и проверяем policy
                let current_targets = skill.resolve_targets(&validated_args).map_err(|e| {
                    SkillError::TargetResolutionFailed {
                        tool_id: desc.id.clone(),
                        reason: e,
                    }
                })?;
                let current_preview =
                    skill.build_approval_preview(&validated_args, &current_targets);
                let current_rev = skill.expected_resource_revision(&validated_args);
                let current_hashes = skill.content_attachment_hashes(&validated_args);

                let post_check = PostApprovalCheckInput {
                    current_targets,
                    current_validated_args: validated_args.clone(),
                    current_resource_revision: current_rev,
                    current_content_hashes: current_hashes,
                    current_preview,
                };

                if let Err(integrity_err) = approval_mgr.verify_post_approval_integrity(
                    &payload,
                    &post_check,
                    identity,
                    &self.policy,
                ) {
                    let reason_str = integrity_err.to_string();
                    let _ = lifecycle.transition(
                        OperationLifecycleState::Rejected,
                        format!("post-approval check failed: {reason_str}"),
                    );
                    self.persist_lifecycle_terminal(
                        op_id,
                        lifecycle.state,
                        json!({ "post_approval_error": reason_str }).to_string(),
                    )
                    .await;
                    return Err(SkillError::ApprovalStateChanged {
                        tool_id: desc.id,
                        operation_id: op_id,
                        reason: reason_str,
                    });
                }

                // Возвращаем состояние запроса в WaitingForTool перед стартом исполнения
                if ctx.state.can_transition_to(RequestState::WaitingForTool) {
                    let _ = ctx.transition_to(RequestState::WaitingForTool);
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
            }
            PolicyDecision::Allow => {}
        }

        if ctx.cancel_token.is_cancelled() {
            let term = lifecycle.apply_cancellation(desc.idempotency.is_idempotent);
            self.persist_lifecycle_terminal(
                op_id,
                term,
                json!({ "reason": "cancelled_before_execution" }).to_string(),
            )
            .await;
            return Err(SkillError::CancelledBeforeExecution { tool_id: desc.id });
        }

        // Переход в Executing (п. 4 `5.md`)
        let _ = lifecycle.transition(OperationLifecycleState::Executing, "skill execution started");
        let _ = self
            .storage
            .execute_write(move |tx| {
                append_operation_event_tx(tx, op_id, "lifecycle:executing", "{}")
            })
            .await;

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
                let lc_target = if desc.idempotency.is_idempotent {
                    OperationLifecycleState::Failed
                } else {
                    OperationLifecycleState::UnknownOutcome
                };
                let _ = lifecycle.transition(lc_target, "execution timed out");
                let details = json!({
                    "lifecycle": lifecycle.state.as_str(),
                    "error": "timeout",
                    "timeout_ms": desc.timeout_ms
                })
                .to_string();
                self.persist_lifecycle_terminal(op_id, lifecycle.state, details)
                    .await;
                return Err(SkillError::Timeout {
                    tool_id: desc.id,
                    timeout_ms: desc.timeout_ms,
                });
            }
            Ok(Err(core_err)) => {
                let err_msg = core_err.to_string();
                if err_msg.contains("skill_unavailable:") {
                    let _ = lifecycle.transition(OperationLifecycleState::Failed, &err_msg);
                    let details = json!({
                        "lifecycle": lifecycle.state.as_str(),
                        "unavailable": err_msg
                    })
                    .to_string();
                    self.persist_lifecycle_terminal(op_id, lifecycle.state, details)
                        .await;
                    return Err(SkillError::SkillUnavailable {
                        tool_id: desc.id,
                        reason: err_msg,
                    });
                }

                let lc_target = if matches!(core_err, CoreError::Cancelled) {
                    if desc.idempotency.is_idempotent {
                        OperationLifecycleState::Failed
                    } else {
                        OperationLifecycleState::UnknownOutcome
                    }
                } else {
                    OperationLifecycleState::Failed
                };
                let _ = lifecycle.transition(lc_target, &err_msg);
                let details = json!({
                    "lifecycle": lifecycle.state.as_str(),
                    "error": err_msg
                })
                .to_string();
                self.persist_lifecycle_terminal(op_id, lifecycle.state, details)
                    .await;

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
            let _ = lifecycle.transition(OperationLifecycleState::Failed, &res_schema_err);
            let details = json!({
                "lifecycle": lifecycle.state.as_str(),
                "result_schema_error": res_schema_err
            })
            .to_string();
            self.persist_lifecycle_terminal(op_id, lifecycle.state, details)
                .await;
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

        let lc_final = match output.outcome {
            OperationOutcome::Succeeded => OperationLifecycleState::Succeeded,
            OperationOutcome::Partial => OperationLifecycleState::Partial,
            OperationOutcome::Failed => OperationLifecycleState::Failed,
            OperationOutcome::UnknownOutcome => OperationLifecycleState::UnknownOutcome,
        };
        let _ = lifecycle.transition(lc_final, "skill returned outcome");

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
            "lifecycle": lifecycle.state.as_str(),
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

    async fn persist_lifecycle_terminal(
        &self,
        op_id: OperationId,
        lc_state: OperationLifecycleState,
        details: String,
    ) {
        let outcome = lc_state
            .to_operation_outcome()
            .unwrap_or(OperationOutcome::Failed);
        let lc_event = format!("lifecycle:{}", lc_state.as_str());
        let _ = self
            .storage
            .execute_write(move |tx| {
                append_operation_event_tx(tx, op_id, &lc_event, &details)?;
                complete_operation_tx(tx, op_id, outcome, &details, None)
            })
            .await;
        self.emit_ui(UiEvent::OperationResult {
            operation: op_id,
            outcome,
        });
    }

    fn evaluate_all_capabilities(
        &self,
        identity: &IdentityContext,
        desc: &SkillDescriptor,
        conditional_requires_approval: bool,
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
            let d = self.policy.evaluate_with_sensitivity(
                identity,
                cap,
                conditional_requires_approval,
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

        let descriptor_demands_approval = match desc.approval_requirement {
            ApprovalRequirement::Never => !desc.read_only,
            ApprovalRequirement::ConditionalPolicy => {
                !desc.read_only || conditional_requires_approval
            }
            ApprovalRequirement::AlwaysHighImpact => true,
        };

        if descriptor_demands_approval {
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