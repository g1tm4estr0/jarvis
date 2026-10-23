// src/core/cpu_pool.rs
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::CpuPoolConfig;
use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuTaskClass {
    Short,
    Heavy,
}

impl CpuTaskClass {
    pub fn as_str(self) -> &'static str {
        match self {
            CpuTaskClass::Short => "short",
            CpuTaskClass::Heavy => "heavy",
        }
    }
}

type BoxedCpuJob = Box<dyn FnOnce() + Send + 'static>;

struct WorkerLane {
    tx: mpsc::Sender<BoxedCpuJob>,
    active_workers: Arc<AtomicUsize>,
    queued_tasks: Arc<AtomicUsize>,
    capacity: usize,
}

impl WorkerLane {
    fn spawn_lane(name_prefix: &str, workers: usize, queue_capacity: usize) -> Result<Self, CoreError> {
        let workers = workers.max(1);
        let queue_capacity = queue_capacity.max(1);
        let (tx, rx) = mpsc::channel::<BoxedCpuJob>(queue_capacity);
        let shared_rx = Arc::new(std::sync::Mutex::new(rx));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let queued_tasks = Arc::new(AtomicUsize::new(0));

        for idx in 0..workers {
            let rx_clone = Arc::clone(&shared_rx);
            let active_clone = Arc::clone(&active_workers);
            let thread_name = format!("jarvis-cpu-{name_prefix}-{idx}");

            std::thread::Builder::new()
                .name(thread_name)
                .spawn(move || loop {
                    let next_job = {
                        let mut guard = match rx_clone.lock() {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        guard.blocking_recv()
                    };

                    match next_job {
                        Some(job) => {
                            active_clone.fetch_add(1, Ordering::SeqCst);
                            job();
                            active_clone.fetch_sub(1, Ordering::SeqCst);
                        }
                        None => break,
                    }
                })
                .map_err(|e| {
                    CoreError::CpuPool(format!("failed to spawn CPU worker thread: {e}"))
                })?;
        }

        Ok(Self {
            tx,
            active_workers,
            queued_tasks,
            capacity: queue_capacity,
        })
    }
}

/// Ограниченный пул CPU-потоков (п. 5 этапа 1) с двумя изолированными линиями:
/// - `Short` — быстрые задачи (нормализация, лёгкий парсинг, стемминг запроса);
/// - `Heavy` — тяжёлая индексация, разбор HTML или блокирующий CPU inference.
///
/// Очереди обоих классов строго ограничены (`try_send` без неограниченного роста).
#[derive(Clone)]
pub struct CpuPool {
    short_lane: Arc<WorkerLane>,
    heavy_lane: Arc<WorkerLane>,
}

impl CpuPool {
    pub fn new(cfg: CpuPoolConfig) -> Result<Self, CoreError> {
        let short_lane = Arc::new(WorkerLane::spawn_lane(
            "short",
            cfg.short_workers,
            cfg.short_queue_capacity,
        )?);
        let heavy_lane = Arc::new(WorkerLane::spawn_lane(
            "heavy",
            cfg.heavy_workers,
            cfg.heavy_queue_capacity,
        )?);

        Ok(Self {
            short_lane,
            heavy_lane,
        })
    }

    fn lane(&self, class: CpuTaskClass) -> &Arc<WorkerLane> {
        match class {
            CpuTaskClass::Short => &self.short_lane,
            CpuTaskClass::Heavy => &self.heavy_lane,
        }
    }

    pub fn active_workers(&self, class: CpuTaskClass) -> usize {
        self.lane(class).active_workers.load(Ordering::SeqCst)
    }

    pub fn queued_tasks(&self, class: CpuTaskClass) -> usize {
        self.lane(class).queued_tasks.load(Ordering::SeqCst)
    }

    /// Выполняет задачу с кооперативной отменой:
    /// функция `work` получает `CancellationToken` и проверяет его между порциями работы.
    /// Если токен сработал ещё в очереди — задача пропускается без запуска `work`.
    pub async fn run_cooperative<F, R>(
        &self,
        class: CpuTaskClass,
        cancel: CancellationToken,
        work: F,
    ) -> Result<R, CoreError>
    where
        F: FnOnce(CancellationToken) -> Result<R, CoreError> + Send + 'static,
        R: Send + 'static,
    {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let lane = self.lane(class);
        let (done_tx, done_rx) = oneshot::channel::<Result<R, CoreError>>();
        let worker_cancel = cancel.clone();
        let queued_counter = Arc::clone(&lane.queued_tasks);

        queued_counter.fetch_add(1, Ordering::SeqCst);

        let job: BoxedCpuJob = Box::new(move || {
            queued_counter.fetch_sub(1, Ordering::SeqCst);
            if worker_cancel.is_cancelled() {
                let _ = done_tx.send(Err(CoreError::Cancelled));
                return;
            }
            let res = work(worker_cancel.clone());
            if worker_cancel.is_cancelled() {
                let _ = done_tx.send(Err(CoreError::Cancelled));
            } else {
                let _ = done_tx.send(res);
            }
        });

        if let Err(err) = lane.tx.try_send(job) {
            lane.queued_tasks.fetch_sub(1, Ordering::SeqCst);
            return match err {
                mpsc::error::TrySendError::Full(_) => Err(CoreError::QueueOverloaded {
                    priority: format!("cpu_{}", class.as_str()),
                    capacity: lane.capacity,
                }),
                mpsc::error::TrySendError::Closed(_) => {
                    Err(CoreError::CpuPool("CPU worker lane closed".to_string()))
                }
            };
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                debug!(class = class.as_str(), "cooperative CPU task cancelled by caller");
                Err(CoreError::Cancelled)
            }
            res = done_rx => {
                res.map_err(|_| CoreError::CpuPool("CPU worker dropped completion channel".to_string()))?
            }
        }
    }

    /// Выполняет непрерываемый блокирующий native inference или FFI-вызов (п. 5 этапа 1):
    /// - Если отмена произошла до старта на worker-потоке — вызов не стартует.
    /// - Если отмена произошла во время выполнения `work()`:
    ///   вызывающий немедленно получает `Err(CoreError::Cancelled)` и запоздалый результат
    ///   НЕ публикуется (инвариант N5), но сам worker-поток честно остаётся занятым
    ///   (`active_workers > 0`) до фактического завершения нативного вызова.
    pub async fn run_uninterruptible_native<F, R>(
        &self,
        class: CpuTaskClass,
        cancel: CancellationToken,
        work: F,
    ) -> Result<R, CoreError>
    where
        F: FnOnce() -> Result<R, CoreError> + Send + 'static,
        R: Send + 'static,
    {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let lane = self.lane(class);
        let (done_tx, done_rx) = oneshot::channel::<Result<R, CoreError>>();
        let worker_cancel = cancel.clone();
        let queued_counter = Arc::clone(&lane.queued_tasks);
        let class_name = class.as_str();

        queued_counter.fetch_add(1, Ordering::SeqCst);

        let job: BoxedCpuJob = Box::new(move || {
            queued_counter.fetch_sub(1, Ordering::SeqCst);
            if worker_cancel.is_cancelled() {
                let _ = done_tx.send(Err(CoreError::Cancelled));
                return;
            }
            let res = work();
            if worker_cancel.is_cancelled() {
                warn!(
                    class = class_name,
                    "uninterruptible native CPU task finished after cancellation; suppressing late result"
                );
                let _ = done_tx.send(Err(CoreError::Cancelled));
            } else {
                let _ = done_tx.send(res);
            }
        });

        if let Err(err) = lane.tx.try_send(job) {
            lane.queued_tasks.fetch_sub(1, Ordering::SeqCst);
            return match err {
                mpsc::error::TrySendError::Full(_) => Err(CoreError::QueueOverloaded {
                    priority: format!("cpu_{}", class.as_str()),
                    capacity: lane.capacity,
                }),
                mpsc::error::TrySendError::Closed(_) => {
                    Err(CoreError::CpuPool("CPU worker lane closed".to_string()))
                }
            };
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                debug!(
                    class = class.as_str(),
                    "caller cancelled uninterruptible native CPU task; worker remains occupied until native return"
                );
                Err(CoreError::Cancelled)
            }
            res = done_rx => {
                res.map_err(|_| CoreError::CpuPool("CPU worker dropped completion channel".to_string()))?
            }
        }
    }
}