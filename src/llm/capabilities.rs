// src/llm/capabilities.rs
use serde::{Deserialize, Serialize};
use crate::error::LlmError;
use crate::llm::protocol::LlmRequest;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityState {
    Supported,
    Unsupported,
    Unknown,
}

impl CapabilityState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unsupported => "unsupported",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmCapabilities {
    pub server_version: Option<String>,
    pub model_id: Option<String>,
    pub n_parallel: Option<u32>,
    pub n_ctx_total: Option<u32>,
    pub n_ctx_per_slot: Option<u32>,
    pub kv_unified: Option<bool>,
    pub tokenize: CapabilityState,
    pub tool_calls: CapabilityState,
    pub reasoning_content: CapabilityState,
    pub chat_json_schema: CapabilityState,
    pub completion_json_schema: CapabilityState,
    pub enable_thinking_param: CapabilityState,
    pub slots_endpoint: CapabilityState,
    pub metrics_endpoint: CapabilityState,
}

impl Default for LlmCapabilities {
    fn default() -> Self {
        Self {
            server_version: None,
            model_id: None,
            n_parallel: None,
            n_ctx_total: None,
            n_ctx_per_slot: None,
            kv_unified: None,
            tokenize: CapabilityState::Unknown,
            tool_calls: CapabilityState::Unknown,
            reasoning_content: CapabilityState::Unknown,
            chat_json_schema: CapabilityState::Unknown,
            completion_json_schema: CapabilityState::Unknown,
            enable_thinking_param: CapabilityState::Unknown,
            slots_endpoint: CapabilityState::Unknown,
            metrics_endpoint: CapabilityState::Unknown,
        }
    }
}

impl LlmCapabilities {
    /// Проверяет, не требует ли запрос возможностей, которые явно помечены как Unsupported.
    pub fn ensure_request_supported(&self, req: &LlmRequest) -> Result<(), LlmError> {
        if let Some(tools) = &req.options.tools {
            if !tools.is_empty() && self.tool_calls == CapabilityState::Unsupported {
                return Err(LlmError::UnsupportedCapability("tool_calls".to_string()));
            }
        }
        if req.options.json_schema.is_some()
            && self.chat_json_schema == CapabilityState::Unsupported
        {
            return Err(LlmError::UnsupportedCapability(
                "chat_json_schema".to_string(),
            ));
        }
        if req.options.enable_thinking.is_some()
            && self.enable_thinking_param == CapabilityState::Unsupported
        {
            return Err(LlmError::UnsupportedCapability(
                "chat_template_kwargs.enable_thinking".to_string(),
            ));
        }
        Ok(())
    }
}