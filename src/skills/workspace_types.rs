// src/skills/workspace_types.rs
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::security::policy::Capability;

/// Раздельные файловые и кодовые операции внутри рабочего корня (п. 1 `11.md`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FileCapabilityKind {
    Read,
    List,
    Create,
    Modify,
    Delete,
    Execute,
}

impl FileCapabilityKind {
    pub fn to_security_capability(self) -> Capability {
        match self {
            FileCapabilityKind::Read => Capability::FsRead,
            FileCapabilityKind::List => Capability::FsList,
            FileCapabilityKind::Create => Capability::FsCreate,
            FileCapabilityKind::Modify => Capability::FsModify,
            FileCapabilityKind::Delete => Capability::FsDelete,
            FileCapabilityKind::Execute => Capability::CodeExecute,
        }
    }
}

/// Описание явно разрешённого рабочего каталога (root) (п. 1, 2 `11.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AllowedRootSpec {
    pub root_id: String,
    pub path: PathBuf,
    pub allowed_ops: BTreeSet<FileCapabilityKind>,
    /// Если `true`, даже чтение (`FsRead`) из этого корня требует явного подтверждения владельца (п. 1 `11.md`).
    #[serde(default)]
    pub sensitive_read: bool,
    #[serde(default = "default_max_file_bytes")]
    pub max_file_bytes: usize,
}

fn default_max_file_bytes() -> usize {
    2 * 1024 * 1024
}

/// Политика создания резервной копии перед модификацией файла (п. 3 `11.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackupPolicy {
    #[default]
    RequiredBeforeModify,
    SkipBackupLowValueTemp,
}

/// Политика удаления файлов: карантин с явным сроком хранения (п. 3 `11.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuarantinePolicyConfig {
    pub quarantine_dir: PathBuf,
    pub retention_days: u32,
    pub allow_permanent_purge_after_retention: bool,
}

impl Default for QuarantinePolicyConfig {
    fn default() -> Self {
        Self {
            quarantine_dir: PathBuf::from("data/quarantine"),
            retention_days: 14,
            allow_permanent_purge_after_retention: false,
        }
    }
}

/// Классификация типа файла перед изменением (п. 3 `11.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileContentKind {
    Utf8Text,
    EmptyNewFile,
    BinaryRejected,
}

/// Подготовленное изменение одного файла с привязкой к `base_sha256` и `diff_sha256` (п. 3 `11.md`, N10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SingleFilePatchProposal {
    pub root_id: String,
    pub relative_path: String,
    pub display_path: String,
    pub file_exists: bool,
    pub base_sha256: String,
    pub base_size_bytes: u64,
    pub proposed_size_bytes: u64,
    pub content_kind: FileContentKind,
    pub unified_diff: String,
    pub diff_sha256: String,
    pub proposed_new_content: String,
    pub backup_policy: BackupPolicy,
}

/// План многофайлового патча с явным протоколом восстановления из бэкапа (п. 3 `11.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MultiFilePatchProposal {
    pub proposal_id: String,
    pub files: Vec<SingleFilePatchProposal>,
    pub combined_base_hash: String,
    pub combined_diff_hash: String,
}

/// Запись о файле, помещённом в карантин при удалении (п. 3 `11.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QuarantineEntryManifest {
    pub entry_id: String,
    pub root_id: String,
    pub original_relative_path: String,
    pub original_display_path: String,
    pub quarantined_file_path: String,
    pub content_sha256: String,
    pub size_bytes: u64,
    pub deleted_at_utc: String,
    pub purge_eligible_after_utc: String,
    pub permanent_delete_policy: String,
}

/// Статус бэкенда символов для `code.symbols` (п. 4 `11.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SymbolBackendKind {
    LexicalRustAndCommonParser,
    Unavailable,
}

/// Преднастроенный профиль запуска тестов (п. 4 `11.md` — никаких произвольных команд из текста LLM).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestProfileSpec {
    pub profile_id: String,
    pub description: String,
    pub root_id: String,
    pub relative_workdir: String,
    pub executable: PathBuf,
    pub fixed_args: Vec<String>,
    /// Разрешённые флаги/префиксы фильтра теста (без символов оболочки `;`, `&`, `|`, `>`, `<`, `` ` ``).
    #[serde(default)]
    pub allow_test_name_filter: bool,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    #[serde(default)]
    pub static_env: BTreeMap<String, String>,
}

/// Режим изоляции запуска процессов (п. 5 `11.md`, ADR-0005).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SandboxExecutionMode {
    /// Windows Job Object + Restricted Token + изолированный TEMP + очищенный env без сети.
    StrictWindowsJobAndRestrictedToken,
    /// Только Job Object (лимиты CPU/RAM/time/process count) без токен-песочницы ФС/сети;
    /// НЕ объявляется изолированным и требует отдельного явного флага владельца и предупреждения в approval.
    ResourceBoundedUnsandboxedWithExplicitOwnerGrant,
    /// Опасное исполнение выключено по умолчанию при отсутствии подтверждённой песочницы.
    #[default]
    Disabled,
}

/// Лимиты песочницы/Job Object для запуска тест-профилей (п. 5 `11.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxLimitsConfig {
    pub mode: SandboxExecutionMode,
    /// Явное разрешение владельца на запуск в режиме `ResourceBoundedUnsandboxedWithExplicitOwnerGrant`.
    #[serde(default)]
    pub allow_unsandboxed_test_execution: bool,
    pub max_wall_time_ms: u64,
    pub max_cpu_rate_percent: u32,
    pub max_process_memory_mb: usize,
    pub max_job_memory_mb: usize,
    pub max_active_processes: u32,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
    pub sandbox_temp_dir: PathBuf,
}

impl Default for SandboxLimitsConfig {
    fn default() -> Self {
        Self {
            mode: SandboxExecutionMode::StrictWindowsJobAndRestrictedToken,
            allow_unsandboxed_test_execution: false,
            max_wall_time_ms: 30_000,
            max_cpu_rate_percent: 50,
            max_process_memory_mb: 512,
            max_job_memory_mb: 1024,
            max_active_processes: 8,
            max_stdout_bytes: 64 * 1024,
            max_stderr_bytes: 64 * 1024,
            sandbox_temp_dir: PathBuf::from("data/sandbox_tmp"),
        }
    }
}

/// Конфигурация файловых и кодовых навыков Этапа 11.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSkillsConfig {
    #[serde(default)]
    pub roots: Vec<AllowedRootSpec>,
    #[serde(default = "default_backup_dir")]
    pub backup_dir: PathBuf,
    #[serde(default)]
    pub quarantine: QuarantinePolicyConfig,
    #[serde(default = "default_tree_max_depth")]
    pub tree_max_depth: usize,
    #[serde(default = "default_tree_max_entries")]
    pub tree_max_entries: usize,
    #[serde(default = "default_search_max_matches")]
    pub search_max_matches: usize,
    #[serde(default)]
    pub sandbox: SandboxLimitsConfig,
    #[serde(default)]
    pub test_profiles: Vec<TestProfileSpec>,
}

fn default_backup_dir() -> PathBuf {
    PathBuf::from("data/backups/fs")
}
fn default_tree_max_depth() -> usize {
    6
}
fn default_tree_max_entries() -> usize {
    400
}
fn default_search_max_matches() -> usize {
    100
}

impl Default for WorkspaceSkillsConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            backup_dir: default_backup_dir(),
            quarantine: QuarantinePolicyConfig::default(),
            tree_max_depth: default_tree_max_depth(),
            tree_max_entries: default_tree_max_entries(),
            search_max_matches: default_search_max_matches(),
            sandbox: SandboxLimitsConfig::default(),
            test_profiles: Vec::new(),
        }
    }
}

impl WorkspaceSkillsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.backup_dir.as_os_str().is_empty() {
            return Err("workspace.backup_dir must not be empty".to_string());
        }
        if self.quarantine.quarantine_dir.as_os_str().is_empty()
            || self.quarantine.retention_days == 0
        {
            return Err(
                "workspace.quarantine.quarantine_dir and retention_days must be valid".to_string(),
            );
        }
        if self.tree_max_depth == 0 || self.tree_max_entries == 0 || self.search_max_matches == 0 {
            return Err(
                "workspace tree_max_depth, tree_max_entries, and search_max_matches must be > 0"
                    .to_string(),
            );
        }
        if self.sandbox.max_wall_time_ms == 0
            || !(1..=100).contains(&self.sandbox.max_cpu_rate_percent)
            || self.sandbox.max_process_memory_mb == 0
            || self.sandbox.max_job_memory_mb == 0
            || self.sandbox.max_active_processes == 0
            || self.sandbox.max_stdout_bytes == 0
            || self.sandbox.max_stderr_bytes == 0
        {
            return Err("workspace.sandbox limits must all be > 0 and cpu_rate in 1..=100".to_string());
        }
        let mut seen_roots = BTreeSet::new();
        for root in &self.roots {
            if root.root_id.trim().is_empty() || !seen_roots.insert(root.root_id.clone()) {
                return Err(format!(
                    "workspace.roots contains empty or duplicate root_id '{}'",
                    root.root_id
                ));
            }
            if root.path.as_os_str().is_empty() || root.max_file_bytes == 0 {
                return Err(format!(
                    "workspace root '{}' must have non-empty path and max_file_bytes > 0",
                    root.root_id
                ));
            }
        }
        Ok(())
    }
}

/// Отчёт о выполнении процесса в песочнице / Job Object (п. 5 `11.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxExecutionReport {
    pub profile_id: String,
    pub effective_mode: SandboxExecutionMode,
    /// Честный индикатор: `true` ТОЛЬКО если реально применена песочница (`StrictWindowsJobAndRestrictedToken`).
    pub is_sandboxed: bool,
    pub job_object_enforced: bool,
    pub restricted_token_enforced: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub killed_by_job_limit: bool,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum WorkspaceSkillError {
    #[error("unknown allowed root '{root_id}'")]
    UnknownRoot { root_id: String },
    #[error("capability '{capability:?}' is not permitted on root '{root_id}'")]
    CapabilityNotAllowedOnRoot {
        root_id: String,
        capability: FileCapabilityKind,
    },
    #[error("path violation on '{path}': {reason}")]
    PathViolation { path: String, reason: String },
    #[error("reparse point or symlink blocked at '{path}'")]
    ReparsePointBlocked { path: String },
    #[error("TOCTOU file identity or base content changed on '{path}': {reason}")]
    ToctouOrBaseMismatch { path: String, reason: String },
    #[error("file '{path}' size {size_bytes} exceeds limit {max_bytes}")]
    FileTooLarge {
        path: String,
        size_bytes: u64,
        max_bytes: usize,
    },
    #[error("binary file rejected for text operation: '{path}'")]
    BinaryFileRejected { path: String },
    #[error("multi-file patch failed on '{failed_path}' ({reason}); rollback_complete={rollback_complete}")]
    MultiFilePatchFailed {
        failed_path: String,
        reason: String,
        rollback_complete: bool,
        applied_before_failure: Vec<String>,
    },
    #[error("sandbox execution denied: {reason}")]
    SandboxDenied { reason: String },
    #[error("I/O error on '{path}': {reason}")]
    Io { path: String, reason: String },
}

/// Контракт исполнителя изолированных процессов (п. 5 `11.md`).
pub trait ProcessSandboxRunner: Send + Sync {
    fn execute_profile<'a>(
        &'a self,
        profile: &'a TestProfileSpec,
        resolved_workdir: PathBuf,
        extra_filter_arg: Option<String>,
        limits: &'a SandboxLimitsConfig,
        cancel_token: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxExecutionReport, WorkspaceSkillError>> + Send + 'a>>;
}