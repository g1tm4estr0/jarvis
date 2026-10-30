// src/jobs/types.rs
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

use crate::core::request::{Channel, JobId, OperationId, UserId};
use crate::error::StorageError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobRunId(pub Uuid);

impl JobRunId {
    pub fn new_v7() -> Self {
        Self(Uuid::now_v7())
    }

    pub fn parse_str(s: &str) -> Result<Self, uuid::Error> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

impl fmt::Display for JobRunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for JobRunId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct JobsConfig {
    pub default_timezone: String,
    pub tick_interval_ms: u64,
    pub lease_ttl_secs: u64,
    pub clock_jump_threshold_secs: i64,
    pub max_catchup_runs_limit: u32,
    pub max_active_jobs_per_user: usize,
}

impl Default for JobsConfig {
    fn default() -> Self {
        Self {
            default_timezone: "Europe/Moscow".to_string(),
            tick_interval_ms: 1_000,
            lease_ttl_secs: 60,
            clock_jump_threshold_secs: 5,
            max_catchup_runs_limit: 10,
            max_active_jobs_per_user: 256,
        }
    }
}

impl JobsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.default_timezone.trim().is_empty() {
            return Err("jobs.default_timezone must not be empty".to_string());
        }
        if jiff::tz::TimeZone::get(self.default_timezone.trim()).is_err() {
            return Err(format!(
                "jobs.default_timezone '{}' is not a valid IANA timezone",
                self.default_timezone
            ));
        }
        if self.tick_interval_ms == 0 {
            return Err("jobs.tick_interval_ms must be > 0".to_string());
        }
        if self.lease_ttl_secs < 5 {
            return Err("jobs.lease_ttl_secs must be >= 5".to_string());
        }
        if self.clock_jump_threshold_secs <= 0 {
            return Err("jobs.clock_jump_threshold_secs must be > 0".to_string());
        }
        if self.max_catchup_runs_limit == 0 || self.max_catchup_runs_limit > 100 {
            return Err("jobs.max_catchup_runs_limit must be in 1..=100".to_string());
        }
        if self.max_active_jobs_per_user == 0 {
            return Err("jobs.max_active_jobs_per_user must be > 0".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WeekdaySpec {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

/// Базовый детерминированный формат повторов (ADR-0003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecurrenceSpec {
    /// Однократный запуск в указанное локальное время (`YYYY-MM-DDTHH:MM:SS`).
    Once { local_datetime: String },
    /// Повтор через фиксированный интервал в секундах (`>= 60`).
    EveryInterval { every_seconds: u64 },
    /// Ежедневно в локальное время (`hour: 0..=23, minute: 0..=59, second: 0..=59`).
    Daily { hour: u8, minute: u8, second: u8 },
    /// Еженедельно по выбранным дням недели в локальное время.
    Weekly {
        days: Vec<WeekdaySpec>,
        hour: u8,
        minute: u8,
        second: u8,
    },
}

/// Политика обработки пропущенных запусков (misfire policy, ADR-0003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "policy", rename_all = "snake_case")]
pub enum MisfirePolicy {
    /// Пропустить все просроченные запуски и перевести `next_run_at_utc` в будущее.
    Skip,
    /// Выполнить не более ОДНОГО догоняющего запуска, если опоздание `<= max_lateness_secs`,
    /// иначе пропустить и шагнуть в будущее (схлопывание пачки накопленных слотов).
    FireOnceNow { max_lateness_secs: u64 },
    /// Выполнить не более `max_catchup_runs` пропущенных слотов подряд.
    CatchUpBounded { max_catchup_runs: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Active,
    Paused,
    Completed,
    Cancelled,
    Failed,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn parse_db(s: &str) -> Result<Self, JobError> {
        match s {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            other => Err(JobError::Validation(format!("unknown job status '{other}'"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StandingGrantScope {
    pub grant_id: String,
    pub allowed_action_kind: String,
    pub allowed_action_version: u32,
    pub remaining_runs: u32,
    pub expires_at_utc: i64,
}

/// Политика подтверждения для задачи расписания (п. 4, 8 `6.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum JobApprovalPolicy {
    /// Низкорисковое напоминание (создано с заранее разрешённой low-risk policy).
    PreApprovedLowRisk,
    /// Требует отдельного подтверждения владельца перед каждым запуском.
    RequireApprovalEveryRun,
    /// Явно ограниченное по числу запусков, времени и версии действия разрешение.
    ScopedStandingGrant { scope: StandingGrantScope },
}

/// Действие, выполняемое по расписанию (не требует Qwen после создания!).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action_type", rename_all = "snake_case")]
pub enum JobActionSpec {
    /// Локальное и/или Telegram-напоминание с фиксированным текстом (без вызова LLM).
    Reminder {
        message: String,
        deliver_via_telegram: bool,
        deliver_via_voice: bool,
    },
    /// Инициативное внешнее уведомление владельцу в Telegram.
    NotifyOwner { message: String, urgency: String },
    /// Детерминированный вызов навыка с зафиксированными аргументами.
    SkillCall {
        skill_id: String,
        skill_version: String,
        args: Value,
        has_external_side_effect: bool,
    },
}

impl JobActionSpec {
    pub fn action_kind_str(&self) -> &'static str {
        match self {
            Self::Reminder { .. } => "reminder",
            Self::NotifyOwner { .. } => "notify_owner",
            Self::SkillCall { .. } => "skill_call",
        }
    }

    pub fn has_external_side_effect(&self) -> bool {
        match self {
            Self::Reminder {
                deliver_via_telegram,
                ..
            } => *deliver_via_telegram,
            Self::NotifyOwner { .. } => true,
            Self::SkillCall {
                has_external_side_effect,
                ..
            } => *has_external_side_effect,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub job_id: JobId,
    pub owner: UserId,
    pub title: String,
    pub action: JobActionSpec,
    pub action_version: u32,
    pub timezone_iana: String,
    pub local_rule_text: String,
    pub recurrence: RecurrenceSpec,
    pub next_run_at_utc: Option<i64>,
    pub misfire_policy: MisfirePolicy,
    pub status: JobStatus,
    pub approval_policy: JobApprovalPolicy,
    pub created_at_utc: i64,
    pub updated_at_utc: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLease {
    pub lease_owner: String,
    pub lease_expires_at_utc: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobRunState {
    Leased,
    Executing,
    AwaitingApproval,
    Succeeded,
    Failed,
    SkippedMisfire,
    UnknownOutcome,
    Cancelled,
}

impl JobRunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Leased => "leased",
            Self::Executing => "executing",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::SkippedMisfire => "skipped_misfire",
            Self::UnknownOutcome => "unknown_outcome",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse_db(s: &str) -> Result<Self, JobError> {
        match s {
            "leased" => Ok(Self::Leased),
            "executing" => Ok(Self::Executing),
            "awaiting_approval" => Ok(Self::AwaitingApproval),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "skipped_misfire" => Ok(Self::SkippedMisfire),
            "unknown_outcome" => Ok(Self::UnknownOutcome),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(JobError::Validation(format!(
                "unknown job_run state '{other}'"
            ))),
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded
                | Self::Failed
                | Self::SkippedMisfire
                | Self::UnknownOutcome
                | Self::Cancelled
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRun {
    pub run_id: JobRunId,
    pub job_id: JobId,
    pub scheduled_for_utc: i64,
    pub attempt: u32,
    pub lease: Option<JobLease>,
    pub execution_state: JobRunState,
    pub has_external_side_effect: bool,
    pub result_reference: Option<String>,
    pub error_message: Option<String>,
    pub started_at_utc: i64,
    pub finished_at_utc: Option<i64>,
}

/// Ключ дедупликации доставки напоминания: `job_id + scheduled_for + channel` (п. 7 `6.md`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeliveryDedupKey {
    pub job_id: JobId,
    pub scheduled_for_utc: i64,
    pub channel: Channel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub key: DeliveryDedupKey,
    pub run_id: JobRunId,
    pub provider_message_ref: Option<String>,
    pub delivered_at_utc: i64,
}

#[derive(Debug, Error)]
pub enum JobError {
    #[error("job validation error: {0}")]
    Validation(String),
    #[error("timezone error for '{tz}': {reason}")]
    InvalidTimezone { tz: String, reason: String },
    #[error("job not found: {0}")]
    NotFound(String),
    #[error("job approval required for run {run_id} (operation {operation_id:?})")]
    ApprovalRequired {
        run_id: JobRunId,
        operation_id: Option<OperationId>,
    },
    #[error("standing grant exhausted or expired: {0}")]
    StandingGrantExpired(String),
    #[error("external delivery failed: {0}")]
    DeliveryFailed(String),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
}