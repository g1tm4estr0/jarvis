// src/core/mod.rs
pub mod cpu_pool;
pub mod entity_lock;
pub mod events;
pub mod orchestrator;
pub mod priority_queue;
pub mod request;
pub mod resources;
pub mod shutdown;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::LimitsConfig;
use crate::core::cpu_pool::CpuPool;
use crate::core::entity_lock::EntityLockManager;
use crate::core::events::UiEvent;
use crate::core::orchestrator::Orchestrator;
use crate::core::priority_queue::PrioritySchedulerQueue;
use crate::core::request::{
    CancelTarget, Channel, InboundMessage, OperationId, Priority, RequestContext, RequestHandle,
    RequestId, RequestOutcome, RequestState, ToolLoopBudget, UserId,
};
use crate::core::resources::{ResourceGovernor, ResourceLimits};
use crate::core::shutdown::{
    mark_incomplete_records_on_shutdown, OwnedChildRegistry, ShutdownReport,
};
use crate::error::CoreError;
use crate::llm::scheduler::LlmScheduler;
use crate::security::approvals::{ApprovalChannelSource, ApprovalDecision, ApprovalManager};
use crate::security::identity::IdentityContext;
use crate::security::policy::SecurityPolicy;
use crate::skills::gate::PassThroughGate;
use crate::skills::types::Skill;
use crate::storage::db::StorageDb;
use crate::storage::repositories::{insert_request_from_context_tx, update_request_state_tx};

struct DispatchedRequest {
    ctx: RequestContext,
    identity: IdentityContext,
    enable_thinking: Option<bool>,
    done_tx: oneshot::Sender<RequestOutcome>,
}

#[derive(Clone)]
struct ActiveRequestEntry {
    request_id: RequestId,
    user_id: UserId,
    priority: Priority,
    operations: Vec<OperationId>,
    cancel_token: CancellationToken,
}

struct CoreSharedState {
    accepting_submissions: AtomicBool,
    publishing_enabled: AtomicBool,
    queue: StdMutex<PrioritySchedulerQueue<DispatchedRequest>>,
    active_requests: StdMutex<HashMap<RequestId, ActiveRequestEntry>>,
    dispatch_semaphore: Arc<Semaphore>,
    queue_notify: Notify,
    worker_done_notify: Notify,
    scheduler: Arc<LlmScheduler>,
    storage: StorageDb,
    orchestrator: Orchestrator,
    approval_manager: ApprovalManager,
    cpu_pool: CpuPool,
    entity_locks: EntityLockManager,
    resource_governor: ResourceGovernor,
    limits: LimitsConfig,
    request_timeout: Duration,
    ui_tx: broadcast::Sender<UiEvent>,
    control_tx: mpsc::Sender<CancelTarget>,
    owned_children: OwnedChildRegistry,
    worker_handles: StdMutex<Vec<JoinHandle<()>>>,
}

/// Единственная точка входа интерфейсов (`cli`, `telegram`, `web_ui`, `voice`) в ядро Jarvis (Ядро §6, п. 9a `1.md`).
#[derive(Clone)]
pub struct CoreHandle {
    inner: Arc<CoreSharedState>,
}

impl CoreHandle {
    /// Создаёт и запускает управляющий контур `CoreHandle` с выделенным control-путём отмены и диспетчером очереди.
    pub fn new(
        scheduler: Arc<LlmScheduler>,
        storage: StorageDb,
        cpu_pool: CpuPool,
        limits: LimitsConfig,
        request_timeout: Duration,
    ) -> Self {
        let broadcast_cap = limits.admission_queue_capacity.max(64);
        let (ui_tx, _) = broadcast::channel(broadcast_cap);
        let (control_tx, mut control_rx) =
            mpsc::channel::<CancelTarget>(limits.control_queue_capacity.max(16));

        let policy = SecurityPolicy::stage1_read_only();
        let gate = PassThroughGate::new_demo_profile();
        let approval_manager = ApprovalManager::default();
        let orchestrator = Orchestrator::new(
            scheduler.clone(),
            storage.clone(),
            policy,
            gate,
            limits.clone(),
            ui_tx.clone(),
        )
        .with_approval_manager(approval_manager.clone());

        let queue = PrioritySchedulerQueue::from_limits(&limits);
        let inner = Arc::new(CoreSharedState {
            accepting_submissions: AtomicBool::new(true),
            publishing_enabled: AtomicBool::new(true),
            queue: StdMutex::new(queue),
            active_requests: StdMutex::new(HashMap::new()),
            dispatch_semaphore: Arc::new(Semaphore::new(1)),
            queue_notify: Notify::new(),
            worker_done_notify: Notify::new(),
            scheduler,
            storage,
            orchestrator,
            approval_manager,
            cpu_pool,
            entity_locks: EntityLockManager::new(),
            resource_governor: ResourceGovernor::new(ResourceLimits::default()),
            limits,
            request_timeout,
            ui_tx,
            control_tx,
            owned_children: OwnedChildRegistry::new(),
            worker_handles: StdMutex::new(Vec::new()),
        });

        // Control-путь отмены
        let inner_ctrl = inner.clone();
        let ctrl_handle = tokio::spawn(async move {
            while let Some(target) = control_rx.recv().await {
                Self::apply_cancel_immediately(&inner_ctrl, target);
            }
        });

        // Диспетчер приоритетной очереди
        let inner_disp = inner.clone();
        let disp_handle = tokio::spawn(async move {
            Self::dispatcher_loop(inner_disp).await;
        });

        {
            let mut guards = inner
                .worker_handles
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guards.push(ctrl_handle);
            guards.push(disp_handle);
        }

        Self { inner }
    }

    pub fn register_skill(&self, skill: Arc<dyn Skill>) {
        self.inner.orchestrator.register_skill(skill);
    }

    pub fn approval_manager(&self) -> &ApprovalManager {
        &self.inner.approval_manager
    }

    pub fn entity_locks(&self) -> &EntityLockManager {
        &self.inner.entity_locks
    }

    pub fn cpu_pool(&self) -> &CpuPool {
        &self.inner.cpu_pool
    }

    pub fn storage(&self) -> &StorageDb {
        &self.inner.storage
    }

    pub fn owned_children(&self) -> &OwnedChildRegistry {
        &self.inner.owned_children
    }

    /// Канонический метод отправки входящего сообщения (Ядро §6: `async fn submit(&self, InboundMessage) -> Result<RequestHandle, CoreError>`).
    pub async fn submit(&self, msg: InboundMessage) -> Result<RequestHandle, CoreError> {
        let priority = Self::default_priority_for_channel(msg.channel);
        self.submit_with_options(msg, priority, None, None).await
    }

    /// Расширенная отправка с явным приоритетом, `coalesce_key` (для `Speculative`) и настройкой `enable_thinking`.
    pub async fn submit_with_options(
        &self,
        msg: InboundMessage,
        priority: Priority,
        coalesce_key: Option<String>,
        enable_thinking: Option<bool>,
    ) -> Result<RequestHandle, CoreError> {
        let identity = IdentityContext::owner_read_only(msg.user, msg.channel, msg.session);
        self.submit_with_identity(msg, identity, priority, coalesce_key, enable_thinking)
            .await
    }

    /// Отправка входящего сообщения с явно заданным `IdentityContext` (для сценариев с подтверждением мутаций).
    pub async fn submit_with_identity(
        &self,
        msg: InboundMessage,
        identity: IdentityContext,
        priority: Priority,
        coalesce_key: Option<String>,
        enable_thinking: Option<bool>,
    ) -> Result<RequestHandle, CoreError> {
        if !self.inner.accepting_submissions.load(Ordering::SeqCst) {
            return Err(CoreError::ResourceRejected(
                "CoreHandle is shutting down; new submissions are rejected".to_string(),
            ));
        }

        // Проверка ресурсов RAM/RSS перед допуском
        self.inner.resource_governor.check_admission(priority)?;

        let token_budget = self.inner.limits.default_token_budget();
        let tool_budget = ToolLoopBudget {
            max_steps: self.inner.limits.max_tool_steps,
            steps_used: 0,
            max_identical_failed_args: self.inner.limits.max_identical_failed_args,
            max_tool_result_bytes: self.inner.limits.max_tool_result_bytes,
        };

        let mut ctx = RequestContext::from_inbound(
            msg,
            priority,
            self.inner.request_timeout,
            token_budget,
            tool_budget,
            None,
        );
        let req_id = ctx.request_id;
        let user_id = ctx.user_id;
        let channel = ctx.channel;
        let cancel_token = ctx.cancel_token.clone();

        ctx.transition_to(RequestState::Queued)?;
        let ctx_for_db = ctx.clone();

        let (done_tx, done_rx) = oneshot::channel();

        let dispatched = DispatchedRequest {
            ctx,
            identity,
            enable_thinking,
            done_tx,
        };

        let immediate_permit: Option<OwnedSemaphorePermit> = {
            let mut q = self
                .inner
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            q.purge_cancelled();
            if q.total_len() == 0 {
                self.inner.dispatch_semaphore.clone().try_acquire_owned().ok()
            } else {
                None
            }
        };

        let mut immediate_dispatched: Option<(OwnedSemaphorePermit, DispatchedRequest)> = None;

        if let Some(permit) = immediate_permit {
            immediate_dispatched = Some((permit, dispatched));
        } else {
            let enqueue_res = {
                let mut q = self
                    .inner
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                q.enqueue(
                    req_id,
                    user_id,
                    None,
                    priority,
                    coalesce_key,
                    cancel_token.clone(),
                    dispatched,
                )
            };

            match enqueue_res {
                Ok(outcome) => match outcome {
                    crate::core::priority_queue::EnqueueOutcome::Coalesced { replaced }
                    | crate::core::priority_queue::EnqueueOutcome::DiscardedOldest {
                        discarded: replaced,
                    } => {
                        Self::complete_evicted_queued_item(self.inner.clone(), replaced);
                    }
                    crate::core::priority_queue::EnqueueOutcome::DeferredRetry {
                        retry_after_ms,
                    } => {
                        return Err(CoreError::QueueOverloaded {
                            priority: format!("Background(retry_after_{retry_after_ms}ms)"),
                            capacity: self.inner.limits.background_queue_capacity,
                        });
                    }
                    crate::core::priority_queue::EnqueueOutcome::Enqueued => {}
                },
                Err(err) => {
                    return Err(err);
                }
            }
        }

        {
            let mut active = self
                .inner
                .active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active.insert(
                req_id,
                ActiveRequestEntry {
                    request_id: req_id,
                    user_id,
                    priority,
                    operations: Vec::new(),
                    cancel_token: cancel_token.clone(),
                },
            );
        }

        if let Err(storage_err) = self
            .inner
            .storage
            .execute_write(move |tx| insert_request_from_context_tx(tx, &ctx_for_db))
            .await
        {
            {
                let mut q = self
                    .inner
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                q.cancel(CancelTarget::Request(req_id));
            }
            {
                let mut active = self
                    .inner
                    .active_requests
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                active.remove(&req_id);
            }
            drop(immediate_dispatched);
            self.inner.queue_notify.notify_one();
            return Err(CoreError::Storage(storage_err.to_string()));
        }

        if self.inner.publishing_enabled.load(Ordering::SeqCst) {
            let _ = self.inner.ui_tx.send(UiEvent::RequestAccepted {
                request: req_id,
                channel,
            });
            let _ = self.inner.ui_tx.send(UiEvent::RequestState {
                request: req_id,
                state: RequestState::Queued,
            });
        }

        if let Some((permit, dispatched_req)) = immediate_dispatched {
            Self::spawn_dispatched_worker(self.inner.clone(), permit, req_id, dispatched_req);
        } else {
            self.inner.queue_notify.notify_one();
        }

        Ok(RequestHandle {
            id: req_id,
            rx: done_rx,
        })
    }

    /// Неблокирующий управляющий вызов отмены (Ядро §6: `fn cancel(&self, CancelTarget)`).
    pub fn cancel(&self, target: CancelTarget) {
        Self::apply_cancel_immediately(&self.inner, target);
        let _ = self.inner.control_tx.try_send(target);
    }

    /// Обработка решения о подтверждении (Ядро §6 + Этап 5B).
    /// Если `operation` не найдена среди ожидающих и не была ранее погашена — возвращает `CoreError::ApprovalsUnavailable`
    /// (обратная совместимость с тестом `stage1b`), иначе проводит полную проверку одноразового `nonce`, `user_id` и `expires_at`.
    pub async fn decide_approval(&self, decision: ApprovalDecision) -> Result<(), CoreError> {
        self.decide_approval_with_source(decision, ApprovalChannelSource::WebOrOverlayButton)
            .await
    }

    /// Обработка решения о подтверждении с явным указанием источника канала (кнопка, Telegram-callback или голос).
    pub async fn decide_approval_with_source(
        &self,
        decision: ApprovalDecision,
        source: ApprovalChannelSource,
    ) -> Result<(), CoreError> {
        match self.inner.approval_manager.decide_with_source(decision, source) {
            Ok(_payload) => Ok(()),
            Err(CoreError::ResourceRejected(msg))
                if msg.starts_with("pending approval not found for operation") =>
            {
                Err(CoreError::ApprovalsUnavailable)
            }
            Err(err) => Err(err),
        }
    }

    /// Подписка на события `UiEvent` (Ядро §6: с потерями `Lagged` у медленного подписчика без блокировки ядра).
    pub fn subscribe(&self) -> broadcast::Receiver<UiEvent> {
        self.inner.ui_tx.subscribe()
    }

    /// Последовательный graceful shutdown по пункту 11 `1.md`.
    pub async fn shutdown(&self) -> Result<ShutdownReport, CoreError> {
        self.inner
            .accepting_submissions
            .store(false, Ordering::SeqCst);

        let mut cancelled_bg = 0usize;
        {
            let active = self
                .inner
                .active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in active.values() {
                if matches!(entry.priority, Priority::Speculative | Priority::Background) {
                    entry.cancel_token.cancel();
                    self.inner
                        .scheduler
                        .cancel(CancelTarget::Request(entry.request_id));
                    cancelled_bg += 1;
                }
            }
        }

        let mut drained_items = Vec::new();
        {
            let mut q = self
                .inner
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while let Some(item) = q.pop_next() {
                item.cancel_token.cancel();
                if matches!(item.priority, Priority::Speculative | Priority::Background) {
                    cancelled_bg += 1;
                }
                drained_items.push(item.payload);
            }
        }
        for item in drained_items {
            Self::complete_evicted_queued_item(self.inner.clone(), item);
        }

        self.inner.publishing_enabled.store(false, Ordering::SeqCst);
        self.inner.queue_notify.notify_waiters();

        {
            let active_tokens: Vec<CancellationToken> = self
                .inner
                .active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .values()
                .map(|e| e.cancel_token.clone())
                .collect();
            for token in active_tokens {
                token.cancel();
            }
        }

        let wait_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        loop {
            let empty = self
                .inner
                .active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty();
            if empty || tokio::time::Instant::now() >= wait_deadline {
                break;
            }
            tokio::select! {
                _ = self.inner.worker_done_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }

        let (marked_requests, marked_operations) =
            mark_incomplete_records_on_shutdown(&self.inner.storage).await?;

        self.inner
            .storage
            .shutdown()
            .await
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        let terminated_owned_processes = self.inner.owned_children.terminate_all_owned();

        Ok(ShutdownReport {
            admission_closed: true,
            cancelled_background_requests: cancelled_bg,
            marked_incomplete_requests: marked_requests,
            marked_incomplete_operations: marked_operations,
            terminated_owned_processes,
            writer_closed: true,
        })
    }

    fn default_priority_for_channel(channel: Channel) -> Priority {
        match channel {
            Channel::Voice => Priority::ActiveInteractive,
            Channel::Cli | Channel::WebUi | Channel::Overlay | Channel::Telegram => Priority::User,
            Channel::Scheduler => Priority::Background,
        }
    }

    fn apply_cancel_immediately(state: &Arc<CoreSharedState>, target: CancelTarget) {
        {
            let active = state
                .active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in active.values() {
                let matched = match target {
                    CancelTarget::Request(req_id) => entry.request_id == req_id,
                    CancelTarget::CurrentInteractive(user_id) => {
                        entry.user_id == user_id
                            && matches!(
                                entry.priority,
                                Priority::ActiveInteractive | Priority::User
                            )
                    }
                    CancelTarget::Operation(op_id) => entry.operations.contains(&op_id),
                };
                if matched {
                    entry.cancel_token.cancel();
                }
            }
        }

        state.scheduler.cancel(target);
        state.queue_notify.notify_waiters();
    }

    fn complete_evicted_queued_item(state: Arc<CoreSharedState>, mut item: DispatchedRequest) {
        item.ctx.cancel_token.cancel();
        let _ = item.ctx.transition_to(RequestState::Cancelled);
        let req_id = item.ctx.request_id;
        {
            let mut active = state
                .active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active.remove(&req_id);
        }
        let storage = state.storage.clone();
        tokio::spawn(async move {
            let _ = storage
                .execute_write(move |tx| {
                    update_request_state_tx(
                        tx,
                        req_id,
                        RequestState::Cancelled,
                        None,
                        Some("cancelled or evicted while queued"),
                        None,
                    )
                })
                .await;
            let _ = item.done_tx.send(RequestOutcome {
                request_id: req_id,
                final_state: RequestState::Cancelled,
                response_text: None,
                operations: Vec::new(),
                error: Some(CoreError::Cancelled),
            });
            state.worker_done_notify.notify_waiters();
        });
    }

    fn spawn_dispatched_worker(
        state_for_task: Arc<CoreSharedState>,
        permit: OwnedSemaphorePermit,
        req_id: RequestId,
        dispatched: DispatchedRequest,
    ) {
        tokio::spawn(async move {
            let _permit_guard = permit;
            let outcome = if dispatched.ctx.cancel_token.is_cancelled() {
                let mut ctx = dispatched.ctx;
                let _ = ctx.transition_to(RequestState::Cancelled);
                let _ = state_for_task
                    .storage
                    .execute_write(move |tx| {
                        update_request_state_tx(
                            tx,
                            req_id,
                            RequestState::Cancelled,
                            None,
                            Some("cancelled before execution"),
                            None,
                        )
                    })
                    .await;
                RequestOutcome {
                    request_id: req_id,
                    final_state: RequestState::Cancelled,
                    response_text: None,
                    operations: Vec::new(),
                    error: Some(CoreError::Cancelled),
                }
            } else {
                state_for_task
                    .orchestrator
                    .run_request(
                        dispatched.ctx,
                        dispatched.identity,
                        dispatched.enable_thinking,
                    )
                    .await
            };

            {
                let mut active = state_for_task
                    .active_requests
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                active.remove(&req_id);
            }
            let _ = dispatched.done_tx.send(outcome);
            state_for_task.worker_done_notify.notify_waiters();
            state_for_task.queue_notify.notify_one();
        });
    }

    async fn dispatcher_loop(state: Arc<CoreSharedState>) {
        loop {
            let permit = match state.dispatch_semaphore.clone().acquire_owned().await {
                Ok(p) => p,
                Err(_) => break,
            };

            let next_item = {
                let mut q = state
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                q.pop_next()
            };

            if let Some(queued) = next_item {
                Self::spawn_dispatched_worker(
                    state.clone(),
                    permit,
                    queued.request_id,
                    queued.payload,
                );
                continue;
            }

            drop(permit);

            if !state.accepting_submissions.load(Ordering::SeqCst) {
                break;
            }

            state.queue_notify.notified().await;
        }
    }
}