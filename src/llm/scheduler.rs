// src/llm/scheduler.rs
use std::sync::Arc;
use futures::StreamExt;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use crate::error::LlmError;
use crate::llm::client::LlamaHttpClient;
use crate::llm::protocol::{LlmEvent, LlmRequest};
use crate::llm::LlmBackend;
use crate::telemetry::metrics::{CallMetricsCollector, LlmCallMetrics};
use crate::telemetry::trace::{log_call_metrics, CancelPhase, CancelTracker};

/// Единственный владелец эксклюзивного LLM permit на Этапе 0.
/// Гарантирует:
/// 1) отсутствие конкурентных запросов к llama-server;
/// 2) при отмене — удержание permit до закрытия SSE-потока и подтверждения
///    остановки слота на сервере (либо истечения `cancel_grace_timeout_ms`),
///    чтобы старая и новая генерация никогда не выполнялись одновременно.
pub struct LlmPermitGate {
    backend: Arc<dyn LlmBackend>,
    http_probe: Option<LlamaHttpClient>,
    semaphore: Arc<Semaphore>,
}

impl LlmPermitGate {
    pub fn new(backend: Arc<dyn LlmBackend>) -> Self {
        Self {
            backend,
            http_probe: None,
            semaphore: Arc::new(Semaphore::new(1)),
        }
    }

    pub fn with_llama_client(client: LlamaHttpClient) -> Self {
        Self {
            backend: Arc::new(client.clone()),
            http_probe: Some(client),
            semaphore: Arc::new(Semaphore::new(1)),
        }
    }

    pub fn available_permits(&self) -> usize {
        self.semaphore.available_permits()
    }

    pub async fn execute_exclusive<F>(
        &self,
        req: LlmRequest,
        cancel: CancellationToken,
        mut on_event: F,
    ) -> Result<LlmCallMetrics, LlmError>
    where
        F: FnMut(&LlmEvent),
    {
        let generation_id = req.generation_id;
        let mut metrics_collector = CallMetricsCollector::start_admission();
        let mut cancel_tracker = CancelTracker::new(generation_id);

        if cancel.is_cancelled() {
            cancel_tracker.mark(CancelPhase::CancellationRequested, false);
            cancel_tracker.mark(CancelPhase::ClientStreamClosed, false);
            cancel_tracker.mark(CancelPhase::BackendStoppedObserved, true);
            cancel_tracker.mark(CancelPhase::ResourceAvailable, true);
            let metrics = metrics_collector.finalize(cancel_tracker.into_timings());
            log_call_metrics(generation_id, &metrics);
            return Err(LlmError::Cancelled);
        }

        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancel_tracker.mark(CancelPhase::CancellationRequested, false);
                cancel_tracker.mark(CancelPhase::ClientStreamClosed, false);
                cancel_tracker.mark(CancelPhase::BackendStoppedObserved, true);
                cancel_tracker.mark(CancelPhase::ResourceAvailable, true);
                let metrics = metrics_collector.finalize(cancel_tracker.into_timings());
                log_call_metrics(generation_id, &metrics);
                return Err(LlmError::Cancelled);
            }
            res = self.semaphore.clone().acquire_owned() => {
                res.map_err(|_| LlmError::BackendUnavailable("LLM permit semaphore closed".to_string()))?
            }
        };

        metrics_collector.mark_permit_acquired();
        metrics_collector.mark_request_sent();

        let stream_res = self.backend.stream(req, cancel.clone()).await;
        let mut stream = match stream_res {
            Ok(s) => {
                metrics_collector.mark_response_headers();
                s
            }
            Err(LlmError::Cancelled) => {
                cancel_tracker.mark(CancelPhase::CancellationRequested, false);
                cancel_tracker.mark(CancelPhase::ClientStreamClosed, false);
                let verified = self.verify_backend_stopped_after_cancel().await;
                cancel_tracker.mark(CancelPhase::BackendStoppedObserved, verified);
                cancel_tracker.mark(CancelPhase::ResourceAvailable, verified);
                drop(permit);
                let metrics = metrics_collector.finalize(cancel_tracker.into_timings());
                log_call_metrics(generation_id, &metrics);
                return Err(LlmError::Cancelled);
            }
            Err(err) => {
                drop(permit);
                let metrics = metrics_collector.finalize(None);
                log_call_metrics(generation_id, &metrics);
                return Err(err);
            }
        };

        let mut terminal_error: Option<LlmError> = None;

        while let Some(item) = stream.next().await {
            match item {
                Ok(ev) => {
                    match &ev {
                        LlmEvent::ContentDelta(delta) => {
                            metrics_collector.observe_content_delta(delta);
                        }
                        LlmEvent::ReasoningDelta(delta) => {
                            metrics_collector.observe_reasoning_delta(delta);
                        }
                        LlmEvent::ToolCallDelta { .. } => {
                            metrics_collector.observe_tool_delta();
                        }
                        LlmEvent::Usage(u) => {
                            metrics_collector.observe_usage(
                                u.prompt_tokens,
                                u.completion_tokens,
                                u.reasoning_tokens,
                            );
                        }
                        LlmEvent::Finished { .. } => {}
                        LlmEvent::Failed(err) => {
                            terminal_error = Some(err.clone());
                        }
                    }
                    on_event(&ev);
                }
                Err(err) => {
                    terminal_error = Some(err);
                    break;
                }
            }
        }

        if matches!(terminal_error, Some(LlmError::Cancelled)) || cancel.is_cancelled() {
            cancel_tracker.mark(CancelPhase::CancellationRequested, false);
            drop(stream);
            cancel_tracker.mark(CancelPhase::ClientStreamClosed, false);

            let verified = self.verify_backend_stopped_after_cancel().await;
            if !verified {
                warn!(
                    generation_id = %generation_id,
                    "backend slot stop could not be positively verified via /slots; held permit for grace policy"
                );
            }
            cancel_tracker.mark(CancelPhase::BackendStoppedObserved, verified);
            cancel_tracker.mark(CancelPhase::ResourceAvailable, verified);
            drop(permit);

            let metrics = metrics_collector.finalize(cancel_tracker.into_timings());
            log_call_metrics(generation_id, &metrics);
            return Err(LlmError::Cancelled);
        }

        drop(stream);
        drop(permit);

        let metrics = metrics_collector.finalize(None);
        log_call_metrics(generation_id, &metrics);

        if let Some(err) = terminal_error {
            Err(err)
        } else {
            Ok(metrics)
        }
    }

    async fn verify_backend_stopped_after_cancel(&self) -> bool {
        if let Some(client) = &self.http_probe {
            client.wait_until_backend_stopped().await
        } else {
            true
        }
    }
}