// src/telemetry/trace.rs
use std::time::Instant;
use tracing::info;
use uuid::Uuid;
use crate::telemetry::metrics::{CancellationTimings, LlmCallMetrics};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelPhase {
    CancellationRequested,
    ClientStreamClosed,
    BackendStoppedObserved,
    ResourceAvailable,
}

#[derive(Debug, Clone)]
pub struct CancelTracker {
    pub generation_id: Uuid,
    pub requested_at: Option<Instant>,
    pub stream_closed_at: Option<Instant>,
    pub backend_stopped_at: Option<Instant>,
    pub resource_available_at: Option<Instant>,
    pub backend_stop_verified: bool,
}

impl CancelTracker {
    pub fn new(generation_id: Uuid) -> Self {
        Self {
            generation_id,
            requested_at: None,
            stream_closed_at: None,
            backend_stopped_at: None,
            resource_available_at: None,
            backend_stop_verified: false,
        }
    }

    pub fn mark(&mut self, phase: CancelPhase, verified: bool) {
        let now = Instant::now();
        match phase {
            CancelPhase::CancellationRequested => {
                if self.requested_at.is_none() {
                    self.requested_at = Some(now);
                    info!(
                        generation_id = %self.generation_id,
                        phase = "CancellationRequested",
                        "cancellation requested for LLM stream"
                    );
                }
            }
            CancelPhase::ClientStreamClosed => {
                if self.stream_closed_at.is_none() {
                    self.stream_closed_at = Some(now);
                    info!(
                        generation_id = %self.generation_id,
                        phase = "ClientStreamClosed",
                        "HTTP SSE stream closed on client side"
                    );
                }
            }
            CancelPhase::BackendStoppedObserved => {
                if self.backend_stopped_at.is_none() {
                    self.backend_stopped_at = Some(now);
                    self.backend_stop_verified = verified;
                    info!(
                        generation_id = %self.generation_id,
                        phase = "BackendStoppedObserved",
                        backend_stop_verified = verified,
                        "backend slot stop phase recorded"
                    );
                }
            }
            CancelPhase::ResourceAvailable => {
                if self.resource_available_at.is_none() {
                    self.resource_available_at = Some(now);
                    info!(
                        generation_id = %self.generation_id,
                        phase = "ResourceAvailable",
                        "LLM permit ready to be released"
                    );
                }
            }
        }
    }

    pub fn into_timings(self) -> Option<CancellationTimings> {
        let req_at = self.requested_at?;
        let cancel_to_stream_closed_ms = self
            .stream_closed_at
            .map(|t| t.saturating_duration_since(req_at).as_millis() as u64);

        let stream_closed_to_backend_stopped_ms = match (self.stream_closed_at, self.backend_stopped_at) {
            (Some(closed), Some(stopped)) => {
                Some(stopped.saturating_duration_since(closed).as_millis() as u64)
            }
            _ => None,
        };

        let backend_stopped_to_resource_available_ms =
            match (self.backend_stopped_at, self.resource_available_at) {
                (Some(stopped), Some(avail)) => {
                    Some(avail.saturating_duration_since(stopped).as_millis() as u64)
                }
                _ => None,
            };

        let total_cancel_duration_ms = self
            .resource_available_at
            .or(self.backend_stopped_at)
            .or(self.stream_closed_at)
            .map(|end| end.saturating_duration_since(req_at).as_millis() as u64);

        Some(CancellationTimings {
            cancel_to_stream_closed_ms,
            stream_closed_to_backend_stopped_ms,
            backend_stopped_to_resource_available_ms,
            total_cancel_duration_ms,
            backend_stop_verified: self.backend_stop_verified,
        })
    }
}

pub fn log_call_metrics(generation_id: Uuid, metrics: &LlmCallMetrics) {
    info!(
        generation_id = %generation_id,
        warmup_state = ?metrics.warmup_state,
        admission_wait_ms = metrics.admission_wait_ms,
        backend_wait_ms = ?metrics.backend_wait_ms,
        ttft_ms = ?metrics.ttft_ms,
        time_to_first_final_text_ms = ?metrics.time_to_first_final_text_ms,
        time_to_first_sentence_ms = ?metrics.time_to_first_sentence_ms,
        total_duration_ms = metrics.total_duration_ms,
        prompt_tokens = ?metrics.prompt_tokens,
        completion_tokens = ?metrics.completion_tokens,
        reasoning_tokens = ?metrics.reasoning_tokens,
        process_rss_bytes = ?metrics.process_rss_bytes,
        backend_vram_used_bytes = ?metrics.backend_vram_used_bytes,
        cancellation = ?metrics.cancellation,
        "LLM operation completed"
    );
}