// src/telemetry/metrics.rs
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};

static FIRST_CALL_OBSERVED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmupState {
    ColdFirstRequest,
    Warm,
}

impl WarmupState {
    pub fn next_for_process() -> Self {
        if FIRST_CALL_OBSERVED.swap(true, Ordering::SeqCst) {
            Self::Warm
        } else {
            Self::ColdFirstRequest
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancellationTimings {
    pub cancel_to_stream_closed_ms: Option<u64>,
    pub stream_closed_to_backend_stopped_ms: Option<u64>,
    pub backend_stopped_to_resource_available_ms: Option<u64>,
    pub total_cancel_duration_ms: Option<u64>,
    pub backend_stop_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmCallMetrics {
    pub warmup_state: WarmupState,
    pub admission_wait_ms: u64,
    pub backend_wait_ms: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub time_to_first_final_text_ms: Option<u64>,
    pub time_to_first_sentence_ms: Option<u64>,
    pub total_duration_ms: u64,
    pub cancellation: Option<CancellationTimings>,
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub reasoning_tokens: Option<u32>,
    pub process_rss_bytes: Option<u64>,
    pub backend_vram_used_bytes: Option<u64>,
}

pub struct CallMetricsCollector {
    warmup_state: WarmupState,
    enqueued_at: Instant,
    permit_acquired_at: Option<Instant>,
    request_sent_at: Option<Instant>,
    headers_received_at: Option<Instant>,
    first_token_at: Option<Instant>,
    first_final_text_at: Option<Instant>,
    first_sentence_at: Option<Instant>,
    sentence_accum: String,
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    reasoning_tokens: Option<u32>,
}

impl CallMetricsCollector {
    pub fn start_admission() -> Self {
        Self {
            warmup_state: WarmupState::next_for_process(),
            enqueued_at: Instant::now(),
            permit_acquired_at: None,
            request_sent_at: None,
            headers_received_at: None,
            first_token_at: None,
            first_final_text_at: None,
            first_sentence_at: None,
            sentence_accum: String::new(),
            prompt_tokens: None,
            completion_tokens: None,
            reasoning_tokens: None,
        }
    }

    pub fn mark_permit_acquired(&mut self) {
        self.permit_acquired_at = Some(Instant::now());
    }

    pub fn mark_request_sent(&mut self) {
        self.request_sent_at = Some(Instant::now());
    }

    pub fn mark_response_headers(&mut self) {
        if self.headers_received_at.is_none() {
            self.headers_received_at = Some(Instant::now());
        }
    }

    pub fn observe_reasoning_delta(&mut self, delta: &str) {
        if !delta.is_empty() && self.first_token_at.is_none() {
            self.first_token_at = Some(Instant::now());
        }
    }

    pub fn observe_tool_delta(&mut self) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(Instant::now());
        }
    }

    pub fn observe_content_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let now = Instant::now();
        if self.first_token_at.is_none() {
            self.first_token_at = Some(now);
        }
        if self.first_final_text_at.is_none() {
            self.first_final_text_at = Some(now);
        }
        if self.first_sentence_at.is_none() {
            self.sentence_accum.push_str(delta);
            if has_completed_utterance(&self.sentence_accum) {
                self.first_sentence_at = Some(now);
            }
        }
    }

    pub fn observe_usage(
        &mut self,
        prompt_tokens: u32,
        completion_tokens: u32,
        reasoning_tokens: Option<u32>,
    ) {
        self.prompt_tokens = Some(prompt_tokens);
        self.completion_tokens = Some(completion_tokens);
        if reasoning_tokens.is_some() {
            self.reasoning_tokens = reasoning_tokens;
        }
    }

    pub fn finalize(self, cancellation: Option<CancellationTimings>) -> LlmCallMetrics {
        let now = Instant::now();
        let admission_wait_ms = self
            .permit_acquired_at
            .unwrap_or(now)
            .saturating_duration_since(self.enqueued_at)
            .as_millis() as u64;

        let sent_base = self
            .request_sent_at
            .or(self.permit_acquired_at)
            .unwrap_or(self.enqueued_at);

        let backend_wait_ms = self
            .headers_received_at
            .map(|t| t.saturating_duration_since(sent_base).as_millis() as u64);

        let ttft_ms = self
            .first_token_at
            .map(|t| t.saturating_duration_since(sent_base).as_millis() as u64);

        let time_to_first_final_text_ms = self
            .first_final_text_at
            .map(|t| t.saturating_duration_since(sent_base).as_millis() as u64);

        let time_to_first_sentence_ms = self
            .first_sentence_at
            .map(|t| t.saturating_duration_since(sent_base).as_millis() as u64);

        let total_duration_ms = now
            .saturating_duration_since(self.enqueued_at)
            .as_millis() as u64;

        LlmCallMetrics {
            warmup_state: self.warmup_state,
            admission_wait_ms,
            backend_wait_ms,
            ttft_ms,
            time_to_first_final_text_ms,
            time_to_first_sentence_ms,
            total_duration_ms,
            cancellation,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            reasoning_tokens: self.reasoning_tokens,
            process_rss_bytes: sample_current_process_rss_bytes(),
            backend_vram_used_bytes: sample_gpu_vram_used_bytes().map(|(_, used)| used),
        }
    }
}

pub fn has_completed_utterance(text: &str) -> bool {
    let trimmed_start = text.trim_start();
    if trimmed_start.trim_end().chars().count() < 2 {
        return false;
    }
    trimmed_start.contains('.')
        || trimmed_start.contains('!')
        || trimmed_start.contains('?')
        || trimmed_start.contains('…')
        || trimmed_start.contains('\n')
}

pub fn sample_current_process_rss_bytes() -> Option<u64> {
    let pid = Pid::from_u32(std::process::id());
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).map(|p| p.memory())
}

pub fn sample_gpu_vram_used_bytes() -> Option<(u64, u64)> {
    let nvml = nvml_wrapper::Nvml::init().ok()?;
    let device = nvml.device_by_index(0).ok()?;
    let mem = device.memory_info().ok()?;
    Some((mem.total, mem.used))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentence_boundary_detection() {
        assert!(!has_completed_utterance(""));
        assert!(!has_completed_utterance("Привет"));
        assert!(!has_completed_utterance("\nПривет"));
        assert!(has_completed_utterance("Привет!"));
        assert!(has_completed_utterance("Готово."));
        assert!(has_completed_utterance("Первая строка\n"));
    }
}