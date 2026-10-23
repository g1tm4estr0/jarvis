<!-- docs/api_notes/sysinfo.md -->
# sysinfo 0.33.1 — проверенные сигнатуры (Этап 0)

В `sysinfo 0.33` обновление одного процесса выполняется через `ProcessesToUpdate::Some(&[Pid])`:

```rust
use sysinfo::{Pid, ProcessesToUpdate, System};

impl Pid {
    pub fn from_u32(pid: u32) -> Self;
}

impl System {
    pub fn new() -> Self;
    pub fn refresh_processes(
        &mut self,
        processes_to_update: ProcessesToUpdate<'_>,
        remove_dead_processes: bool,
    ) -> usize;
    pub fn process(&self, pid: Pid) -> Option<&Process>;
}

impl Process {
    /// Возвращает RSS памяти процесса в байтах.
    pub fn memory(&self) -> u64;
}

```markdown
<!-- docs/api_notes/nvml-wrapper.md -->
# nvml-wrapper 0.10.0 — проверенные сигнатуры (Этап 0)

```rust
use nvml_wrapper::Nvml;

impl Nvml {
    pub fn init() -> Result<Self, NvmlError>;
    pub fn device_by_index(&self, index: u32) -> Result<Device<'_>, NvmlError>;
}

impl<'nvml> Device<'nvml> {
    pub fn memory_info(&self) -> Result<MemoryInfo, NvmlError>;
}

pub struct MemoryInfo {
    pub free: u64,
    pub total: u64,
    pub used: u64,
}