// src/core/orchestrator.rs
use std::collections::HashMap;
use std::sync::Arc;
use serde_json::Value;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::config::LimitsConfig;
use crate::core::events::UiEvent;
use crate::core::request::{
    GenerationId, RequestContext, RequestOutcome, RequestState, TextSource,
};
use crate::error::CoreError;
use crate::llm::protocol::{
    AssembledToolCall, GenerationOptions, LlmEvent, LlmMessage, LlmRequest, MessageRole,
};
use crate::llm::scheduler::LlmScheduler;
use crate::security::approvals::ApprovalManager;
use crate::security::identity::IdentityContext;
use crate::security::policy::SecurityPolicy;
use crate::skills::catalog::SkillCatalog;
use crate::skills::executor::{CompletedToolCall, SkillExecutor};
use crate::skills::gate::PassThroughGate;
use crate::skills::types::{Skill, SkillError};
use crate::skills::verifier::VerificationContext;
use crate::storage::db::StorageDb;
use crate::storage::repositories::update_request_state_tx;

/// Оркестратор жизненного цикла запроса и цикла вызовов инструментов (п. 10 `1.md` + Этап 5A/5B).
#[derive(Clone)]
pub struct Orchestrator {
    scheduler: Arc<LlmScheduler>,
    storage: StorageDb,
    gate: PassThroughGate,
    limits: LimitsConfig,
    ui_tx: broadcast::Sender<UiEvent>,
    catalog: SkillCatalog,
    executor: SkillExecutor,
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
        let catalog = SkillCatalog::new();
        let executor = SkillExecutor::new(
            catalog.clone(),
            policy,
            storage.clone(),
            ui_tx.clone(),
        );
        Self {
            scheduler,
            storage,
            gate,
            limits,
            ui_tx,
            catalog,
            executor,
        }
    }

    /// Подключает `ApprovalManager` этапа 5B к исполнителю навыков `SkillExecutor`.
    pub fn with_approval_manager(mut self, approval_manager: ApprovalManager) -> Self {
        self.executor = self.executor.with_approval_manager(approval_manager);
        self
    }

    pub fn catalog(&self) -> &SkillCatalog {
        &self.catalog
    }

    pub fn executor(&self) -> &SkillExecutor {
        &self.executor
    }

    pub fn register_skill(&self, skill: Arc<dyn Skill>) {
        if self.catalog.register(skill.clone()).is_err() {
            self.catalog.register_unchecked(skill);
        }
    }

    pub fn get_skill(&self, name: &str) -> Option<Arc<dyn Skill>> {
        self.catalog.get(name)
    }

    fn build_tools_spec(&self) -> Option<Vec<Value>> {
        self.catalog.build_llm_tools_spec_for(None)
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
    /// подготовка -> LLM -> сбор полного tool call -> валидация -> policy -> approval -> исполнение -> верификация -> публикация.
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
        if matches!(ctx.state, RequestState::Received | RequestState::Queued) {
            self.persist_state(ctx, RequestState::Preparing, None, None)
                .await?;
        }

        let user_text = match &ctx.source {
            TextSource::DirectText { text } => text.clone(),
            TextSource::VoiceTranscript { text, .. } => text.clone(),
        };

        let mut conversation: Vec<LlmMessage> = vec![LlmMessage::user(user_text)];
        let tools_spec = self.build_tools_spec();
        let mut failed_args_counts: HashMap<(String, String), u32> = HashMap::new();
        let mut verification_ctx = VerificationContext::default();
        let mut cumulative_tool_output_bytes: usize = 0;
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

            // 3. Если модель не запросила tool call — верификация (ClaimVerifier) и публикация через PublicationGate
            if assembled_calls.is_empty() {
                self.persist_state(ctx, RequestState::Verifying, None, None)
                    .await?;
                ctx.check_deadline_and_cancel()?;

                self.persist_state(ctx, RequestState::Responding, None, None)
                    .await?;

                let mut published_text = String::new();
                for delta in buffered_deltas {
                    // Инвариант N5: перед каждой публикацией проверяем, что запрос не отменён и не истёк.
                    ctx.check_deadline_and_cancel()?;
                    if let Some(seg) = self.gate.filter_segment_verified(
                        ctx.request_id,
                        generation_id,
                        sequence_counter,
                        &delta,
                        None,
                        &verification_ctx,
                    ) {
                        sequence_counter = sequence_counter.saturating_add(1);
                        published_text.push_str(&seg.text);
                        self.emit_ui(UiEvent::ResponseSegment(seg));
                    }
                }

                let final_out = if published_text.is_empty() {
                    step_text
                } else {
                    published_text
                };
                self.persist_state(ctx, RequestState::Completed, Some(&final_out), None)
                    .await?;
                return Ok(final_out);
            }

            // 4. Сбор полного tool call завершён -> проверяем лимит шагов и суммарного вывода (п. 9 `5.md`)
            if ctx.tool_budget.steps_used >= ctx.tool_budget.max_steps {
                return Err(CoreError::ResourceRejected(format!(
                    "tool loop exceeded max_steps ({})",
                    ctx.tool_budget.max_steps
                )));
            }
            ctx.tool_budget.steps_used = ctx.tool_budget.steps_used.saturating_add(1);

            self.persist_state(ctx, RequestState::WaitingForTool, None, None)
                .await?;

            if !step_text.is_empty() {
                conversation.push(LlmMessage::assistant(step_text));
            }

            for call in assembled_calls {
                ctx.check_deadline_and_cancel()?;
                let tool_observation = self
                    .process_single_tool_call(
                        ctx,
                        identity,
                        &call,
                        &mut failed_args_counts,
                        &mut verification_ctx,
                    )
                    .await?;

                // Лимит суммарного объёма вывода всех инструментов за запрос (п. 9 `5.md`)
                let total_output_limit = ctx.tool_budget.max_tool_result_bytes.saturating_mul(2);
                cumulative_tool_output_bytes =
                    cumulative_tool_output_bytes.saturating_add(tool_observation.len());

                if cumulative_tool_output_bytes > total_output_limit {
                    // Возвращаем понятный partial result при исчерпании суммарного бюджета вывода (п. 9 `5.md`)
                    let partial_summary = Self::build_partial_budget_summary(
                        &verification_ctx,
                        cumulative_tool_output_bytes,
                        total_output_limit,
                    );
                    if !ctx.state.can_transition_to(RequestState::Verifying) {
                        let _ = self
                            .persist_state(ctx, RequestState::WaitingForLlm, None, None)
                            .await;
                        let _ = self
                            .persist_state(ctx, RequestState::Generating, None, None)
                            .await;
                    }
                    self.persist_state(ctx, RequestState::Verifying, None, None)
                        .await?;
                    self.persist_state(ctx, RequestState::Responding, None, None)
                        .await?;
                    if let Some(seg) = self.gate.filter_segment_verified(
                        ctx.request_id,
                        generation_id,
                        sequence_counter,
                        &partial_summary,
                        None,
                        &verification_ctx,
                    ) {
                        self.emit_ui(UiEvent::ResponseSegment(seg));
                    }
                    self.persist_state(
                        ctx,
                        RequestState::Completed,
                        Some(&partial_summary),
                        None,
                    )
                    .await?;
                    return Ok(partial_summary);
                }

                conversation.push(LlmMessage {
                    role: MessageRole::Tool,
                    content: tool_observation,
                    name: Some(call.name.clone()),
                    tool_call_id: Some(call.id.clone()),
                });
            }
        }
    }

    fn build_partial_budget_summary(
        verification_ctx: &VerificationContext,
        used_bytes: usize,
        limit_bytes: usize,
    ) -> String {
        let summaries: Vec<String> = verification_ctx
            .executed_operations
            .iter()
            .map(|op| format!("{}: {}", op.tool_id, op.safe_summary))
            .collect();
        format!(
            "[PartialResult: исчерпан суммарный лимит вывода инструментов ({used_bytes}/{limit_bytes} байт)]. Собранные данные: {}",
            summaries.join("; ")
        )
    }

    async fn process_single_tool_call(
        &self,
        ctx: &mut RequestContext,
        identity: &IdentityContext,
        call: &AssembledToolCall,
        failed_args_counts: &mut HashMap<(String, String), u32>,
        verification_ctx: &mut VerificationContext,
    ) -> Result<String, CoreError> {
        let completed_call = CompletedToolCall::from_assembled(call);
        let args_hash = completed_call.canonical_args_sha256();

        match self
            .executor
            .execute_tool_call(ctx, identity, &completed_call)
            .await
        {
            Ok(exec_result) => {
                let obs = if let Some(plain_str) = exec_result
                    .structured_output
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|_| {
                        !exec_result.contains_external_claims && exec_result.evidence.is_empty()
                    })
                {
                    crate::skills::types::truncate_utf8_bytes(
                        plain_str,
                        ctx.tool_budget.max_tool_result_bytes,
                    )
                } else {
                    exec_result.to_llm_observation_json(ctx.tool_budget.max_tool_result_bytes)
                };
                verification_ctx.record_skill_result(exec_result);
                Ok(obs)
            }
            Err(skill_err) => {
                verification_ctx
                    .record_rejected_or_unverified_args(completed_call.raw_arguments_json.clone());
                match skill_err {
                    SkillError::UnknownTool { ref tool_id }
                    | SkillError::VersionMismatch { ref tool_id, .. } => {
                        let count = failed_args_counts
                            .entry((tool_id.clone(), args_hash))
                            .and_modify(|c| *c += 1)
                            .or_insert(1);
                        if *count >= ctx.tool_budget.max_identical_failed_args {
                            return Err(CoreError::ResourceRejected(format!(
                                "repeated unknown or mismatched tool '{}' {} times",
                                tool_id, count
                            )));
                        }
                        Ok(format!("error: {skill_err}"))
                    }
                    SkillError::InvalidJson {
                        ref tool_id,
                        ref reason,
                    }
                    | SkillError::SchemaValidationFailed {
                        ref tool_id,
                        ref reason,
                    }
                    | SkillError::SemanticConstraintViolation {
                        ref tool_id,
                        ref reason,
                    }
                    | SkillError::TargetResolutionFailed {
                        ref tool_id,
                        ref reason,
                    } => {
                        let count = failed_args_counts
                            .entry((tool_id.clone(), args_hash))
                            .and_modify(|c| *c += 1)
                            .or_insert(1);
                        if *count >= ctx.tool_budget.max_identical_failed_args {
                            return Err(CoreError::ResourceRejected(format!(
                                "tool '{}' failed validation {} times with identical arguments: {}",
                                tool_id, count, reason
                            )));
                        }
                        Ok(format!("validation_error: {reason}"))
                    }
                    SkillError::SkillUnavailable { reason, .. } => {
                        Ok(format!("unavailable_error: {reason}"))
                    }
                    SkillError::PolicyDenied {
                        tool_id, reason, ..
                    } => Err(CoreError::ResourceRejected(format!(
                        "policy denied tool '{}': {}",
                        tool_id, reason
                    ))),
                    SkillError::ApprovalBlockedUntil5B { .. } => {
                        Err(CoreError::ApprovalsUnavailable)
                    }
                    SkillError::ApprovalRejected {
                        tool_id,
                        operation_id,
                    } => Err(CoreError::ResourceRejected(format!(
                        "owner rejected approval for tool '{tool_id}' (operation {operation_id})"
                    ))),
                    SkillError::ApprovalExpired {
                        tool_id,
                        operation_id,
                    } => Err(CoreError::ResourceRejected(format!(
                        "approval expired for tool '{tool_id}' (operation {operation_id})"
                    ))),
                    SkillError::ApprovalStateChanged {
                        tool_id,
                        operation_id,
                        reason,
                    } => Err(CoreError::ResourceRejected(format!(
                        "post-approval state changed for tool '{tool_id}' (operation {operation_id}): {reason}"
                    ))),
                    SkillError::CancelledBeforeExecution { .. }
                    | SkillError::Cancelled { .. } => Err(CoreError::Cancelled),
                    SkillError::Timeout {
                        tool_id,
                        timeout_ms,
                    } => Err(CoreError::ResourceRejected(format!(
                        "tool '{tool_id}' timed out after {timeout_ms} ms"
                    ))),
                    SkillError::ResultSchemaValidationFailed { tool_id, reason }
                    | SkillError::ExecutionFailed { tool_id, reason }
                    | SkillError::InvalidDescriptor { tool_id, reason } => {
                        Err(CoreError::ResourceRejected(format!(
                            "tool '{tool_id}' execution error: {reason}"
                        )))
                    }
                }
            }
        }
    }
}