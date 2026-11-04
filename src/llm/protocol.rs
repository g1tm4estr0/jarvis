// src/llm/protocol.rs
use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use crate::error::LlmError;

pub use crate::llm::LlmEventStream as LlmStream;
pub type FunctionCallPayload = AssembledToolCall;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmMessage {
    pub role: MessageRole,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl LlmMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::System,
            content: content.into(),
            name: None,
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::User,
            content: content.into(),
            name: None,
            tool_call_id: None,
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Assistant,
            content: content.into(),
            name: None,
            tool_call_id: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GenerationOptions {
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    #[serde(default)]
    pub seed: Option<u64>,
    pub enable_thinking: Option<bool>,
    pub json_schema: Option<Value>,
    pub tools: Option<Vec<Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmRequest {
    pub generation_id: Uuid,
    pub messages: Vec<LlmMessage>,
    pub options: GenerationOptions,
}

impl LlmRequest {
    pub fn new_simple_user(prompt: impl Into<String>, enable_thinking: Option<bool>) -> Self {
        Self {
            generation_id: Uuid::now_v7(),
            messages: vec![LlmMessage::user(prompt)],
            options: GenerationOptions {
                max_tokens: Some(1024),
                temperature: Some(0.6),
                top_p: Some(0.95),
                seed: None,
                enable_thinking,
                json_schema: None,
                tools: None,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub reasoning_tokens: Option<u32>,
    pub total_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    Unknown(String),
}

impl FinishReason {
    pub fn from_wire(raw: &str) -> Self {
        match raw {
            "stop" | "eos" => Self::Stop,
            "length" | "max_tokens" => Self::Length,
            "tool_calls" | "function_call" => Self::ToolCalls,
            other => Self::Unknown(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssembledToolCall {
    pub index: usize,
    pub id: String,
    pub name: String,
    pub arguments_json: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LlmEvent {
    ContentDelta(String),
    ReasoningDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_fragment: String,
    },
    Usage(TokenUsage),
    Finished {
        reason: FinishReason,
        tool_calls: Vec<AssembledToolCall>,
    },
    Failed(LlmError),
}

#[derive(Debug, Default, Clone)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    raw_arguments: String,
}

/// Собирает фрагменты ToolCallDelta по индексу/ID вызова и проверяет полноту JSON
/// только в момент финализации потока (не исполняет и не парсит частичный JSON на лету).
#[derive(Debug, Default, Clone)]
pub struct ToolCallAccumulator {
    by_index: BTreeMap<usize, PartialToolCall>,
    id_to_index: BTreeMap<String, usize>,
}

impl ToolCallAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_delta(
        &mut self,
        index: Option<usize>,
        id: Option<&str>,
        name: Option<&str>,
        arguments_fragment: &str,
    ) -> LlmEvent {
        let resolved_idx = match (index, id) {
            (Some(idx), Some(call_id)) => {
                self.id_to_index.insert(call_id.to_string(), idx);
                idx
            }
            (Some(idx), None) => idx,
            (None, Some(call_id)) => {
                if let Some(&existing) = self.id_to_index.get(call_id) {
                    existing
                } else {
                    let next_idx = self.by_index.keys().next_back().map(|k| k + 1).unwrap_or(0);
                    self.id_to_index.insert(call_id.to_string(), next_idx);
                    next_idx
                }
            }
            (None, None) => self.by_index.keys().next_back().copied().unwrap_or(0),
        };

        let entry = self.by_index.entry(resolved_idx).or_default();
        if let Some(call_id) = id {
            if !call_id.is_empty() {
                entry.id = Some(call_id.to_string());
            }
        }
        if let Some(fn_name) = name {
            if !fn_name.is_empty() {
                entry.name = Some(fn_name.to_string());
            }
        }
        entry.raw_arguments.push_str(arguments_fragment);

        LlmEvent::ToolCallDelta {
            index: resolved_idx,
            id: id.map(str::to_string),
            name: name.map(str::to_string),
            arguments_fragment: arguments_fragment.to_string(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_index.is_empty()
    }

    pub fn finalize(self) -> Result<Vec<AssembledToolCall>, LlmError> {
        let mut out = Vec::with_capacity(self.by_index.len());
        for (index, partial) in self.by_index {
            let name = partial.name.ok_or_else(|| {
                LlmError::Protocol(format!("tool call at index {index} is missing function name"))
            })?;
            let id = partial
                .id
                .unwrap_or_else(|| format!("call_{index}"));

            let raw_args = partial.raw_arguments.trim();
            let arguments_json: Value = if raw_args.is_empty() {
                Value::Object(serde_json::Map::new())
            } else {
                serde_json::from_str(raw_args).map_err(|err| {
                    LlmError::Protocol(format!(
                        "incomplete or invalid JSON in tool call '{name}' (index {index}): {err}"
                    ))
                })?
            };

            if !arguments_json.is_object() {
                return Err(LlmError::Protocol(format!(
                    "tool call '{name}' arguments must be a JSON object, got {arguments_json}"
                )));
            }

            out.push(AssembledToolCall {
                index,
                id,
                name,
                arguments_json,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_tool_call_assembled_on_finalize() {
        let mut acc = ToolCallAccumulator::new();
        acc.push_delta(Some(0), Some("call_1"), Some("search_wiki"), "{\"qu");
        acc.push_delta(Some(0), None, None, "ery\":\"Рж");
        acc.push_delta(Some(0), None, None, "авчина\",\"limit\":5}");

        let calls = acc.finalize().expect("valid JSON must assemble");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].name, "search_wiki");
        assert_eq!(calls[0].arguments_json["query"], "Ржавчина");
        assert_eq!(calls[0].arguments_json["limit"], 5);
    }

    #[test]
    fn truncated_tool_call_json_fails_on_finalize() {
        let mut acc = ToolCallAccumulator::new();
        acc.push_delta(Some(0), Some("call_1"), Some("search_wiki"), "{\"query\":\"test\"");
        let err = acc.finalize().expect_err("truncated JSON must be rejected");
        assert!(matches!(err, LlmError::Protocol(_)));
    }
}