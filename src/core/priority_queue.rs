// src/core/priority_queue.rs
use std::collections::VecDeque;
use std::time::Instant;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::LimitsConfig;
use crate::core::request::{CancelTarget, OperationId, Priority, RequestId, UserId};
use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueCapacities {
    pub control: usize,
    pub active_interactive: usize,
    pub user: usize,
    pub speculative: usize,
    pub background: usize,
}

impl QueueCapacities {
    pub fn from_limits(limits: &LimitsConfig) -> Self {
        Self {
            control: limits.control_queue_capacity,
            active_interactive: limits.active_interactive_queue_capacity,
            user: limits.user_queue_capacity,
            speculative: limits.speculative_queue_capacity,
            background: limits.background_queue_capacity,
        }
    }

    pub fn capacity_for(&self, priority: Priority) -> usize {
        match priority {
            Priority::Control => self.control,
            Priority::ActiveInteractive => self.active_interactive,
            Priority::User => self.user,
            Priority::Speculative => self.speculative,
            Priority::Background => self.background,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome<T> {
    Enqueued,
    Coalesced { replaced: T },
    DiscardedOldest { discarded: T },
    DeferredRetry { retry_after_ms: u64 },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueClassMetrics {
    pub len: usize,
    pub capacity: usize,
    pub total_enqueued: u64,
    pub total_dequeued: u64,
    pub total_cancelled_purged: u64,
    pub total_rejected_or_deferred: u64,
    pub total_coalesced_or_discarded: u64,
    pub max_wait_ms: u64,
    pub last_wait_ms: u64,
}

#[derive(Debug, Clone)]
pub struct QueuedItem<T> {
    pub request_id: RequestId,
    pub user_id: UserId,
    pub operation_id: Option<OperationId>,
    pub priority: Priority,
    pub coalesce_key: Option<String>,
    pub enqueued_at: Instant,
    pub cancel_token: CancellationToken,
    pub payload: T,
}

struct SubQueue<T> {
    items: VecDeque<QueuedItem<T>>,
    metrics: QueueClassMetrics,
}

impl<T> SubQueue<T> {
    fn new(capacity: usize) -> Self {
        Self {
            items: VecDeque::with_capacity(capacity),
            metrics: QueueClassMetrics {
                capacity,
                ..Default::default()
            },
        }
    }

    fn sync_len(&mut self) {
        self.metrics.len = self.items.len();
    }

    fn purge_cancelled(&mut self) -> usize {
        let before = self.items.len();
        self.items.retain(|item| !item.cancel_token.is_cancelled());
        let removed = before.saturating_sub(self.items.len());
        self.metrics.total_cancelled_purged = self
            .metrics
            .total_cancelled_purged
            .saturating_add(removed as u64);
        self.sync_len();
        removed
    }

    fn pop_valid(&mut self) -> Option<QueuedItem<T>> {
        while let Some(front) = self.items.pop_front() {
            if front.cancel_token.is_cancelled() {
                self.metrics.total_cancelled_purged =
                    self.metrics.total_cancelled_purged.saturating_add(1);
                continue;
            }
            let wait_ms = front.enqueued_at.elapsed().as_millis() as u64;
            self.metrics.total_dequeued = self.metrics.total_dequeued.saturating_add(1);
            self.metrics.last_wait_ms = wait_ms;
            if wait_ms > self.metrics.max_wait_ms {
                self.metrics.max_wait_ms = wait_ms;
            }
            self.sync_len();
            return Some(front);
        }
        self.sync_len();
        None
    }
}

/// Пятиклассовая приоритетная очередь с aging/fairness и мгновенной отменой.
///
/// Гарантии (п. 3 этапа 1):
/// - `Control` и `ActiveInteractive` всегда обслуживаются без задержки;
///   формальное равенство (aging) никогда не ставит `Background` впереди `ActiveInteractive`.
/// - При непрерывном потоке обычных запросов `User` после `aging_promote_after_streak`
///   подряд выданных элементов `User`/`Speculative` один непустой шаг `Background` (Wiki)
///   получает квоту продвижения, чтобы Wiki не голодала бесконечно.
/// - Пользовательские запросы (`ActiveInteractive`, `User`) никогда не теряются молча:
///   при переполнении возвращается `Err(CoreError::QueueOverloaded)`.
/// - Спекулятивные (`Speculative`) поддерживают coalescing по ключу или вытеснение самого старого.
/// - Фоновые (`Background`) при переполнении получают `Ok(EnqueueOutcome::DeferredRetry)`.
pub struct PrioritySchedulerQueue<T> {
    control: SubQueue<T>,
    active_interactive: SubQueue<T>,
    user: SubQueue<T>,
    speculative: SubQueue<T>,
    background: SubQueue<T>,
    aging_promote_after_streak: u32,
    non_bg_streak: u32,
    default_bg_retry_ms: u64,
}

impl<T> PrioritySchedulerQueue<T> {
    pub fn new(capacities: QueueCapacities, aging_promote_after_streak: u32) -> Self {
        Self {
            control: SubQueue::new(capacities.control.max(1)),
            active_interactive: SubQueue::new(capacities.active_interactive.max(1)),
            user: SubQueue::new(capacities.user.max(1)),
            speculative: SubQueue::new(capacities.speculative.max(1)),
            background: SubQueue::new(capacities.background.max(1)),
            aging_promote_after_streak: aging_promote_after_streak.max(1),
            non_bg_streak: 0,
            default_bg_retry_ms: 1500,
        }
    }

    pub fn from_limits(limits: &LimitsConfig) -> Self {
        Self::new(
            QueueCapacities::from_limits(limits),
            limits.aging_promote_after_streak,
        )
    }

    fn subqueue_mut(&mut self, priority: Priority) -> &mut SubQueue<T> {
        match priority {
            Priority::Control => &mut self.control,
            Priority::ActiveInteractive => &mut self.active_interactive,
            Priority::User => &mut self.user,
            Priority::Speculative => &mut self.speculative,
            Priority::Background => &mut self.background,
        }
    }

    fn subqueue(&self, priority: Priority) -> &SubQueue<T> {
        match priority {
            Priority::Control => &self.control,
            Priority::ActiveInteractive => &self.active_interactive,
            Priority::User => &self.user,
            Priority::Speculative => &self.speculative,
            Priority::Background => &self.background,
        }
    }

    pub fn enqueue(
        &mut self,
        request_id: RequestId,
        user_id: UserId,
        operation_id: Option<OperationId>,
        priority: Priority,
        coalesce_key: Option<String>,
        cancel_token: CancellationToken,
        payload: T,
    ) -> Result<EnqueueOutcome<T>, CoreError> {
        if cancel_token.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let sq = self.subqueue_mut(priority);
        sq.purge_cancelled();

        let item = QueuedItem {
            request_id,
            user_id,
            operation_id,
            priority,
            coalesce_key,
            enqueued_at: Instant::now(),
            cancel_token,
            payload,
        };

        match priority {
            Priority::Speculative => {
                // Coalescing по ключу, если такой элемент уже ждёт в очереди:
                if let Some(ref key) = item.coalesce_key {
                    if let Some(existing_slot) = sq
                        .items
                        .iter_mut()
                        .find(|existing| existing.coalesce_key.as_deref() == Some(key.as_str()))
                    {
                        existing_slot.cancel_token.cancel();
                        let old = std::mem::replace(existing_slot, item);
                        sq.metrics.total_enqueued = sq.metrics.total_enqueued.saturating_add(1);
                        sq.metrics.total_coalesced_or_discarded =
                            sq.metrics.total_coalesced_or_discarded.saturating_add(1);
                        sq.sync_len();
                        return Ok(EnqueueOutcome::Coalesced {
                            replaced: old.payload,
                        });
                    }
                }

                // Если очередь Speculative полна — вытесняем самый старый спекулятивный запрос:
                if sq.items.len() >= sq.metrics.capacity {
                    if let Some(oldest) = sq.items.pop_front() {
                        oldest.cancel_token.cancel();
                        sq.items.push_back(item);
                        sq.metrics.total_enqueued = sq.metrics.total_enqueued.saturating_add(1);
                        sq.metrics.total_coalesced_or_discarded =
                            sq.metrics.total_coalesced_or_discarded.saturating_add(1);
                        sq.sync_len();
                        return Ok(EnqueueOutcome::DiscardedOldest {
                            discarded: oldest.payload,
                        });
                    }
                }

                sq.items.push_back(item);
                sq.metrics.total_enqueued = sq.metrics.total_enqueued.saturating_add(1);
                sq.sync_len();
                Ok(EnqueueOutcome::Enqueued)
            }
            Priority::Background => {
                // Для фона при заполнении — явный сигнал отложенного повтора (без блокировки и без паники):
                if sq.items.len() >= sq.metrics.capacity {
                    sq.metrics.total_rejected_or_deferred =
                        sq.metrics.total_rejected_or_deferred.saturating_add(1);
                    sq.sync_len();
                    return Ok(EnqueueOutcome::DeferredRetry {
                        retry_after_ms: self.default_bg_retry_ms,
                    });
                }
                sq.items.push_back(item);
                sq.metrics.total_enqueued = sq.metrics.total_enqueued.saturating_add(1);
                sq.sync_len();
                Ok(EnqueueOutcome::Enqueued)
            }
            Priority::Control | Priority::ActiveInteractive | Priority::User => {
                // Для управляющих и пользовательских запросов молчаливая потеря запрещена:
                if sq.items.len() >= sq.metrics.capacity {
                    sq.metrics.total_rejected_or_deferred =
                        sq.metrics.total_rejected_or_deferred.saturating_add(1);
                    sq.sync_len();
                    return Err(CoreError::QueueOverloaded {
                        priority: priority.as_str().to_string(),
                        capacity: sq.metrics.capacity,
                    });
                }
                sq.items.push_back(item);
                sq.metrics.total_enqueued = sq.metrics.total_enqueued.saturating_add(1);
                sq.sync_len();
                Ok(EnqueueOutcome::Enqueued)
            }
        }
    }

    /// Неблокирующая отмена элементов в очередях по `CancelTarget`.
    /// Активирует их `CancellationToken` и сразу удаляет из очередей.
    pub fn cancel(&mut self, target: CancelTarget) -> usize {
        let mut total_cancelled = 0usize;
        let queues = [
            &mut self.control,
            &mut self.active_interactive,
            &mut self.user,
            &mut self.speculative,
            &mut self.background,
        ];

        for sq in queues {
            let before = sq.items.len();
            sq.items.retain(|item| {
                let matched = match target {
                    CancelTarget::Request(req_id) => item.request_id == req_id,
                    CancelTarget::CurrentInteractive(uid) => {
                        item.user_id == uid
                            && matches!(
                                item.priority,
                                Priority::ActiveInteractive | Priority::User | Priority::Speculative
                            )
                    }
                    CancelTarget::Operation(op_id) => item.operation_id == Some(op_id),
                };
                if matched {
                    item.cancel_token.cancel();
                }
                !matched && !item.cancel_token.is_cancelled()
            });
            let removed = before.saturating_sub(sq.items.len());
            sq.metrics.total_cancelled_purged = sq
                .metrics
                .total_cancelled_purged
                .saturating_add(removed as u64);
            sq.sync_len();
            total_cancelled = total_cancelled.saturating_add(removed);
        }

        total_cancelled
    }

    pub fn purge_cancelled(&mut self) -> usize {
        self.control.purge_cancelled()
            + self.active_interactive.purge_cancelled()
            + self.user.purge_cancelled()
            + self.speculative.purge_cancelled()
            + self.background.purge_cancelled()
    }

    /// Выбирает следующий элемент с учётом:
    /// 1) безусловного приоритета `Control` и `ActiveInteractive` (не страдают от aging);
    /// 2) защиты `Background` от бесконечного голодания при длинной серии `User`/`Speculative`.
    pub fn pop_next(&mut self) -> Option<QueuedItem<T>> {
        // 1. Control всегда первый
        if let Some(item) = self.control.pop_valid() {
            return Some(item);
        }

        // 2. ActiveInteractive никогда не уступает фону ради формального равенства
        if let Some(item) = self.active_interactive.pop_valid() {
            self.non_bg_streak = self.non_bg_streak.saturating_add(1);
            return Some(item);
        }

        // 3. Проверка aging: если нет ActiveInteractive, а серия обычных User/Speculative
        // достигла порога и в Background есть живые элементы — пропускаем один шаг Background
        self.background.purge_cancelled();
        if self.non_bg_streak >= self.aging_promote_after_streak
            && !self.background.items.is_empty()
        {
            if let Some(bg_item) = self.background.pop_valid() {
                self.non_bg_streak = 0;
                return Some(bg_item);
            }
        }

        // 4. Обычные пользовательские запросы
        if let Some(item) = self.user.pop_valid() {
            self.non_bg_streak = self.non_bg_streak.saturating_add(1);
            return Some(item);
        }

        // 5. Спекулятивная подготовка
        if let Some(item) = self.speculative.pop_valid() {
            self.non_bg_streak = self.non_bg_streak.saturating_add(1);
            return Some(item);
        }

        // 6. Фоновые задачи Wiki / обслуживания
        if let Some(item) = self.background.pop_valid() {
            self.non_bg_streak = 0;
            return Some(item);
        }

        None
    }

    /// Проверяет, есть ли ожидающие интерактивные или пользовательские запросы
    /// (используется планировщиком LLM перед каждым шагом Wiki).
    pub fn has_pending_user_work(&mut self) -> bool {
        self.active_interactive.purge_cancelled();
        self.user.purge_cancelled();
        !self.active_interactive.items.is_empty() || !self.user.items.is_empty()
    }

    pub fn metrics(&self, priority: Priority) -> QueueClassMetrics {
        self.subqueue(priority).metrics.clone()
    }

    pub fn total_len(&self) -> usize {
        self.control.items.len()
            + self.active_interactive.items.len()
            + self.user.items.len()
            + self.speculative.items.len()
            + self.background.items.len()
    }
}