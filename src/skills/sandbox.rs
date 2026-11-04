// src/skills/sandbox.rs
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs;
use std::future::Future;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::skills::workspace_types::{
    ProcessSandboxRunner, SandboxExecutionMode, SandboxExecutionReport, SandboxLimitsConfig,
    TestProfileSpec, WorkspaceSkillError,
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawJobBasicUiRestrictions {
    ui_restrictions_class: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawJobCpuRateControlInfo {
    control_flags: u32,
    cpu_rate: u32,
}

/// Проверяет, не является ли имя переменной окружения секретом или чувствительным путём (п. 5 `11.md`, Ядро §8).
pub fn is_forbidden_secret_or_home_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    upper.contains("SECRET")
        || upper.contains("TOKEN")
        || upper.contains("PASSWORD")
        || upper.contains("PASSWD")
        || upper.contains("API_KEY")
        || upper.contains("PRIVATE_KEY")
        || upper.contains("CREDENTIAL")
        || upper.contains("AUTH")
        || matches!(
            upper.as_str(),
            "USERPROFILE"
                | "HOME"
                | "HOMEDRIVE"
                | "HOMEPATH"
                | "APPDATA"
                | "LOCALAPPDATA"
                | "SSH_AUTH_SOCK"
        )
}

/// Проверяет дополнительный фильтр имени теста: запрещает флаги (`-...`) и любые метасимволы оболочки (п. 4 `11.md`).
pub fn validate_test_filter_arg(raw_filter: &str) -> Result<String, WorkspaceSkillError> {
    let trimmed = raw_filter.trim();
    if trimmed.is_empty() || trimmed.len() > 120 {
        return Err(WorkspaceSkillError::SandboxDenied {
            reason: "test filter argument must be 1..=120 characters".to_string(),
        });
    }
    if trimmed.starts_with('-') || trimmed.starts_with('/') {
        return Err(WorkspaceSkillError::SandboxDenied {
            reason: "test filter argument cannot start with '-' or '/' (flag injection blocked)"
                .to_string(),
        });
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-' | '.'))
    {
        return Err(WorkspaceSkillError::SandboxDenied {
            reason: format!(
                "test filter '{trimmed}' contains forbidden characters; only [A-Za-z0-9_:-.] allowed"
            ),
        });
    }
    Ok(trimmed.to_string())
}

/// Формирует очищенное окружение дочернего процесса без секретов, с перенаправленным `TEMP`/`HOME`
/// и отключённым сетевым доступом на уровне инструментов (п. 5 `11.md`).
pub fn build_sanitized_environment(
    profile: &TestProfileSpec,
    isolated_run_dir: &Path,
) -> BTreeMap<String, String> {
    let mut env_map = BTreeMap::new();
    let iso_str = dunce::simplified(isolated_run_dir).display().to_string();

    // Изолируем временные каталоги и ссылки на профиль пользователя
    env_map.insert("TEMP".to_string(), iso_str.clone());
    env_map.insert("TMP".to_string(), iso_str.clone());
    env_map.insert("TMPDIR".to_string(), iso_str.clone());
    env_map.insert("USERPROFILE".to_string(), iso_str.clone());
    env_map.insert("HOME".to_string(), iso_str);

    // Блокируем сетевую активность cargo и HTTP-клиентов
    env_map.insert("CARGO_NET_OFFLINE".to_string(), "true".to_string());
    env_map.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:1".to_string());
    env_map.insert("HTTPS_PROXY".to_string(), "http://127.0.0.1:1".to_string());
    env_map.insert("ALL_PROXY".to_string(), "http://127.0.0.1:1".to_string());
    env_map.insert("NO_PROXY".to_string(), "".to_string());

    // Пропускаем только явно разрешённые в профиле переменные, если они не содержат секретов
    for allowed_key in &profile.env_allowlist {
        if is_forbidden_secret_or_home_env_key(allowed_key) {
            continue;
        }
        if let Ok(val) = std::env::var(allowed_key) {
            env_map.insert(allowed_key.clone(), val);
        }
    }

    for (k, v) in &profile.static_env {
        if !is_forbidden_secret_or_home_env_key(k) {
            env_map.insert(k.clone(), v.clone());
        }
    }

    env_map
}

#[cfg(windows)]
pub struct WindowsJobObjectGuard {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
// SAFETY: дескриптор Job Object потокобезопасен для вызовов Win32 API и закрывается в Drop.
unsafe impl Send for WindowsJobObjectGuard {}
#[cfg(windows)]
unsafe impl Sync for WindowsJobObjectGuard {}

#[cfg(windows)]
impl WindowsJobObjectGuard {
    pub fn create_and_configure(
        limits: &SandboxLimitsConfig,
    ) -> Result<Self, WorkspaceSkillError> {
        use windows::core::PCWSTR;
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectBasicUIRestrictions, JobObjectCpuRateControlInformation,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
            JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_JOB_TIME,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            JOB_OBJECT_LIMIT_PROCESS_TIME, JOB_OBJECT_UILIMIT_DESKTOP,
            JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
            JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES,
            JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
            JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };

        // SAFETY: создаём анонимный Job Object через проверенный Win32 API.
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|e| {
            WorkspaceSkillError::SandboxDenied {
                reason: format!("CreateJobObjectW failed: {e}"),
            }
        })?;

        let guard = Self { handle };

        // Переводим лимит времени из мс в 100-нс тики (1 мс = 10_000 тиков по 100 нс)
        let time_ticks_100ns = (limits.max_wall_time_ms.saturating_mul(10_000)) as i64;
        let proc_mem_bytes = limits.max_process_memory_mb.saturating_mul(1024 * 1024);
        let job_mem_bytes = limits.max_job_memory_mb.saturating_mul(1024 * 1024);

        let ext_info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                PerProcessUserTimeLimit: time_ticks_100ns,
                PerJobUserTimeLimit: time_ticks_100ns,
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
                    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_PROCESS_TIME
                    | JOB_OBJECT_LIMIT_JOB_TIME,
                MinimumWorkingSetSize: 0,
                MaximumWorkingSetSize: 0,
                ActiveProcessLimit: limits.max_active_processes,
                Affinity: 0,
                PriorityClass: 0,
                SchedulingClass: 0,
            },
            IoInfo: Default::default(),
            ProcessMemoryLimit: proc_mem_bytes,
            JobMemoryLimit: job_mem_bytes,
            PeakProcessMemoryUsed: 0,
            PeakJobMemoryUsed: 0,
        };

        // SAFETY: передаём корректный указатель и размер структуры `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
        unsafe {
            SetInformationJobObject(
                guard.handle,
                JobObjectExtendedLimitInformation,
                &ext_info as *const _ as *const c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|e| WorkspaceSkillError::SandboxDenied {
            reason: format!("SetInformationJobObject(ExtendedLimitInformation) failed: {e}"),
        })?;

        let ui_flags = JOB_OBJECT_UILIMIT_DESKTOP.0
            | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS.0
            | JOB_OBJECT_UILIMIT_EXITWINDOWS.0
            | JOB_OBJECT_UILIMIT_GLOBALATOMS.0
            | JOB_OBJECT_UILIMIT_HANDLES.0
            | JOB_OBJECT_UILIMIT_READCLIPBOARD.0
            | JOB_OBJECT_UILIMIT_WRITECLIPBOARD.0
            | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS.0;
        let ui_info = RawJobBasicUiRestrictions {
            ui_restrictions_class: ui_flags,
        };

        // SAFETY: передаём валидную структуру `JOBOBJECT_BASIC_UI_RESTRICTIONS` (u32).
        unsafe {
            SetInformationJobObject(
                guard.handle,
                JobObjectBasicUIRestrictions,
                &ui_info as *const _ as *const c_void,
                size_of::<RawJobBasicUiRestrictions>() as u32,
            )
        }
        .map_err(|e| WorkspaceSkillError::SandboxDenied {
            reason: format!("SetInformationJobObject(BasicUIRestrictions) failed: {e}"),
        })?;

        let rate_hundredths = limits.max_cpu_rate_percent.clamp(1, 100) * 100;
        let cpu_info = RawJobCpuRateControlInfo {
            control_flags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE.0
                | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP.0,
            cpu_rate: rate_hundredths,
        };

        // SAFETY: передаём валидную структуру `JOBOBJECT_CPU_RATE_CONTROL_INFORMATION`.
        unsafe {
            SetInformationJobObject(
                guard.handle,
                JobObjectCpuRateControlInformation,
                &cpu_info as *const _ as *const c_void,
                size_of::<RawJobCpuRateControlInfo>() as u32,
            )
        }
        .map_err(|e| WorkspaceSkillError::SandboxDenied {
            reason: format!("SetInformationJobObject(CpuRateControl) failed: {e}"),
        })?;

        Ok(guard)
    }

    pub fn assign_process_raw_handle(&self, raw_process_handle: *mut c_void) -> Result<(), WorkspaceSkillError> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;

        // SAFETY: `raw_process_handle` получен из живого `tokio::process::Child`.
        unsafe { AssignProcessToJobObject(self.handle, HANDLE(raw_process_handle)) }.map_err(|e| {
            WorkspaceSkillError::SandboxDenied {
                reason: format!("AssignProcessToJobObject failed: {e}"),
            }
        })
    }

    pub fn terminate_all(&self, exit_code: u32) {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: завершаем все процессы, привязанные к этому Job Object.
        unsafe {
            let _ = TerminateJobObject(self.handle, exit_code);
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsJobObjectGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        self.terminate_all(1);
        // SAFETY: закрываем собственный дескриптор Job Object (`KILL_ON_JOB_CLOSE` гарантирует зачистку).
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Проверяет, применим ли строгий режим изоляции ФС/сети на текущей платформе.
/// Job Object + очищенные ENV/TEMP сами по себе НЕ заменяют изоляцию файлов и сети (п. 5 `11.md`, Уточнения).
#[derive(Debug, Clone)]
pub struct WindowsJobSandboxRunner {
    strict_os_filesystem_network_jail_verified: bool,
}

impl Default for WindowsJobSandboxRunner {
    fn default() -> Self {
        Self::new(false)
    }
}

impl WindowsJobSandboxRunner {
    /// По умолчанию `strict_os_filesystem_network_jail_verified = false`, так как один лишь Job Object
    /// без проверенного AppContainer/Restricted Token с ACL и сетевым фильтром не изолирует ФС/сеть
    /// и не маскируется под песочницу (Уточнения `11.md`, ADR-0005).
    pub fn new(strict_os_filesystem_network_jail_verified: bool) -> Self {
        Self {
            strict_os_filesystem_network_jail_verified,
        }
    }
}

impl ProcessSandboxRunner for WindowsJobSandboxRunner {
    fn execute_profile<'a>(
        &'a self,
        profile: &'a TestProfileSpec,
        resolved_workdir: PathBuf,
        extra_filter_arg: Option<String>,
        limits: &'a SandboxLimitsConfig,
        cancel_token: CancellationToken,
    ) -> Pin<
        Box<dyn Future<Output = Result<SandboxExecutionReport, WorkspaceSkillError>> + Send + 'a>,
    > {
        Box::pin(async move {
            match limits.mode {
                SandboxExecutionMode::Disabled => {
                    return Err(WorkspaceSkillError::SandboxDenied {
                        reason: "sandbox execution is disabled (SandboxExecutionMode::Disabled)"
                            .to_string(),
                    });
                }
                SandboxExecutionMode::StrictWindowsJobAndRestrictedToken => {
                    if !self.strict_os_filesystem_network_jail_verified {
                        return Err(WorkspaceSkillError::SandboxDenied {
                            reason: "StrictWindowsJobAndRestrictedToken requires a verified OS filesystem/network jail (AppContainer/restricted token); Job Object + sanitized ENV/TEMP alone is not claimed as a full sandbox. Switch to ResourceBoundedUnsandboxedWithExplicitOwnerGrant with allow_unsandboxed_test_execution=true if owner explicitly permits unsandboxed test runs.".to_string(),
                        });
                    }
                }
                SandboxExecutionMode::ResourceBoundedUnsandboxedWithExplicitOwnerGrant => {
                    if !limits.allow_unsandboxed_test_execution {
                        return Err(WorkspaceSkillError::SandboxDenied {
                            reason: "ResourceBoundedUnsandboxedWithExplicitOwnerGrant is blocked because allow_unsandboxed_test_execution is false".to_string(),
                        });
                    }
                }
            }

            let mut args = profile.fixed_args.clone();
            if let Some(filter) = extra_filter_arg {
                if !profile.allow_test_name_filter {
                    return Err(WorkspaceSkillError::SandboxDenied {
                        reason: format!(
                            "test profile '{}' does not allow extra test filter arguments",
                            profile.profile_id
                        ),
                    });
                }
                let validated_filter = validate_test_filter_arg(&filter)?;
                args.push(validated_filter);
            }

            let run_temp_dir = limits
                .sandbox_temp_dir
                .join(format!("run_{}_{}", profile.profile_id, Uuid::now_v7()));
            fs::create_dir_all(&run_temp_dir).map_err(|e| WorkspaceSkillError::Io {
                path: run_temp_dir.display().to_string(),
                reason: format!("failed to create isolated temp dir: {e}"),
            })?;

            let sanitized_env = build_sanitized_environment(profile, &run_temp_dir);

            #[cfg(windows)]
            let job_guard = WindowsJobObjectGuard::create_and_configure(limits)?;

            let mut cmd = Command::new(&profile.executable);
            cmd.args(&args)
                .current_dir(&resolved_workdir)
                .env_clear()
                .envs(&sanitized_env)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }

            let start_instant = Instant::now();
            let mut child = cmd.spawn().map_err(|e| {
                let _ = fs::remove_dir_all(&run_temp_dir);
                WorkspaceSkillError::Io {
                    path: profile.executable.display().to_string(),
                    reason: format!("failed to spawn test profile executable: {e}"),
                }
            })?;

            #[cfg(windows)]
            {
                if let Some(raw_handle) = child.raw_handle() {
                    if let Err(assign_err) = job_guard.assign_process_raw_handle(raw_handle) {
                        let _ = child.start_kill();
                        let _ = fs::remove_dir_all(&run_temp_dir);
                        return Err(assign_err);
                    }
                } else {
                    let _ = child.start_kill();
                    let _ = fs::remove_dir_all(&run_temp_dir);
                    return Err(WorkspaceSkillError::SandboxDenied {
                        reason: "spawned child process had no raw handle to assign to Job Object"
                            .to_string(),
                    });
                }
            }

            let stdout_pipe = child.stdout.take();
            let stderr_pipe = child.stderr.take();
            let max_out = limits.max_stdout_bytes;
            let max_err = limits.max_stderr_bytes;

            let out_task = tokio::spawn(async move {
                if let Some(pipe) = stdout_pipe {
                    read_bounded_pipe(pipe, max_out).await
                } else {
                    (String::new(), false)
                }
            });
            let err_task = tokio::spawn(async move {
                if let Some(pipe) = stderr_pipe {
                    read_bounded_pipe(pipe, max_err).await
                } else {
                    (String::new(), false)
                }
            });

            let wall_timeout = Duration::from_millis(limits.max_wall_time_ms.max(50));
            let mut timed_out = false;
            let exit_status = tokio::select! {
                _ = cancel_token.cancelled() => {
                    #[cfg(windows)]
                    job_guard.terminate_all(1);
                    let _ = child.start_kill();
                    let _ = fs::remove_dir_all(&run_temp_dir);
                    return Err(WorkspaceSkillError::SandboxDenied {
                        reason: "execution cancelled".to_string(),
                    });
                }
                _ = tokio::time::sleep(wall_timeout) => {
                    timed_out = true;
                    #[cfg(windows)]
                    job_guard.terminate_all(1);
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    None
                }
                status_res = child.wait() => {
                    status_res.ok()
                }
            };

            let (stdout, stdout_truncated) = out_task.await.unwrap_or_default();
            let (stderr, stderr_truncated) = err_task.await.unwrap_or_default();
            let duration_ms = start_instant.elapsed().as_millis() as u64;
            let _ = fs::remove_dir_all(&run_temp_dir);

            let exit_code = exit_status.and_then(|s| s.code());
            let is_strict = matches!(
                limits.mode,
                SandboxExecutionMode::StrictWindowsJobAndRestrictedToken
            ) && self.strict_os_filesystem_network_jail_verified;

            Ok(SandboxExecutionReport {
                profile_id: profile.profile_id.clone(),
                effective_mode: limits.mode,
                is_sandboxed: is_strict,
                job_object_enforced: cfg!(windows),
                restricted_token_enforced: is_strict,
                exit_code,
                timed_out,
                killed_by_job_limit: timed_out || exit_code.map(|c| c != 0).unwrap_or(true),
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
                duration_ms,
            })
        })
    }
}

async fn read_bounded_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (String, bool) {
    let mut collected = Vec::with_capacity(max_bytes.min(8192));
    let mut truncated = false;
    let mut buf = [0u8; 4096];

    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(collected.len());
                if remaining > 0 {
                    let take = n.min(remaining);
                    collected.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
        }
    }

    let text = String::from_utf8_lossy(&collected).into_owned();
    (text, truncated)
}

/// Явно помеченный тестовый дубль `ProcessSandboxRunner` для детерминированных модульных тестов (Ядро §2 п. 8).
pub struct ScriptedSandboxRunner {
    handler: Box<
        dyn Fn(&TestProfileSpec, Option<&str>, &SandboxLimitsConfig) -> Result<SandboxExecutionReport, WorkspaceSkillError>
            + Send
            + Sync,
    >,
}

impl ScriptedSandboxRunner {
    pub fn new_test_double<F>(handler: F) -> Self
    where
        F: Fn(&TestProfileSpec, Option<&str>, &SandboxLimitsConfig) -> Result<SandboxExecutionReport, WorkspaceSkillError>
            + Send
            + Sync
            + 'static,
    {
        Self {
            handler: Box::new(handler),
        }
    }
}

impl ProcessSandboxRunner for ScriptedSandboxRunner {
    fn execute_profile<'a>(
        &'a self,
        profile: &'a TestProfileSpec,
        _resolved_workdir: PathBuf,
        extra_filter_arg: Option<String>,
        limits: &'a SandboxLimitsConfig,
        _cancel_token: CancellationToken,
    ) -> Pin<
        Box<dyn Future<Output = Result<SandboxExecutionReport, WorkspaceSkillError>> + Send + 'a>,
    > {
        Box::pin(async move { (self.handler)(profile, extra_filter_arg.as_deref(), limits) })
    }
}