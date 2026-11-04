// src/skills/types.rs
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::core::request::{
    GenerationId, OperationId, OperationOutcome, RequestId, SessionId, UserId,
};
use crate::error::CoreError;
use crate::security::approvals::ApprovalPreview;
use crate::security::policy::Capability;

/// Ось верификации утверждений (Ядро §6; Supported назначается только кодом по проверенному основанию).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum VerificationState {
    Unverified,
    Assumption,
    Supported,
    Disputed,
}

/// Политика озвучивания и отображения сегмента ответа (Ядро §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SpeechPolicy {
    LowRiskStreaming,
    VerifyBeforeSpeak,
    TextOnly,
}

/// Канонический сегмент ответа после прохождения `skills::gate` (Ядро §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseSegment {
    pub request: RequestId,
    pub generation: GenerationId,
    pub sequence: u32,
    pub text: String,
    pub verification_state: VerificationState,
    pub speech_policy: SpeechPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SkillRiskClass {
    ReadOnly,
    MutatingRequiresApproval,
}

/// Класс побочных эффектов навыка (п. 1 `5.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SideEffectClass {
    ReadOnly,
    LocalStateMutation,
    ExternalNetworkRead,
    ExternalCommunication,
}

/// Политика повторов навыка (п. 1 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillRetryPolicy {
    pub max_retries: u32,
    pub backoff_ms: u64,
    pub retry_on_timeout: bool,
}

impl SkillRetryPolicy {
    pub const fn no_retry() -> Self {
        Self {
            max_retries: 0,
            backoff_ms: 0,
            retry_on_timeout: false,
        }
    }

    pub const fn read_only_default() -> Self {
        Self {
            max_retries: 1,
            backoff_ms: 100,
            retry_on_timeout: false,
        }
    }
}

/// Свойства идемпотентности навыка (п. 1 `5.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdempotencyCapabilities {
    pub is_idempotent: bool,
    pub supports_dedup_key: bool,
    pub safe_to_replay_on_unknown_outcome: bool,
}

impl IdempotencyCapabilities {
    pub const fn pure_read_only() -> Self {
        Self {
            is_idempotent: true,
            supports_dedup_key: false,
            safe_to_replay_on_unknown_outcome: true,
        }
    }

    pub const fn non_idempotent_external() -> Self {
        Self {
            is_idempotent: false,
            supports_dedup_key: true,
            safe_to_replay_on_unknown_outcome: false,
        }
    }
}

/// Требование подтверждения владельцем в дескрипторе навыка (п. 1 `5.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ApprovalRequirement {
    Never,
    ConditionalPolicy,
    AlwaysHighImpact,
}

/// Лимиты размера и структуры результата навыка (п. 1 `5.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillResultLimits {
    pub max_output_bytes: usize,
    pub max_items: usize,
}

impl Default for SkillResultLimits {
    fn default() -> Self {
        Self {
            max_output_bytes: 16 * 1024,
            max_items: 20,
        }
    }
}

/// Декларативный smoke-тест аргументов в паспорте навыка (п. 1 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillSmokeTestCase {
    pub name: String,
    pub args_json: Value,
    pub expect_schema_valid: bool,
    pub expect_semantic_valid: bool,
}

/// Полный паспорт навыка (п. 1 `5.md` + обратная совместимость с этапом 1B).
/// Инструкции навыка являются данными описания и НЕ являются исполняемым плагином
/// или источником глобальных прав (инвариант N1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDescriptor {
    // Поля этапа 1B (сохранены для обратной совместимости):
    pub name: String,
    pub description: String,
    pub required_capability: Capability,
    pub risk_class: SkillRiskClass,
    pub read_only: bool,
    pub parameters_json_schema: Value,
    // Полный паспорт Этапа 5A (п. 1 `5.md`):
    pub id: String,
    pub version: String,
    pub semantic_description: String,
    pub aliases: Vec<String>,
    pub intent_examples: Vec<String>,
    pub result_json_schema: Value,
    pub capabilities: BTreeSet<Capability>,
    pub side_effect_class: SideEffectClass,
    pub timeout_ms: u64,
    pub retry_policy: SkillRetryPolicy,
    pub idempotency: IdempotencyCapabilities,
    pub approval_requirement: ApprovalRequirement,
    pub result_limits: SkillResultLimits,
    pub test_cases: Vec<SkillSmokeTestCase>,
}

impl SkillDescriptor {
    /// Проверяет целостность паспорта навыка, компилируемость JSON-схем и согласованность
    /// класса побочных эффектов с требуемыми capabilities и политикой подтверждений.
    pub fn validate_contract(&self) -> Result<(), SkillError> {
        let tool_id = if self.id.trim().is_empty() {
            self.name.clone()
        } else {
            self.id.clone()
        };

        if self.name.trim().is_empty() || self.id.trim().is_empty() || self.name != self.id {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "skill 'id' and 'name' must be non-empty and identical".to_string(),
            });
        }
        if self.version.trim().is_empty() {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "skill 'version' must not be empty".to_string(),
            });
        }
        if self.description.trim().is_empty() || self.semantic_description.trim().is_empty() {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "skill description and semantic_description must not be empty".to_string(),
            });
        }
        if self.capabilities.is_empty() || !self.capabilities.contains(&self.required_capability) {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "capabilities set must be non-empty and include required_capability"
                    .to_string(),
            });
        }
        if self.timeout_ms == 0 {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "timeout_ms must be > 0".to_string(),
            });
        }
        if self.result_limits.max_output_bytes == 0 || self.result_limits.max_items == 0 {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "result_limits (max_output_bytes, max_items) must be > 0".to_string(),
            });
        }
        if self.test_cases.is_empty() {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "descriptor must include at least one test_case".to_string(),
            });
        }

        let has_mutating_cap = self.capabilities.iter().any(|c| c.is_mutating());
        if has_mutating_cap
            && (self.read_only
                || self.risk_class == SkillRiskClass::ReadOnly
                || matches!(
                    self.side_effect_class,
                    SideEffectClass::ReadOnly | SideEffectClass::ExternalNetworkRead
                )
                || self.approval_requirement == ApprovalRequirement::Never)
        {
            return Err(SkillError::InvalidDescriptor {
                tool_id,
                reason: "skill with mutating capability cannot be marked read_only or ApprovalRequirement::Never".to_string(),
            });
        }

        jsonschema::validator_for(&self.parameters_json_schema).map_err(|e| {
            SkillError::InvalidDescriptor {
                tool_id: tool_id.clone(),
                reason: format!("invalid parameters_json_schema: {e}"),
            }
        })?;

        jsonschema::validator_for(&self.result_json_schema).map_err(|e| {
            SkillError::InvalidDescriptor {
                tool_id,
                reason: format!("invalid result_json_schema: {e}"),
            }
        })?;

        Ok(())
    }
}

/// Разрешённая цель вызова навыка на шаге 6 `SkillExecutor` (п. 3 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedTarget {
    pub kind: String,
    pub identifier: String,
    pub summary: String,
}

/// Наблюдаемый эффект выполнения навыка (п. 6 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ObservedEffect {
    NoneReadOnly,
    ReadItems { count: usize },
    BlockedBeforeExecution { reason: String },
    ExternalAction { summary: String },
}

/// Классификация допустимости повторной попытки (п. 6 `5.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Retryability {
    Retryable,
    NonRetryable,
    RequiresNewApproval,
    UnsafeUnknownOutcome,
}

/// Ссылка на доказательство в результате выполнения навыка (п. 6 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillEvidenceRef {
    pub evidence_id: String,
    pub source_id: String,
    pub locator_summary: String,
    pub verification_state: VerificationState,
}

/// Полный типизированный результат выполнения навыка (п. 6 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillExecutionResult {
    pub operation_id: OperationId,
    pub tool_id: String,
    pub tool_version: String,
    pub outcome: OperationOutcome,
    pub provider_reference: Option<String>,
    pub observed_effect: ObservedEffect,
    pub safe_summary: String,
    pub retryability: Retryability,
    pub evidence: Vec<SkillEvidenceRef>,
    pub structured_output: Value,
    pub contains_external_claims: bool,
}

impl SkillExecutionResult {
    /// Сериализует безопасное и компактное представление результата для передачи в tool-сообщение LLM.
    pub fn to_llm_observation_json(&self, max_bytes: usize) -> String {
        let payload = json!({
            "operation_id": self.operation_id.to_string(),
            "tool_id": self.tool_id,
            "tool_version": self.tool_version,
            "outcome": format!("{:?}", self.outcome),
            "provider_reference": self.provider_reference,
            "observed_effect": self.observed_effect,
            "safe_summary": self.safe_summary,
            "retryability": self.retryability,
            "evidence_count": self.evidence.len(),
            "evidence": self.evidence,
            "result": self.structured_output,
        });
        let raw = serde_json::to_string(&payload).unwrap_or_else(|_| {
            json!({
                "operation_id": self.operation_id.to_string(),
                "outcome": format!("{:?}", self.outcome),
                "safe_summary": self.safe_summary,
            })
            .to_string()
        });
        truncate_utf8_bytes(&raw, max_bytes)
    }
}

#[derive(Debug, Clone)]
pub struct SkillContext {
    pub request_id: RequestId,
    pub operation_id: OperationId,
    pub user_id: UserId,
    pub session_id: SessionId,
    pub cancel_token: CancellationToken,
}

/// Выход конкретного `Skill::execute` (совместим с этапом 1B и несёт структурированные поля п. 6 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillExecutionOutput {
    pub content: String,
    pub contains_external_claims: bool,
    #[serde(default)]
    pub structured_output: Option<Value>,
    #[serde(default = "default_succeeded_outcome")]
    pub outcome: OperationOutcome,
    #[serde(default)]
    pub provider_reference: Option<String>,
    #[serde(default = "default_observed_effect")]
    pub observed_effect: ObservedEffect,
    #[serde(default)]
    pub safe_summary: String,
    #[serde(default = "default_retryability")]
    pub retryability: Retryability,
    #[serde(default)]
    pub evidence: Vec<SkillEvidenceRef>,
}

fn default_succeeded_outcome() -> OperationOutcome {
    OperationOutcome::Succeeded
}

fn default_observed_effect() -> ObservedEffect {
    ObservedEffect::NoneReadOnly
}

fn default_retryability() -> Retryability {
    Retryability::Retryable
}

impl SkillExecutionOutput {
    pub fn plain_read_only(content: String, contains_external_claims: bool) -> Self {
        let safe_summary = truncate_utf8_bytes(&content, 160);
        Self {
            structured_output: Some(json!({ "content": content })),
            content,
            contains_external_claims,
            outcome: OperationOutcome::Succeeded,
            provider_reference: None,
            observed_effect: ObservedEffect::NoneReadOnly,
            safe_summary,
            retryability: Retryability::Retryable,
            evidence: Vec::new(),
        }
    }
}

/// Ошибки уровня каталога и исполнителя навыков (п. 1–9 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum SkillError {
    #[error("invalid descriptor for skill '{tool_id}': {reason}")]
    InvalidDescriptor { tool_id: String, reason: String },
    #[error("unknown skill '{tool_id}'")]
    UnknownTool { tool_id: String },
    #[error("skill '{tool_id}' version mismatch: requested '{requested}', registered '{registered}'")]
    VersionMismatch {
        tool_id: String,
        requested: String,
        registered: String,
    },
    #[error("invalid JSON arguments for skill '{tool_id}': {reason}")]
    InvalidJson { tool_id: String, reason: String },
    #[error("JSON schema validation failed for skill '{tool_id}': {reason}")]
    SchemaValidationFailed { tool_id: String, reason: String },
    #[error("result JSON schema validation failed for skill '{tool_id}': {reason}")]
    ResultSchemaValidationFailed { tool_id: String, reason: String },
    #[error("semantic constraint violation for skill '{tool_id}': {reason}")]
    SemanticConstraintViolation { tool_id: String, reason: String },
    #[error("target resolution failed for skill '{tool_id}': {reason}")]
    TargetResolutionFailed { tool_id: String, reason: String },
    #[error("security policy denied skill '{tool_id}' (capability {capability:?}): {reason}")]
    PolicyDenied {
        tool_id: String,
        capability: Capability,
        reason: String,
    },
    #[error("skill '{tool_id}' requires owner approval (blocked until stage 5B, capability {capability:?}): {summary}")]
    ApprovalBlockedUntil5B {
        tool_id: String,
        capability: Capability,
        summary: String,
    },
    #[error("owner rejected approval for skill '{tool_id}' (operation {operation_id})")]
    ApprovalRejected {
        tool_id: String,
        operation_id: OperationId,
    },
    #[error("owner approval expired for skill '{tool_id}' (operation {operation_id})")]
    ApprovalExpired {
        tool_id: String,
        operation_id: OperationId,
    },
    #[error("post-approval state changed for skill '{tool_id}' (operation {operation_id}): {reason}")]
    ApprovalStateChanged {
        tool_id: String,
        operation_id: OperationId,
        reason: String,
    },
    #[error("skill '{tool_id}' cancelled before execution started")]
    CancelledBeforeExecution { tool_id: String },
    #[error("skill '{tool_id}' is registered in catalog but unavailable in current stage: {reason}")]
    SkillUnavailable { tool_id: String, reason: String },
    #[error("skill '{tool_id}' timed out after {timeout_ms} ms")]
    Timeout { tool_id: String, timeout_ms: u64 },
    #[error("skill '{tool_id}' execution cancelled")]
    Cancelled { tool_id: String },
    #[error("skill '{tool_id}' execution failed: {reason}")]
    ExecutionFailed { tool_id: String, reason: String },
}

/// Валидирует произвольное `serde_json::Value` против JSON Schema через `jsonschema`.
pub fn validate_value_against_schema(schema: &Value, instance: &Value) -> Result<(), String> {
    let validator = jsonschema::validator_for(schema)
        .map_err(|e| format!("schema compilation error: {e}"))?;
    let mut errors = validator.iter_errors(instance);
    if let Some(first_err) = errors.next() {
        return Err(first_err.to_string());
    }
    Ok(())
}

/// Базовая проверка строковых аргументов на инъекцию нулевых байтов, управляющих символов и обхода путей (`..`).
pub fn contains_forbidden_control_or_traversal(
    s: &str,
    check_path_traversal: bool,
) -> Option<&'static str> {
    if s.contains('\0') {
        return Some("string contains forbidden NUL byte");
    }
    if s.chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Some("string contains forbidden control characters");
    }
    if check_path_traversal {
        let normalized = s.replace('\\', "/");
        if normalized.contains("../")
            || normalized.ends_with("/..")
            || normalized == ".."
            || normalized.starts_with('/')
            || (s.len() >= 2 && s.as_bytes()[1] == b':')
        {
            return Some("identifier or path contains forbidden traversal or absolute path syntax");
        }
    }
    None
}

pub(crate) fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated]", &input[..end])
}

/// Трейт навыка (Ядро §6 + Этап 5A/5B п. 1–6).
pub trait Skill: Send + Sync {
    fn descriptor(&self) -> &SkillDescriptor;

    fn validate_args(&self, raw_json: &str) -> Result<Value, String> {
        let parsed: Value = serde_json::from_str(raw_json)
            .map_err(|e| format!("invalid JSON arguments: {e}"))?;
        validate_value_against_schema(&self.descriptor().parameters_json_schema, &parsed)?;
        self.check_semantic_constraints(&parsed)?;
        Ok(parsed)
    }

    fn check_semantic_constraints(&self, _validated_args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn resolve_targets(&self, _validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        Ok(vec![ResolvedTarget {
            kind: "skill".to_string(),
            identifier: self.descriptor().id.clone(),
            summary: self.descriptor().description.clone(),
        }])
    }

    /// Строит человекочитаемый предпросмотр операции для карточки подтверждения (п. 5 `5.md`).
    fn build_approval_preview(
        &self,
        validated_args: &Value,
        resolved_targets: &[ResolvedTarget],
    ) -> ApprovalPreview {
        let recipient = validated_args
            .get("recipient")
            .or_else(|| validated_args.get("chat_id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                resolved_targets
                    .iter()
                    .find(|t| t.kind.contains("recipient") || t.kind.contains("telegram"))
                    .map(|t| t.identifier.clone())
            });
        let target_path = validated_args
            .get("path")
            .or_else(|| validated_args.get("target_path"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let diff_preview = validated_args
            .get("diff")
            .or_else(|| validated_args.get("message"))
            .and_then(Value::as_str)
            .map(|s| truncate_utf8_bytes(s, 240));
        let scheduled_time = validated_args
            .get("scheduled_time")
            .and_then(Value::as_str)
            .map(str::to_string);
        let timezone = validated_args
            .get("timezone")
            .and_then(Value::as_str)
            .map(str::to_string);
        let targets_str = resolved_targets
            .iter()
            .map(|t| format!("{}:{}", t.kind, t.identifier))
            .collect::<Vec<_>>()
            .join(", ");

        ApprovalPreview {
            recipient,
            target_path,
            diff_preview,
            scheduled_time,
            timezone,
            effect_summary: format!("{} [{}]", self.descriptor().description, targets_str),
        }
    }

    /// Возвращает текущую ревизию целевого ресурса для привязки подтверждения (п. 5 `5.md`).
    fn expected_resource_revision(&self, validated_args: &Value) -> Option<String> {
        validated_args
            .get("expected_revision")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    /// Возвращает хеши содержимого/вложений для привязки подтверждения (п. 5 `5.md`).
    fn content_attachment_hashes(&self, validated_args: &Value) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for key in ["message", "content", "diff", "body"] {
            if let Some(val_str) = validated_args.get(key).and_then(Value::as_str) {
                map.insert(
                    key.to_string(),
                    crate::security::approvals::sha256_hex(val_str.as_bytes()),
                );
            }
        }
        map
    }

    /// Является ли операция низкорисковой и обратимой (допускающей голосовое подтверждение в той же сессии).
    fn is_reversible_low_risk(&self) -> bool {
        self.descriptor().read_only
    }

    /// Для навыков с `ApprovalRequirement::ConditionalPolicy` (например, чтение из корня с `sensitive_read = true`):
    /// определяет по проверенным аргументам, требуется ли подтверждение владельца для данного вызова (п. 1 `11.md`).
    fn requires_approval_for_call(&self, _validated_args: &Value) -> bool {
        match self.descriptor().approval_requirement {
            ApprovalRequirement::Never => false,
            ApprovalRequirement::ConditionalPolicy => !self.descriptor().read_only,
            ApprovalRequirement::AlwaysHighImpact => true,
        }
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCandidate {
    pub call_id: String,
    pub tool_name: String,
    pub arguments_json: String,
}

/// Безопасный read-only диагностический инструмент без побочных эффектов (этап 1B + полный паспорт 5A).
pub struct EchoReadOnlyTestSkill {
    descriptor: SkillDescriptor,
}

impl Default for EchoReadOnlyTestSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoReadOnlyTestSkill {
    pub fn new() -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::ReadLocalState);
        Self {
            descriptor: SkillDescriptor {
                name: "local_status_echo".to_string(),
                description: "Безопасный read-only диагностический инструмент без побочных эффектов"
                    .to_string(),
                required_capability: Capability::ReadLocalState,
                risk_class: SkillRiskClass::ReadOnly,
                read_only: true,
                parameters_json_schema: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "minLength": 1 }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }),
                id: "local_status_echo".to_string(),
                version: "1.0.0".to_string(),
                semantic_description:
                    "Проверка локального статуса и прохождения диагностического эхо-вызова"
                        .to_string(),
                aliases: vec!["status_echo".to_string(), "ping_local".to_string()],
                intent_examples: vec!["проверь локальный статус".to_string()],
                result_json_schema: json!({
                    "type": "object",
                    "properties": {
                        "content": { "type": "string" }
                    },
                    "required": ["content"],
                    "additionalProperties": false
                }),
                capabilities,
                side_effect_class: SideEffectClass::ReadOnly,
                timeout_ms: 2_000,
                retry_policy: SkillRetryPolicy::no_retry(),
                idempotency: IdempotencyCapabilities::pure_read_only(),
                approval_requirement: ApprovalRequirement::Never,
                result_limits: SkillResultLimits {
                    max_output_bytes: 4096,
                    max_items: 1,
                },
                test_cases: vec![
                    SkillSmokeTestCase {
                        name: "valid_echo_query".to_string(),
                        args_json: json!({ "query": "health" }),
                        expect_schema_valid: true,
                        expect_semantic_valid: true,
                    },
                    SkillSmokeTestCase {
                        name: "empty_query_rejected".to_string(),
                        args_json: json!({ "query": "   " }),
                        expect_schema_valid: true,
                        expect_semantic_valid: false,
                    },
                ],
            },
        }
    }
}

impl Skill for EchoReadOnlyTestSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let query = validated_args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| "field 'query' must be a string".to_string())?;
        if query.trim().is_empty() {
            return Err("field 'query' cannot be empty or whitespace-only".to_string());
        }
        if let Some(reason) = contains_forbidden_control_or_traversal(query, false) {
            return Err(reason.to_string());
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let query = validated_args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok(vec![ResolvedTarget {
            kind: "local_diagnostic".to_string(),
            identifier: format!("echo:{query}"),
            summary: format!("Локальная диагностика: '{query}'"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            if ctx.cancel_token.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            let query = validated_args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let content = format!("status_ok:{query}");
            Ok(SkillExecutionOutput::plain_read_only(content, false))
        })
    }
}