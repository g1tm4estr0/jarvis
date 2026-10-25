// src/core/orchestrator.rs
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::config::LimitsConfig;
use crate::core::events::UiEvent;
use crate::core::request::{
    GenerationId, OperationOutcome, RequestContext, RequestOutcome, RequestState, TextSource,
};
use crate::error::CoreError;
use crate::llm::protocol::{
    AssembledToolCall, GenerationOptions, LlmEvent, LlmMessage, LlmRequest, MessageRole,
};
use crate::llm::scheduler::LlmScheduler;
use crate::security::identity::IdentityContext;
use crate::security::policy::{PolicyDecision, SecurityPolicy};
use crate::skills::gate::PassThroughGate;
use crate::skills::types::{Skill, SkillContext};
use crate::storage::db::StorageDb;
use crate::storage::repositories::{
    append_operation_event_tx, complete_operation_tx, insert_approval_tx, insert_operation_tx,
    update_request_state_tx, ApprovalRecord,
};

/// Оркестратор жизненного цикла запроса и цикла вызовов инструментов (п. 10 `1.md`).
#[derive(Clone)]
pub struct Orchestrator {
    scheduler: Arc<LlmScheduler>,
    storage: StorageDb,
    policy: SecurityPolicy,
    gate: PassThroughGate,
    limits: LimitsConfig,
    ui_tx: broadcast::Sender<UiEvent>,
    skills: Arc<RwLock<BTreeMap<String, Arc<dyn Skill>>>>,
}

impl Orchestrator {
    pub fn new(
        scheduler: Arc<LlmScheduler>,
        storage: StorageDb,
        policy: SecurityPolicy,
        gate: PassThroughGate,
        limits: LimitsConfig,
        ui_tx: broadcast::Sender<UiEvent>,
    ) -> Self {
        Self {
            scheduler,
            storage,
            policy,
            gate,
            limits,
            ui_tx,
            skills: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn register_skill(&self, skill: Arc<dyn Skill>) {
        let mut map = self
            .skills
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(skill.descriptor().name.clone(), skill);
    }

    pub fn get_skill(&self, name: &str) -> Option<Arc<dyn Skill>> {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.get(name).cloned()
    }

    fn build_tools_spec(&self) -> Option<Vec<Value>> {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map.is_empty() {
            return None;
        }
        let specs = map
            .values()
            .map(|skill| {
                let d = skill.descriptor();
                json!({
                    "type": "function",
                    "function": {
                        "name": d.name,
                        "description": d.description,
                        "parameters": d.parameters_json_schema,
                    }
                })
            })
            .collect();
        Some(specs)
    }

    fn emit_ui(&self, ev: UiEvent) {
        let _ = self.ui_tx.send(ev);
    }

    async fn persist_state(
        &self,
        ctx: &mut RequestContext,
        next: RequestState,
        response_text: Option<&str>,
        error_msg: Option<&str>,
    ) -> Result<(), CoreError> {
        let changed = ctx.transition_to(next)?;
        if !changed {
            return Ok(());
        }
        let req_id = ctx.request_id;
        let resp_owned = response_text.map(str::to_string);
        let err_owned = error_msg.map(str::to_string);

        self.storage
            .execute_write(move |tx| {
                update_request_state_tx(
                    tx,
                    req_id,
                    next,
                    resp_owned.as_deref(),
                    err_owned.as_deref(),
                    None,
                )
            })
            .await
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        self.emit_ui(UiEvent::RequestState {
            request: req_id,
            state: next,
        });
        Ok(())
    }

    /// Выполняет полный цикл обработки `RequestContext`:
    /// подготовка -> LLM -> сбор полного tool call -> валидация -> policy -> исполнение -> наблюдение результата.
    pub async fn run_request(
        &self,
        mut ctx: RequestContext,
        identity: IdentityContext,
        enable_thinking: Option<bool>,
    ) -> RequestOutcome {
        match self
            .run_request_inner(&mut ctx, &identity, enable_thinking)
            .await
        {
            Ok(final_text) => RequestOutcome {
                request_id: ctx.request_id,
                final_state: ctx.state,
                response_text: Some(final_text),
                operations: ctx.operations.clone(),
                error: None,
            },
            Err(err) => {
                let target_terminal = match &err {
                    CoreError::Cancelled | CoreError::Llm(crate::error::LlmError::Cancelled) => {
                        RequestState::Cancelled
                    }
                    CoreError::Expired => RequestState::Expired,
                    _ => RequestState::Failed,
                };
                let err_str = err.to_string();
                let _ = self
                    .persist_state(&mut ctx, target_terminal, None, Some(&err_str))
                    .await;
                RequestOutcome {
                    request_id: ctx.request_id,
                    final_state: ctx.state,
                    response_text: None,
                    operations: ctx.operations.clone(),
                    error: Some(err),
                }
            }
        }
    }

    async fn run_request_inner(
        &self,
        ctx: &mut RequestContext,
        identity: &IdentityContext,
        enable_thinking: Option<bool>,
    ) -> Result<String, CoreError> {
        // 1. Шаг подготовки (Preparing)
        ctx.check_deadline_and_cancel()?;
        self.persist_state(ctx, RequestState::Preparing, None, None)
            .await?;

        let user_text = match &ctx.source {
            TextSource::DirectText { text } => text.clone(),
            TextSource::VoiceTranscript { text, .. } => text.clone(),
        };

        let mut conversation: Vec<LlmMessage> = vec![LlmMessage::user(user_text)];
        let tools_spec = self.build_tools_spec();
        let mut failed_args_counts: HashMap<(String, String), u32> = HashMap::new();
        let mut sequence_counter: u32 = 0;

        loop {
            ctx.check_deadline_and_cancel()?;

            // 2. Ожидание LLM (WaitingForLlm -> Generating)
            self.persist_state(ctx, RequestState::WaitingForLlm, None, None)
                .await?;
            self.persist_state(ctx, RequestState::Generating, None, None)
                .await?;

            let gen_uuid = Uuid::now_v7();
            let generation_id = GenerationId::from_uuid(gen_uuid);
            let llm_req = LlmRequest {
                generation_id: gen_uuid,
                messages: conversation.clone(),
                options: GenerationOptions {
                    max_tokens: Some(ctx.token_budget.output.min(self.limits.max_output_tokens)),
                    temperature: Some(0.6),
                    top_p: Some(0.95),
                    enable_thinking,
                    json_schema: None,
                    tools: tools_spec.clone(),
                    seed: Some(rand::random::<u64>()),
                },
            };

            let mut step_text = String::new();
            let mut assembled_calls: Vec<AssembledToolCall> = Vec::new();
            let mut buffered_deltas: Vec<String> = Vec::new();

            // Выполнение LLM-шага под защитой LlmScheduler.
            // Инвариант N9: по завершении execute_scheduled LLM permit гарантированно освобождается
            // ДО проверки policy, ожидания подтверждения или запуска инструмента.
            self.scheduler
                .execute_scheduled(
                    ctx.request_id,
                    ctx.user_id,
                    ctx.priority,
                    None,
                    0,
                    llm_req,
                    ctx.cancel_token.clone(),
                    |ev| match ev {
                        LlmEvent::ContentDelta(delta) => {
                            if !delta.is_empty() {
                                step_text.push_str(delta);
                                buffered_deltas.push(delta.clone());
                            }
                        }
                        LlmEvent::Finished { tool_calls, .. } => {
                            assembled_calls = tool_calls.clone();
                        }
                        _ => {}
                    },
                )
                .await?;

            ctx.check_deadline_and_cancel()?;

            // 3. Если модель не запросила tool call — верификация и публикация ответа через gate
            if assembled_calls.is_empty() {
                self.persist_state(ctx, RequestState::Verifying, None, None)
                    .await?;
                ctx.check_deadline_and_cancel()?;

                self.persist_state(ctx, RequestState::Responding, None, None)
                    .await?;

                for delta in buffered_deltas {
                    // Инвариант N5: перед каждой публикацией проверяем, что запрос не отменён и не истёк.
                    ctx.check_deadline_and_cancel()?;
                    if let Some(seg) = self.gate.filter_segment(
                        ctx.request_id,
                        generation_id,
                        sequence_counter,
                        &delta,
                        None,
                    ) {
                        sequence_counter = sequence_counter.saturating_add(1);
                        self.emit_ui(UiEvent::ResponseSegment(seg));
                    }
                }

                self.persist_state(ctx, RequestState::Completed, Some(&step_text), None)
                    .await?;
                return Ok(step_text);
            }

            // 4. Сбор полного tool call завершён в Finished -> проверяем лимит шагов tool loop
            if ctx.tool_budget.steps_used >= ctx.tool_budget.max_steps {
                return Err(CoreError::ResourceRejected(format!(
                    "tool loop exceeded max_steps ({})",
                    ctx.tool_budget.max_steps
                )));
            }
            ctx.tool_budget.steps_used = ctx.tool_budget.steps_used.saturating_add(1);

            // Переводим состояние в WaitingForTool перед обработкой вызовов инструментов,
            // чтобы на следующей итерации цикла переход WaitingForTool -> WaitingForLlm был валиден
            // даже если инструмент вернул ошибку валидации аргументов.
            self.persist_state(ctx, RequestState::WaitingForTool, None, None)
                .await?;

            if !step_text.is_empty() {
                conversation.push(LlmMessage::assistant(step_text));
            }

            for call in assembled_calls {
                ctx.check_deadline_and_cancel()?;
                let tool_observation = self
                    .process_single_tool_call(ctx, identity, &call, &mut failed_args_counts)
                    .await?;

                conversation.push(LlmMessage {
                    role: MessageRole::Tool,
                    content: tool_observation,
                    name: Some(call.name.clone()),
                    tool_call_id: Some(call.id.clone()),
                });
            }
        }
    }

    async fn process_single_tool_call(
        &self,
        ctx: &mut RequestContext,
        identity: &IdentityContext,
        call: &AssembledToolCall,
        failed_args_counts: &mut HashMap<(String, String), u32>,
    ) -> Result<String, CoreError> {
        let canonical_args = serde_json::to_string(&call.arguments_json)
            .unwrap_or_else(|_| "{}".to_string());
        let args_hash = SecurityPolicy::compute_args_sha256(&canonical_args);

        let Some(skill) = self.get_skill(&call.name) else {
            let count = failed_args_counts
                .entry((call.name.clone(), args_hash))
                .and_modify(|c| *c += 1)
                .or_insert(1);
            if *count >= ctx.tool_budget.max_identical_failed_args {
                return Err(CoreError::ResourceRejected(format!(
                    "repeated unknown tool '{}' {} times",
                    call.name, count
                )));
            }
            return Ok(format!("error: unknown tool '{}'", call.name));
        };

        // Шаг валидации аргументов (с защитой от повтора одинаковых ошибочных аргументов, п. 10 `1.md`)
        let validated_args = match skill.validate_args(&canonical_args) {
            Ok(v) => v,
            Err(validation_err) => {
                let count = failed_args_counts
                    .entry((call.name.clone(), args_hash))
                    .and_modify(|c| *c += 1)
                    .or_insert(1);
                if *count >= ctx.tool_budget.max_identical_failed_args {
                    return Err(CoreError::ResourceRejected(format!(
                        "tool '{}' failed validation {} times with identical arguments: {}",
                        call.name, count, validation_err
                    )));
                }
                return Ok(format!("validation_error: {validation_err}"));
            }
        };

        // Шаг проверки security policy (п. 9 и п. 10 `1.md`)
        let desc = skill.descriptor();
        let decision = self.policy.evaluate(
            identity,
            desc.required_capability,
            &desc.name,
            &canonical_args,
            &desc.description,
        );

        let requires_approval = matches!(decision, PolicyDecision::ApprovalRequired(_));
        let op_id = ctx.spawn_operation_id();
        let req_id = ctx.request_id;
        let user_id = ctx.user_id;
        let skill_name = desc.name.clone();
        let args_for_db = canonical_args.clone();
        let hash_for_db = args_hash.clone();

        // Короткая транзакция регистрации операции в БД (инвариант N8)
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
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        match decision {
            PolicyDecision::Denied(denied) => {
                let details = json!({ "denied_reason": denied.reason }).to_string();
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
                return Err(CoreError::ResourceRejected(format!(
                    "policy denied tool '{}': {}",
                    desc.name, denied.reason
                )));
            }
            PolicyDecision::ApprovalRequired(req_info) => {
                // До этапа 5B подтверждения недоступны: фиксируем запрос в БД, переводим в AwaitingApproval и блокируем исполнение (§5 и §6 Ядра).
                if ctx.state.can_transition_to(RequestState::AwaitingApproval) {
                    self.persist_state(ctx, RequestState::AwaitingApproval, None, None)
                        .await?;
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
                    summary,
                });
                self.emit_ui(UiEvent::OperationResult {
                    operation: op_id,
                    outcome: OperationOutcome::Failed,
                });
                return Err(CoreError::ApprovalsUnavailable);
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

        let exec_res = skill.execute(validated_args, skill_ctx).await;

        match exec_res {
            Ok(output) => {
                // Ограничение размера результата инструмента (п. 10 `1.md`)
                let bounded_content = Self::truncate_utf8_bytes(
                    &output.content,
                    ctx.tool_budget.max_tool_result_bytes,
                );
                let details = json!({
                    "bytes": bounded_content.len(),
                    "contains_external_claims": output.contains_external_claims
                })
                .to_string();

                self.storage
                    .execute_write(move |tx| {
                        append_operation_event_tx(tx, op_id, "executed", &details)?;
                        complete_operation_tx(tx, op_id, OperationOutcome::Succeeded, &details, None)
                    })
                    .await
                    .map_err(|e| CoreError::Storage(e.to_string()))?;

                self.emit_ui(UiEvent::OperationResult {
                    operation: op_id,
                    outcome: OperationOutcome::Succeeded,
                });

                Ok(bounded_content)
            }
            Err(err) => {
                // Инварианты N3 и N11: вызов инструмента не равен успеху; ошибка/отмена фиксируется честно.
                let outcome = if matches!(err, CoreError::Cancelled) {
                    OperationOutcome::UnknownOutcome
                } else {
                    OperationOutcome::Failed
                };
                let details = json!({ "error": err.to_string() }).to_string();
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
                Err(err)
            }
        }
    }

    fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
        if input.len() <= max_bytes {
            return input.to_string();
        }
        let mut end = max_bytes;
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...[truncated]", &input[..end])
    }
}