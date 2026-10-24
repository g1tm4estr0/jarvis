// src/skills/types.rs
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use tokio_util::sync::CancellationToken;

use crate::core::request::{GenerationId, OperationId, RequestId, SessionId, UserId};
use crate::error::CoreError;
use crate::security::policy::Capability;

/// Ось верификации утверждений (Ядро §6; Supported назначается только кодом по проверенному основанию).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationState {
    Unverified,
    Assumption,
    Supported,
    Disputed,
}

/// Политика озвучивания и отображения сегмента ответа (Ядро §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkillRiskClass {
    ReadOnly,
    MutatingRequiresApproval,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDescriptor {
    pub name: String,
    pub description: String,
    pub required_capability: Capability,
    pub risk_class: SkillRiskClass,
    pub read_only: bool,
    pub parameters_json_schema: Value,
}

#[derive(Debug, Clone)]
pub struct SkillContext {
    pub request_id: RequestId,
    pub operation_id: OperationId,
    pub user_id: UserId,
    pub session_id: SessionId,
    pub cancel_token: CancellationToken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillExecutionOutput {
    pub content: String,
    pub contains_external_claims: bool,
}

/// Трейт навыка (Ядро §6: `descriptor() + execute(validated args, ctx)`).
pub trait Skill: Send + Sync {
    fn descriptor(&self) -> &SkillDescriptor;

    /// Структурная проверка JSON-аргументов перед проверкой policy и запуском.
    fn validate_args(&self, raw_json: &str) -> Result<Value, String>;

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

/// Безопасный read-only инструмент без побочных эффектов для проверки tool loop на этапе 1B (п. 10 `1.md`).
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
                        "query": { "type": "string" }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }),
            },
        }
    }
}

impl Skill for EchoReadOnlyTestSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn validate_args(&self, raw_json: &str) -> Result<Value, String> {
        let parsed: Value = serde_json::from_str(raw_json)
            .map_err(|e| format!("invalid JSON arguments: {e}"))?;
        let obj = parsed
            .as_object()
            .ok_or_else(|| "tool arguments must be a JSON object".to_string())?;
        if obj.len() != 1 || !obj.contains_key("query") {
            return Err("expected single required string field 'query'".to_string());
        }
        let query = obj
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| "field 'query' must be a string".to_string())?;
        if query.trim().is_empty() {
            return Err("field 'query' cannot be empty".to_string());
        }
        Ok(parsed)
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
            Ok(SkillExecutionOutput {
                content: format!("status_ok:{query}"),
                contains_external_claims: false,
            })
        })
    }
}