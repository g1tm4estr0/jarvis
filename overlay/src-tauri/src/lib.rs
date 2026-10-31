// overlay/src-tauri/src/lib.rs
pub mod commands;
pub mod diagnostics;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use commands::{
    compute_backoff_delay_ms, OverlayRuntimeState, BACKOFF_INITIAL_MS, BACKOFF_MAX_MS,
};
#[cfg(feature = "gui")]
pub use commands::{
    get_overlay_bootstrap, report_connection_state, set_overlay_interactive,
    sync_interactivity_from_state,
};
pub use diagnostics::{
    check_dwm_transparency, check_webview2_runtime, evaluate_dwm_transparency,
    evaluate_webview2_candidates, report_missing_webview2_to_user, run_preflight_diagnostics,
    DwmTransparencyStatus, OverlayPreflightReport, WebView2RuntimeStatus,
    WEBVIEW2_INSTALL_INSTRUCTIONS_RU,
};

const MIN_TOKEN_LEN: usize = 32;

/// Ошибки запуска и работы тонкого клиента `jarvis-overlay.exe`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum OverlayError {
    #[error("Microsoft Edge WebView2 Runtime не установлен: {instructions}")]
    WebView2Missing { instructions: String },

    #[error("не удалось прочитать токен UI из '{path}': {reason}")]
    TokenRead { path: String, reason: String },

    #[error("токен в '{path}' пуст или имеет некорректный формат")]
    TokenInvalid { path: String },

    #[error("ошибка окна Tauri: {0}")]
    Window(String),
}

/// Конфигурация подключения оверлея к основному процессу `jarvis.exe` (127.0.0.1:8765).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayConfig {
    pub api_base_url: String,
    pub ws_url: String,
    pub token_path: PathBuf,
    pub force_opaque: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            api_base_url: "http://127.0.0.1:8765".to_string(),
            ws_url: "ws://127.0.0.1:8765/ws".to_string(),
            token_path: PathBuf::from("data/ui_token"),
            force_opaque: false,
        }
    }
}

impl OverlayConfig {
    /// Загружает конфигурацию оверлея с учётом переменных окружения (для запуска из любой рабочей папки).
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(url) = std::env::var("JARVIS_OVERLAY_API_URL") {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                cfg.api_base_url = trimmed.trim_end_matches('/').to_string();
            }
        }
        if let Ok(ws) = std::env::var("JARVIS_OVERLAY_WS_URL") {
            let trimmed = ws.trim();
            if !trimmed.is_empty() {
                cfg.ws_url = trimmed.to_string();
            }
        }
        if let Ok(token_file) = std::env::var("JARVIS_UI_TOKEN_PATH") {
            let trimmed = token_file.trim();
            if !trimmed.is_empty() {
                cfg.token_path = PathBuf::from(trimmed);
            }
        }
        if let Ok(opaque) = std::env::var("JARVIS_OVERLAY_FORCE_OPAQUE") {
            let norm = opaque.trim().to_ascii_lowercase();
            cfg.force_opaque = norm == "1" || norm == "true" || norm == "yes";
        }
        cfg
    }
}

/// Снимок начальных параметров, который фронтенд оверлея получает через IPC при старте
/// и при переподключении после перезапуска `jarvis.exe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayBootstrapPayload {
    pub api_base_url: String,
    pub ws_url: String,
    pub ui_token: String,
    pub opaque_fallback: bool,
    pub initial_click_through: bool,
}

/// Сводка текущего UI-состояния для детерминированного вычисления режима `click-through`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayUiStateSummary {
    pub voice_state: String,
    pub has_active_request: bool,
    pub pending_approvals_count: usize,
    pub backend_connected: bool,
    pub training_mode_active: bool,
}

impl Default for OverlayUiStateSummary {
    fn default() -> Self {
        Self {
            voice_state: "Standby".to_string(),
            has_active_request: false,
            pending_approvals_count: 0,
            backend_connected: true,
            training_mode_active: false,
        }
    }
}

impl OverlayUiStateSummary {
    /// Вычисляет, должен ли оверлей пропускать клики мыши сквозь окно (`click-through`).
    /// По п. 5 `6.5.md`:
    /// - В состоянии `Standby` (и `Disabled`) без активного запроса, без карточек `ApprovalRequested`,
    ///   без режима `Training` и при живом соединении с `jarvis.exe` — окно прозрачно для кликов (`true`).
    /// - При `ApprovalRequested`, активном запросе (доступна кнопка «Стоп»), захвате голоса/генерации/озвучке,
    ///   ошибке микрофона (`DeviceError`) или потере связи с `jarvis.exe` — окно перехватывает клики (`false`).
    pub fn should_ignore_cursor_events(&self) -> bool {
        if !self.backend_connected {
            return false;
        }
        if self.pending_approvals_count > 0 {
            return false;
        }
        if self.has_active_request {
            return false;
        }
        if self.training_mode_active {
            return false;
        }

        matches!(
            self.voice_state.as_str(),
            "Standby" | "Disabled" | "SpeechDetected" | "WakeScanning"
        )
    }
}

fn is_valid_token_format(token: &str) -> bool {
    token.len() >= MIN_TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Загружает локальный токен из `data/ui_token` (без генерации нового — генерацией владеет `jarvis.exe`).
/// Если `path` относительный и не найден в текущем каталоге, дополнительно проверяет родительские каталоги
/// (на случай запуска `jarvis-overlay.exe` из `overlay/src-tauri`).
pub fn read_local_ui_token(path: &Path) -> Result<String, OverlayError> {
    let resolved = resolve_token_path(path);
    let raw = fs::read_to_string(&resolved).map_err(|e| OverlayError::TokenRead {
        path: resolved.display().to_string(),
        reason: e.to_string(),
    })?;
    let trimmed = raw.trim();
    if !is_valid_token_format(trimmed) {
        return Err(OverlayError::TokenInvalid {
            path: resolved.display().to_string(),
        });
    }
    Ok(trimmed.to_string())
}

fn resolve_token_path(path: &Path) -> PathBuf {
    if path.is_absolute() || path.exists() {
        return path.to_path_buf();
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut cursor = Some(cwd.as_path());
        while let Some(dir) = cursor {
            let candidate = dir.join(path);
            if candidate.exists() {
                return candidate;
            }
            cursor = dir.parent();
        }
    }
    path.to_path_buf()
}