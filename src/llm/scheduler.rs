// src/llm/scheduler.rs
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, Notify, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::config::LimitsConfig;
use crate::core::priority_queue::{EnqueueOutcome, PrioritySchedulerQueue, QueueCapacities};
use crate::core::request::{CancelTarget, Priority, RequestId, UserId};
use crate::error::{CoreError, LlmError};
use crate::llm::client::LlamaHttpClient;
use crate::llm::protocol::{LlmEvent, LlmRequest};
pub use crate::llm::LlmBackend;
use crate::telemetry::metrics::{CallMetricsCollector, LlmCallMetrics};
use crate::telemetry::trace::{log_call_metrics, CancelPhase, CancelTracker};

/// Профиль слотов llama-server (§4 Ядра):
/// - `ProfileA` (по умолчанию): один рабочий слот (0).
/// - `ProfileB` (опционально по выбору владельца): слот 0 для интерактивных/пользовательских,
///   слот 1 для фоновых/спекулятивных задач (но всегда не более 1 активной генерации одновременно).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlotProfile {
    ProfileA,
    ProfileB,
}

impl SlotProfile {
    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim() {
            "B" | "b" => SlotProfile::ProfileB,
            _ => SlotProfile::ProfileA,
        }
    }

    pub fn select_slot(self, priority: Priority) -> u32 {
        match self {
            SlotProfile::ProfileA => 0,
            SlotProfile::ProfileB => match priority {
                Priority::Control | Priority::ActiveInteractive | Priority::User => 0,
                Priority::Speculative | Priority::Background => 1,
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerStats {
    pub active_requests: usize,
    pub waiting_requests: usize,
    pub preempted_background_steps: u64,
    pub abort_restart_overhead_ms: u64,
    pub rejected_due_to_no_progress: u64,
}

/// Единственный владелец эксклюзивного LLM permit на Этапе 0 (сохраняется для совместимости
/// и используется внутри `LlmScheduler`).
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
        let metrics_collector = CallMetricsCollector::start_admission();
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

        self.run_with_permit(permit, metrics_collector, cancel_tracker, req, cancel, &mut on_event)
            .await
    }

    /// Новый метод: выполнение уже с захваченным permit (используется планировщиком).
    pub async fn execute_with_acquired_permit<F>(
        &self,
        permit: tokio::sync::OwnedSemaphorePermit,
        metrics_collector: CallMetricsCollector,
        cancel_tracker: CancelTracker,
        req: LlmRequest,
        cancel: CancellationToken,
        on_event: &mut F,
    ) -> Result<LlmCallMetrics, LlmError>
    where
        F: FnMut(&LlmEvent),
    {
        self.run_with_permit(permit, metrics_collector, cancel_tracker, req, cancel, on_event)
            .await
    }

    async fn run_with_permit<F>(
        &self,
        permit: tokio::sync::OwnedSemaphorePermit,
        mut metrics_collector: CallMetricsCollector,
        mut cancel_tracker: CancelTracker,
        req: LlmRequest,
        cancel: CancellationToken,
        on_event: &mut F,
    ) -> Result<LlmCallMetrics, LlmError>
    where
        F: FnMut(&LlmEvent),
    {
        let generation_id = req.generation_id;
        metrics_collector.mark_permit_acquired();
        metrics_collector.mark_request_sent();

        // ---- дальше дословно вся «пост-permit» часть старого execute_exclusive ----
        let stream_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(LlmError::Cancelled),
            res = self.backend.stream(req, cancel.clone()) => res,
        };

        let mut stream = match stream_res {
            Ok(s) => { metrics_collector.mark_response_headers(); s }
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

        loop {
            if cancel.is_cancelled() {
                terminal_error = Some(LlmError::Cancelled);
                break;
            }
            let next_item = tokio::select! {
                biased;
                _ = cancel.cancelled() => { terminal_error = Some(LlmError::Cancelled); break; }
                item = stream.next() => item,
            };
            let Some(item) = next_item else { break; };
            match item {
                Ok(ev) => {
                    match &ev {
                        LlmEvent::ContentDelta(delta) => metrics_collector.observe_content_delta(delta),
                        LlmEvent::ReasoningDelta(delta) => metrics_collector.observe_reasoning_delta(delta),
                        LlmEvent::ToolCallDelta { .. } => metrics_collector.observe_tool_delta(),
                        LlmEvent::Usage(u) => metrics_collector.observe_usage(
                            u.prompt_tokens, u.completion_tokens, u.reasoning_tokens,
                        ),
                        LlmEvent::Finished { .. } => {}
                        LlmEvent::Failed(err) => { terminal_error = Some(err.clone()); }
                    }
                    on_event(&ev);
                    if cancel.is_cancelled() {
                        terminal_error = Some(LlmError::Cancelled);
                        break;
                    }
                }
                Err(err) => { terminal_error = Some(err); break; }
            }
        }

        if matches!(terminal_error, Some(LlmError::Cancelled)) || cancel.is_cancelled() {
            cancel_tracker.mark(CancelPhase::CancellationRequested, false);
            drop(stream);
            cancel_tracker.mark(CancelPhase::ClientStreamClosed, false);
            let verified = self.verify_backend_stopped_after_cancel().await;
            if !verified {
                warn!(generation_id = %generation_id,
                    "backend slot stop could not be positively verified via /slots; held permit for grace policy");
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
        if let Some(err) = terminal_error { Err(err) } else { Ok(metrics) }
    }

    async fn verify_backend_stopped_after_cancel(&self) -> bool {
        if let Some(client) = &self.http_probe {
            client.wait_until_backend_stopped().await
        } else {
            true
        }
    }
}

struct ActiveRunningSlot {
    request_id: RequestId,
    user_id: UserId,
    priority: Priority,
    started_at: Instant,
    caller_cancel: CancellationToken,
    preempt_token: CancellationToken,
}

struct AdmissionTicket {
    grant_tx: oneshot::Sender<tokio::sync::OwnedSemaphorePermit>,
}

/// Приоритетный планировщик LLM (п. 4 этапа 1).
/// Владеет единственным LLM permit, очередью ожидания с приоритетами/aging и контролем вытеснения фона.
pub struct LlmScheduler {
    gate: Arc<LlmPermitGate>,
    profile: SlotProfile,
    max_bg_restarts: u32,
    queue: Arc<Mutex<PrioritySchedulerQueue<AdmissionTicket>>>,
    active_slot: Arc<Mutex<Option<ActiveRunningSlot>>>,
    dispatch_notify: Arc<Notify>,
    active_count: Arc<AtomicUsize>,
    preempted_bg_steps: Arc<AtomicU64>,
    abort_restart_overhead_ms: Arc<AtomicU64>,
    rejected_no_progress: Arc<AtomicU64>,
}

impl LlmScheduler {
    pub fn new(
        backend: Arc<dyn LlmBackend>,
        limits: &LimitsConfig,
        profile: SlotProfile,
    ) -> Self {
        Self::from_gate(
            Arc::new(LlmPermitGate::new(backend)),
            limits,
            profile,
        )
    }

    pub fn with_llama_client(
        client: LlamaHttpClient,
        limits: &LimitsConfig,
        profile: SlotProfile,
    ) -> Self {
        Self::from_gate(
            Arc::new(LlmPermitGate::with_llama_client(client)),
            limits,
            profile,
        )
    }

    fn from_gate(
        gate: Arc<LlmPermitGate>,
        limits: &LimitsConfig,
        profile: SlotProfile,
    ) -> Self {
        let capacities = QueueCapacities::from_limits(limits);
        let queue = Arc::new(Mutex::new(PrioritySchedulerQueue::new(
            capacities,
            limits.aging_promote_after_streak,
        )));

        Self {
            gate,
            profile,
            max_bg_restarts: limits.max_bg_restarts_without_progress.max(1),
            queue,
            active_slot: Arc::new(Mutex::new(None)),
            dispatch_notify: Arc::new(Notify::new()),
            active_count: Arc::new(AtomicUsize::new(0)),
            preempted_bg_steps: Arc::new(AtomicU64::new(0)),
            abort_restart_overhead_ms: Arc::new(AtomicU64::new(0)),
            rejected_no_progress: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn select_slot_for(&self, priority: Priority) -> u32 {
        self.profile.select_slot(priority)
    }

    /// Проверка очереди пользователя перед каждым шагом Wiki (п. 4 этапа 1).
    pub fn should_yield_background_step(&self) -> bool {
        let mut q = match self.queue.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        q.has_pending_user_work()
    }

    pub fn stats(&self) -> SchedulerStats {
        let waiting = {
            let mut q = match self.queue.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            q.purge_cancelled();
            q.total_len()
        };
        SchedulerStats {
            active_requests: self.active_count.load(Ordering::SeqCst),
            waiting_requests: waiting,
            preempted_background_steps: self.preempted_bg_steps.load(Ordering::SeqCst),
            abort_restart_overhead_ms: self.abort_restart_overhead_ms.load(Ordering::SeqCst),
            rejected_due_to_no_progress: self.rejected_no_progress.load(Ordering::SeqCst),
        }
    }

    /// Синхронная неблокирующая отмена через control-путь:
    /// удаляет ожидающие элементы из очереди и при совпадении отменяет текущий активный запрос.
    pub fn cancel(&self, target: CancelTarget) {
        {
            let mut q = match self.queue.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            q.cancel(target);
        }

        {
            let active = match self.active_slot.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if let Some(ref running) = *active {
                let matched = match target {
                    CancelTarget::Request(req_id) => running.request_id == req_id,
                    CancelTarget::CurrentInteractive(uid) => {
                        running.user_id == uid
                            && matches!(
                                running.priority,
                                Priority::ActiveInteractive | Priority::User | Priority::Speculative
                            )
                    }
                    CancelTarget::Operation(_) => false,
                };
                if matched {
                    running.caller_cancel.cancel();
                }
            }
        }

        self.dispatch_notify.notify_waiters();
    }

    /// Выполняет один шаг LLM под управлением приоритетного планировщика.
    /// `restart_count` — сколько раз этот фоновый шаг уже прерывался и перезапускался без прогресса.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_scheduled<F>(
        &self,
        request_id: RequestId,
        user_id: UserId,
        priority: Priority,
        coalesce_key: Option<String>,
        restart_count: u32,
        req: LlmRequest,
        cancel: CancellationToken,
        mut on_event: F,
    ) -> Result<LlmCallMetrics, CoreError>
    where
        F: FnMut(&LlmEvent) + Send,
    {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        // Запрет бесконечного cancel/restart без прогресса (п. 4 этапа 1):
        if matches!(priority, Priority::Background | Priority::Speculative)
            && restart_count >= self.max_bg_restarts
        {
            self.rejected_no_progress.fetch_add(1, Ordering::SeqCst);
            warn!(
                request_id = %request_id,
                restart_count,
                max_restarts = self.max_bg_restarts,
                "rejecting background/speculative LLM step: max restarts without progress exceeded"
            );
            return Err(CoreError::MaxRestartsExceeded {
                max_restarts: self.max_bg_restarts,
            });
        }

        let metrics_collector = CallMetricsCollector::start_admission();
        let cancel_tracker = CancelTracker::new(req.generation_id);

        if priority.is_interactive_or_user() {
            self.preempt_active_background_if_any();
        }

        let permit = self
            .acquire_prioritized_permit(request_id, user_id, priority, coalesce_key, &cancel)
            .await?;

        let preempt_token = CancellationToken::new();
        let combined_cancel = CancellationToken::new();

        {
            let mut active = match self.active_slot.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            *active = Some(ActiveRunningSlot {
                request_id,
                user_id,
                priority,
                started_at: Instant::now(),
                caller_cancel: cancel.clone(),
                preempt_token: preempt_token.clone(),
            });
        }
        self.active_count.fetch_add(1, Ordering::SeqCst);

        let cancel_bridge_caller = cancel.clone();
        let cancel_bridge_preempt = preempt_token.clone();
        let cancel_bridge_target = combined_cancel.clone();
        let bridge_handle = tokio::spawn(async move {
            tokio::select! {
                _ = cancel_bridge_caller.cancelled() => {
                    cancel_bridge_target.cancel();
                }
                _ = cancel_bridge_preempt.cancelled() => {
                    cancel_bridge_target.cancel();
                }
            }
        });

        let selected_slot = self.select_slot_for(priority);
        debug!(
            request_id = %request_id,
            priority = priority.as_str(),
            selected_slot,
            "starting scheduled LLM execution"
        );

        let started_at = Instant::now();
        let res = self
            .gate
            .execute_with_acquired_permit(
                permit,
                metrics_collector,
                cancel_tracker,
                req,
                combined_cancel,
                &mut on_event,
            )
            .await;

        bridge_handle.abort();

        let was_preempted = preempt_token.is_cancelled() && !cancel.is_cancelled();
        if was_preempted {
            let wasted_ms = started_at.elapsed().as_millis() as u64;
            self.preempted_bg_steps.fetch_add(1, Ordering::SeqCst);
            self.abort_restart_overhead_ms
                .fetch_add(wasted_ms, Ordering::SeqCst);
            info!(
                request_id = %request_id,
                wasted_ms,
                "background LLM step preempted by higher-priority user request"
            );
        }

        {
            let mut active = match self.active_slot.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            *active = None;
        }
        self.active_count.fetch_sub(1, Ordering::SeqCst);
        self.dispatch_next_waiter();

        match res {
            Ok(m) => Ok(m),
            Err(LlmError::Cancelled) => Err(CoreError::Cancelled),
            Err(other) => Err(CoreError::Llm(other)),
        }
    }

    fn preempt_active_background_if_any(&self) {
        let active = match self.active_slot.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(ref running) = *active {
            if matches!(running.priority, Priority::Background | Priority::Speculative) {
                debug!(
                    bg_request_id = %running.request_id,
                    elapsed_ms = running.started_at.elapsed().as_millis() as u64,
                    "preempting active background/speculative LLM request for incoming user request"
                );
                running.preempt_token.cancel();
            }
        }
    }

    async fn acquire_prioritized_permit(
        &self,
        request_id: RequestId,
        user_id: UserId,
        priority: Priority,
        coalesce_key: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, CoreError> {
        let (grant_tx, mut grant_rx) = oneshot::channel();
        {
            let mut q = match self.queue.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let outcome = q.enqueue(
                request_id,
                user_id,
                None,
                priority,
                coalesce_key,
                cancel.clone(),
                AdmissionTicket { grant_tx },
            )?;
            if let EnqueueOutcome::DeferredRetry { retry_after_ms } = outcome {
                return Err(CoreError::QueueOverloaded {
                    priority: format!("background_deferred_{retry_after_ms}ms"),
                    capacity: q.metrics(Priority::Background).capacity,
                });
            }
        }

        loop {
            self.dispatch_next_waiter();

            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let mut q = match self.queue.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    q.cancel(CancelTarget::Request(request_id));
                    return Err(CoreError::Cancelled);
                }
                res = &mut grant_rx => {
                    return res.map_err(|_| CoreError::Cancelled);
                }
                _ = self.dispatch_notify.notified() => {}
            }
        }
    }

    fn dispatch_next_waiter(&self) {
        if self.gate.semaphore.available_permits() == 0 {
            return;
        }

        let mut q = match self.queue.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };

        while let Ok(permit) = self.gate.semaphore.clone().try_acquire_owned() {
            if let Some(next_item) = q.pop_next() {
                if next_item.payload.grant_tx.send(permit).is_ok() {
                    return;
                }
            } else {
                drop(permit);
                return;
            }
        }
    }
}