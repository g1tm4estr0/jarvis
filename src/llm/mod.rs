// src/llm/mod.rs
pub mod capabilities;
pub mod client;
pub mod output_parser;
pub mod prompt_builder;
pub mod protocol;
pub mod scheduler;
pub mod token_budget;

pub mod permit {
    pub use crate::llm::scheduler::LlmPermitGate;
}

use std::pin::Pin;
use futures::Stream;
use tokio_util::sync::CancellationToken;
use crate::error::LlmError;
use crate::llm::protocol::{LlmEvent, LlmRequest};

pub type LlmEventStream = Pin<Box<dyn Stream<Item = Result<LlmEvent, LlmError>> + Send>>;

pub trait LlmBackend: Send + Sync {
    fn stream(
        &self,
        req: LlmRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>>;
}