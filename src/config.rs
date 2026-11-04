// src/config.rs
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use crate::adapters::telegram::TelegramConfig;
use crate::adapters::web_ui::WebUiConfig;
use crate::error::ConfigError;
use crate::jobs::types::JobsConfig;
use crate::skills::workspace_types::WorkspaceSkillsConfig;
use crate::web::types::WebConfig;
use crate::voice::VoiceConfig;
use crate::wiki::WikiConfig;

pub const DEFAULT_CONFIG_PATH: &str = "config/default.toml";
pub const DEFAULT_SECRETS_PATH: &str = "config/secrets.toml";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenBudget {
    pub input: u32,
    pub output: u32,
    pub reasoning: u32,
    pub tool_result: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    pub llm: LlmConfig,
    pub limits: LimitsConfig,
    #[serde(default)]
    pub cpu_pool: CpuPoolConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub wiki: WikiConfig,
    pub web: WebConfig,
    #[serde(default)]
    pub jobs: JobsConfig,
    #[serde(default)]
    pub telegram: TelegramConfig,
    #[serde(default)]
    pub web_ui: WebUiConfig,
    #[serde(default)]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub workspace: WorkspaceSkillsConfig,
    pub telemetry: TelemetryConfig,
    pub paths: PathsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    pub base_url: String,
    pub declared_ctx: u32,
    pub profile: String,
    pub model_gguf_path: Option<PathBuf>,
    pub llama_server_exe: Option<PathBuf>,
    pub connect_timeout_ms: u64,
    pub read_timeout_ms: u64,
    pub overall_timeout_ms: u64,
    pub cancel_grace_timeout_ms: u64,
    pub max_sse_event_bytes: usize,
    pub max_response_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    pub admission_queue_capacity: usize,
    pub control_queue_capacity: usize,
    #[serde(default = "default_active_interactive_cap")]
    pub active_interactive_queue_capacity: usize,
    #[serde(default = "default_user_cap")]
    pub user_queue_capacity: usize,
    #[serde(default = "default_speculative_cap")]
    pub speculative_queue_capacity: usize,
    #[serde(default = "default_background_cap")]
    pub background_queue_capacity: usize,
    #[serde(default = "default_aging_streak")]
    pub aging_promote_after_streak: u32,
    #[serde(default = "default_max_bg_restarts")]
    pub max_bg_restarts_without_progress: u32,
    #[serde(default = "default_max_tool_steps")]
    pub max_tool_steps: u32,
    #[serde(default = "default_max_identical_failed_args")]
    pub max_identical_failed_args: u32,
    #[serde(default = "default_max_tool_result_bytes")]
    pub max_tool_result_bytes: usize,
    pub max_input_tokens: u32,
    pub max_output_tokens: u32,
    pub max_reasoning_tokens: u32,
    pub max_tool_result_tokens: u32,
    pub total_budget_tokens: u32,
    pub tokio_worker_threads: usize,
}

fn default_active_interactive_cap() -> usize { 8 }
fn default_user_cap() -> usize { 32 }
fn default_speculative_cap() -> usize { 16 }
fn default_background_cap() -> usize { 64 }
fn default_aging_streak() -> u32 { 5 }
fn default_max_bg_restarts() -> u32 { 3 }
fn default_max_tool_steps() -> u32 { 6 }
fn default_max_identical_failed_args() -> u32 { 2 }
fn default_max_tool_result_bytes() -> usize { 65_536 }

impl LimitsConfig {
    pub fn default_token_budget(&self) -> TokenBudget {
        TokenBudget {
            input: self.max_input_tokens,
            output: self.max_output_tokens,
            reasoning: self.max_reasoning_tokens,
            tool_result: self.max_tool_result_tokens,
            total: self.total_budget_tokens,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CpuPoolConfig {
    pub short_workers: usize,
    pub heavy_workers: usize,
    pub short_queue_capacity: usize,
    pub heavy_queue_capacity: usize,
}

impl Default for CpuPoolConfig {
    fn default() -> Self {
        Self {
            short_workers: 2,
            heavy_workers: 2,
            short_queue_capacity: 32,
            heavy_queue_capacity: 16,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    pub db_path: PathBuf,
    pub writer_queue_capacity: usize,
    pub reader_pool_size: usize,
    pub busy_timeout_ms: u64,
    pub enable_wal: bool,
    pub wal_autocheckpoint_pages: u32,
    pub max_wal_size_bytes: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: PathBuf::from("data/sqlite/jarvis.db"),
            writer_queue_capacity: 128,
            reader_pool_size: 4,
            busy_timeout_ms: 5000,
            enable_wal: true,
            wal_autocheckpoint_pages: 1000,
            max_wal_size_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TelemetryConfig {
    pub log_level: String,
    pub log_dir: PathBuf,
    pub log_prompts: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PathsConfig {
    pub cache_dir: PathBuf,
    pub compatibility_doc_path: PathBuf,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SecretsConfig {
    pub llm_api_key: Option<String>,
    pub telegram_bot_token: Option<String>,
}

impl fmt::Debug for SecretsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretsConfig")
            .field(
                "llm_api_key",
                &self.llm_api_key.as_ref().map(|_| "***REDACTED***"),
            )
            .field(
                "telegram_bot_token",
                &self.telegram_bot_token.as_ref().map(|_| "***REDACTED***"),
            )
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config_path: PathBuf,
    pub app: AppConfig,
    pub secrets: SecretsConfig,
}

impl AppConfig {
    pub fn load(
        explicit_path: Option<&Path>,
        secrets_path: Option<&Path>,
    ) -> Result<LoadedConfig, ConfigError> {
        let cfg_path = explicit_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));

        let raw_cfg = fs::read_to_string(&cfg_path).map_err(|source| ConfigError::Io {
            path: cfg_path.display().to_string(),
            source,
        })?;

        let app: AppConfig = toml::from_str(&raw_cfg).map_err(|source| ConfigError::Parse {
            path: cfg_path.display().to_string(),
            source,
        })?;
        app.validate()?;

        let sec_path = secrets_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SECRETS_PATH));

        let mut secrets = if sec_path.exists() {
            let raw_sec = fs::read_to_string(&sec_path).map_err(|source| ConfigError::Io {
                path: sec_path.display().to_string(),
                source,
            })?;
            toml::from_str::<SecretsConfig>(&raw_sec).map_err(|source| ConfigError::Parse {
                path: sec_path.display().to_string(),
                source,
            })?
        } else if secrets_path.is_some() {
            return Err(ConfigError::Io {
                path: sec_path.display().to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "explicit secrets file not found",
                ),
            });
        } else {
            SecretsConfig::default()
        };

        if let Ok(env_key) = std::env::var("JARVIS_LLM_API_KEY") {
            let trimmed = env_key.trim().to_string();
            if !trimmed.is_empty() {
                secrets.llm_api_key = Some(trimmed);
            }
        }
        if let Ok(env_tg) = std::env::var("JARVIS_TELEGRAM_BOT_TOKEN") {
            let trimmed = env_tg.trim().to_string();
            if !trimmed.is_empty() {
                secrets.telegram_bot_token = Some(trimmed);
            }
        }
        secrets.validate()?;

        Ok(LoadedConfig {
            config_path: cfg_path,
            app,
            secrets,
        })
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let url = self.llm.base_url.trim();
        if url.is_empty() {
            return Err(ConfigError::Validation {
                field: "llm.base_url",
                reason: "must not be empty".to_string(),
            });
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(ConfigError::Validation {
                field: "llm.base_url",
                reason: "must start with http:// or https://".to_string(),
            });
        }
        if self.llm.declared_ctx == 0 {
            return Err(ConfigError::Validation {
                field: "llm.declared_ctx",
                reason: "must be > 0".to_string(),
            });
        }
        if self.llm.profile.trim().is_empty() {
            return Err(ConfigError::Validation {
                field: "llm.profile",
                reason: "must not be empty".to_string(),
            });
        }
        if !matches!(self.llm.profile.as_str(), "auto-detected" | "A" | "B") {
            return Err(ConfigError::Validation {
                field: "llm.profile",
                reason: "must be 'auto-detected', 'A', or 'B'".to_string(),
            });
        }

        if self.llm.connect_timeout_ms == 0 {
            return Err(ConfigError::Validation {
                field: "llm.connect_timeout_ms",
                reason: "must be > 0".to_string(),
            });
        }
        if self.llm.read_timeout_ms == 0 {
            return Err(ConfigError::Validation {
                field: "llm.read_timeout_ms",
                reason: "must be > 0".to_string(),
            });
        }
        if self.llm.overall_timeout_ms == 0 {
            return Err(ConfigError::Validation {
                field: "llm.overall_timeout_ms",
                reason: "must be > 0".to_string(),
            });
        }
        if self.llm.cancel_grace_timeout_ms == 0 {
            return Err(ConfigError::Validation {
                field: "llm.cancel_grace_timeout_ms",
                reason: "must be > 0".to_string(),
            });
        }
        if self.llm.max_sse_event_bytes == 0 {
            return Err(ConfigError::Validation {
                field: "llm.max_sse_event_bytes",
                reason: "must be > 0".to_string(),
            });
        }
        if self.llm.max_response_bytes == 0 {
            return Err(ConfigError::Validation {
                field: "llm.max_response_bytes",
                reason: "must be > 0".to_string(),
            });
        }

        if self.limits.admission_queue_capacity == 0 {
            return Err(ConfigError::Validation {
                field: "limits.admission_queue_capacity",
                reason: "must be > 0".to_string(),
            });
        }
        if self.limits.control_queue_capacity == 0 {
            return Err(ConfigError::Validation {
                field: "limits.control_queue_capacity",
                reason: "must be > 0".to_string(),
            });
        }
        if self.limits.active_interactive_queue_capacity == 0
            || self.limits.user_queue_capacity == 0
            || self.limits.speculative_queue_capacity == 0
            || self.limits.background_queue_capacity == 0
        {
            return Err(ConfigError::Validation {
                field: "limits.*_queue_capacity",
                reason: "all priority queue capacities must be > 0".to_string(),
            });
        }
        if self.limits.aging_promote_after_streak == 0 {
            return Err(ConfigError::Validation {
                field: "limits.aging_promote_after_streak",
                reason: "must be > 0".to_string(),
            });
        }
        if self.limits.max_tool_steps == 0 || self.limits.max_tool_result_bytes == 0 {
            return Err(ConfigError::Validation {
                field: "limits.max_tool_*",
                reason: "tool loop limits must be > 0".to_string(),
            });
        }
        if self.limits.max_input_tokens == 0 {
            return Err(ConfigError::Validation {
                field: "limits.max_input_tokens",
                reason: "must be > 0".to_string(),
            });
        }
        if self.limits.max_output_tokens == 0 {
            return Err(ConfigError::Validation {
                field: "limits.max_output_tokens",
                reason: "must be > 0".to_string(),
            });
        }
        if self.limits.total_budget_tokens == 0 {
            return Err(ConfigError::Validation {
                field: "limits.total_budget_tokens",
                reason: "must be > 0".to_string(),
            });
        }
        if self.limits.tokio_worker_threads == 0 {
            return Err(ConfigError::Validation {
                field: "limits.tokio_worker_threads",
                reason: "must be > 0".to_string(),
            });
        }

        if self.cpu_pool.short_workers == 0
            || self.cpu_pool.heavy_workers == 0
            || self.cpu_pool.short_queue_capacity == 0
            || self.cpu_pool.heavy_queue_capacity == 0
        {
            return Err(ConfigError::Validation {
                field: "cpu_pool.*",
                reason: "cpu_pool workers and capacities must be > 0".to_string(),
            });
        }

        if self.storage.db_path.as_os_str().is_empty() {
            return Err(ConfigError::Validation {
                field: "storage.db_path",
                reason: "must not be empty".to_string(),
            });
        }
        if self.storage.writer_queue_capacity == 0
            || self.storage.reader_pool_size == 0
            || self.storage.busy_timeout_ms == 0
            || self.storage.max_wal_size_bytes == 0
        {
            return Err(ConfigError::Validation {
                field: "storage.*",
                reason: "storage capacities, timeouts, and WAL limits must be > 0".to_string(),
            });
        }
        if self.wiki.wiki_dir.as_os_str().is_empty()
            || self.wiki.frontmatter_schema_version == 0
            || self.wiki.max_source_bytes == 0
        {
            return Err(ConfigError::Validation {
                field: "wiki.*",
                reason: "wiki_dir, frontmatter_schema_version, and max_source_bytes must be valid"
                    .to_string(),
            });
        }
        self.web.validate().map_err(|e| ConfigError::Validation {
            field: "web.*",
            reason: e.to_string(),
        })?;
        self.jobs.validate().map_err(|reason| ConfigError::Validation {
            field: "jobs.*",
            reason,
        })?;
        self.telegram
            .validate()
            .map_err(|reason| ConfigError::Validation {
                field: "telegram.*",
                reason,
            })?;
        self.web_ui
            .validate()
            .map_err(|reason| ConfigError::Validation {
                field: "web_ui.*",
                reason,
            })?;
        self.voice
            .validate()
            .map_err(|reason| ConfigError::Validation {
                field: "voice.*",
                reason,
            })?;
        self.workspace
            .validate()
            .map_err(|reason| ConfigError::Validation {
                field: "workspace.*",
                reason,
            })?;

        if self.llm.connect_timeout_ms > self.llm.overall_timeout_ms {
            return Err(ConfigError::Contradiction(
                "llm.connect_timeout_ms cannot exceed llm.overall_timeout_ms".to_string(),
            ));
        }
        if self.llm.read_timeout_ms > self.llm.overall_timeout_ms {
            return Err(ConfigError::Contradiction(
                "llm.read_timeout_ms cannot exceed llm.overall_timeout_ms".to_string(),
            ));
        }
        if self.llm.max_sse_event_bytes > self.llm.max_response_bytes {
            return Err(ConfigError::Contradiction(
                "llm.max_sse_event_bytes cannot exceed llm.max_response_bytes".to_string(),
            ));
        }
        if self.limits.total_budget_tokens > self.llm.declared_ctx {
            return Err(ConfigError::Contradiction(
                "limits.total_budget_tokens cannot exceed llm.declared_ctx".to_string(),
            ));
        }
        let sum_parts = self
            .limits
            .max_input_tokens
            .saturating_add(self.limits.max_output_tokens)
            .saturating_add(self.limits.max_reasoning_tokens)
            .saturating_add(self.limits.max_tool_result_tokens);
        if sum_parts > self.limits.total_budget_tokens {
            return Err(ConfigError::Contradiction(format!(
                "sum of token sub-budgets ({sum_parts}) exceeds limits.total_budget_tokens ({})",
                self.limits.total_budget_tokens
            )));
        }

        if self.telemetry.log_level.trim().is_empty() {
            return Err(ConfigError::Validation {
                field: "telemetry.log_level",
                reason: "must not be empty".to_string(),
            });
        }
        if self.telemetry.log_dir.as_os_str().is_empty() {
            return Err(ConfigError::Validation {
                field: "telemetry.log_dir",
                reason: "must not be empty".to_string(),
            });
        }
        if self.paths.cache_dir.as_os_str().is_empty() {
            return Err(ConfigError::Validation {
                field: "paths.cache_dir",
                reason: "must not be empty".to_string(),
            });
        }
        if self.paths.compatibility_doc_path.as_os_str().is_empty() {
            return Err(ConfigError::Validation {
                field: "paths.compatibility_doc_path",
                reason: "must not be empty".to_string(),
            });
        }

        Ok(())
    }

    pub fn to_effective_non_secret_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }
}

impl SecretsConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(k) = &self.llm_api_key {
            if k.trim().is_empty() {
                return Err(ConfigError::Validation {
                    field: "secrets.llm_api_key",
                    reason: "if provided, must not be blank".to_string(),
                });
            }
        }
        if let Some(t) = &self.telegram_bot_token {
            if t.trim().is_empty() {
                return Err(ConfigError::Validation {
                    field: "secrets.telegram_bot_token",
                    reason: "if provided, must not be blank".to_string(),
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_valid_config() -> AppConfig {
        AppConfig {
            llm: LlmConfig {
                base_url: "http://127.0.0.1:8080".to_string(),
                declared_ctx: 8192,
                profile: "auto-detected".to_string(),
                model_gguf_path: None,
                llama_server_exe: None,
                connect_timeout_ms: 5000,
                read_timeout_ms: 30000,
                overall_timeout_ms: 180000,
                cancel_grace_timeout_ms: 3000,
                max_sse_event_bytes: 262144,
                max_response_bytes: 4194304,
            },
            limits: LimitsConfig {
                admission_queue_capacity: 64,
                control_queue_capacity: 16,
                active_interactive_queue_capacity: 8,
                user_queue_capacity: 32,
                speculative_queue_capacity: 16,
                background_queue_capacity: 64,
                aging_promote_after_streak: 5,
                max_bg_restarts_without_progress: 3,
                max_tool_steps: 6,
                max_identical_failed_args: 2,
                max_tool_result_bytes: 65536,
                max_input_tokens: 4096,
                max_output_tokens: 2048,
                max_reasoning_tokens: 1536,
                max_tool_result_tokens: 512,
                total_budget_tokens: 8192,
                tokio_worker_threads: 4,
            },
            cpu_pool: CpuPoolConfig::default(),
            storage: StorageConfig::default(),
            wiki: WikiConfig::default(),
            web: WebConfig::default(),
            jobs: JobsConfig::default(),
            telegram: TelegramConfig::default(),
            web_ui: WebUiConfig::default(),
            voice: VoiceConfig::default(),
            workspace: WorkspaceSkillsConfig::default(),
            telemetry: TelemetryConfig {
                log_level: "info".to_string(),
                log_dir: PathBuf::from("logs"),
                log_prompts: false,
            },
            paths: PathsConfig {
                cache_dir: PathBuf::from("data/cache"),
                compatibility_doc_path: PathBuf::from("docs/COMPATIBILITY.md"),
            },
        }
    }

    #[test]
    fn valid_config_passes() {
        let cfg = sample_valid_config();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn zero_queue_or_timeout_rejected() {
        let mut cfg = sample_valid_config();
        cfg.limits.admission_queue_capacity = 0;
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::Validation {
                field: "limits.admission_queue_capacity",
                ..
            })
        ));

        let mut cfg2 = sample_valid_config();
        cfg2.llm.read_timeout_ms = 0;
        assert!(matches!(
            cfg2.validate(),
            Err(ConfigError::Validation {
                field: "llm.read_timeout_ms",
                ..
            })
        ));
    }

    #[test]
    fn contradictory_timeouts_or_budgets_rejected() {
        let mut cfg = sample_valid_config();
        cfg.llm.read_timeout_ms = 200_000;
        cfg.llm.overall_timeout_ms = 100_000;
        assert!(matches!(cfg.validate(), Err(ConfigError::Contradiction(_))));

        let mut cfg2 = sample_valid_config();
        cfg2.limits.max_input_tokens = 7000;
        assert!(matches!(cfg2.validate(), Err(ConfigError::Contradiction(_))));
    }

    #[test]
    fn secrets_redacted_in_debug() {
        let sec = SecretsConfig {
            llm_api_key: Some("super-secret-key".to_string()),
            telegram_bot_token: None,
        };
        let dbg = format!("{sec:?}");
        assert!(!dbg.contains("super-secret-key"));
        assert!(dbg.contains("***REDACTED***"));
    }
}

// [wiki]
// wiki_dir = "data/wiki"
// frontmatter_schema_version = 1
// atomic_replace_max_retries = 5
// atomic_replace_initial_backoff_ms = 25
// max_source_bytes = 2097152
// backup_retention_days = 14