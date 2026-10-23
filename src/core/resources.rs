// src/core/resources.rs
use serde::{Deserialize, Serialize};
use sysinfo::System;

use crate::core::request::Priority;
use crate::error::CoreError;
use crate::telemetry::metrics::sample_current_process_rss_bytes;

/// Целевые пороги памяти из §4 Ядра:
/// - свободной системной RAM >= 2 ГБ (при перегрузке фоновые и спекулятивные задачи отклоняются);
/// - RSS процесса jarvis.exe <= 2.5 ГБ.
pub const DEFAULT_MIN_AVAILABLE_SYSTEM_RAM_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_PROCESS_RSS_BYTES: u64 = 2560 * 1024 * 1024; // 2.5 GiB

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub min_available_system_ram_bytes: u64,
    pub max_process_rss_bytes: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            min_available_system_ram_bytes: DEFAULT_MIN_AVAILABLE_SYSTEM_RAM_BYTES,
            max_process_rss_bytes: DEFAULT_MAX_PROCESS_RSS_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub available_system_ram_bytes: Option<u64>,
    pub process_rss_bytes: Option<u64>,
}

impl ResourceSnapshot {
    pub fn sample_current() -> Self {
        let mut sys = System::new();
        sys.refresh_memory();
        let avail = sys.available_memory();
        Self {
            available_system_ram_bytes: if avail > 0 { Some(avail) } else { None },
            process_rss_bytes: sample_current_process_rss_bytes(),
        }
    }
}

/// Контроль допуска задач по RAM/ресурсам:
/// - `Control` и `ActiveInteractive` допускаются всегда (чтобы не блокировать «стоп» и прямой диалог);
/// - `Speculative` и `Background` отклоняются первыми при нехватке свободной RAM или превышении RSS-бюджета.
#[derive(Debug, Clone)]
pub struct ResourceGovernor {
    limits: ResourceLimits,
}

impl ResourceGovernor {
    pub fn new(limits: ResourceLimits) -> Self {
        Self { limits }
    }

    pub fn limits(&self) -> ResourceLimits {
        self.limits
    }

    pub fn check_admission_with_snapshot(
        &self,
        priority: Priority,
        snapshot: ResourceSnapshot,
    ) -> Result<(), CoreError> {
        if matches!(priority, Priority::Control | Priority::ActiveInteractive) {
            return Ok(());
        }

        if let Some(rss) = snapshot.process_rss_bytes {
            if rss > self.limits.max_process_rss_bytes
                && matches!(priority, Priority::Speculative | Priority::Background)
            {
                return Err(CoreError::ResourceRejected(format!(
                    "process RSS ({rss} bytes) exceeds budget ({} bytes) for {priority:?}",
                    self.limits.max_process_rss_bytes
                )));
            }
        }

        if let Some(avail) = snapshot.available_system_ram_bytes {
            if avail < self.limits.min_available_system_ram_bytes
                && matches!(priority, Priority::Speculative | Priority::Background)
            {
                return Err(CoreError::ResourceRejected(format!(
                    "available system RAM ({avail} bytes) is below minimum ({} bytes) for {priority:?}",
                    self.limits.min_available_system_ram_bytes
                )));
            }
        }

        Ok(())
    }

    pub fn check_admission(&self, priority: Priority) -> Result<(), CoreError> {
        let snap = ResourceSnapshot::sample_current();
        self.check_admission_with_snapshot(priority, snap)
    }
}

impl Default for ResourceGovernor {
    fn default() -> Self {
        Self::new(ResourceLimits::default())
    }
}