// overlay/src-tauri/src/commands.rs
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::{
    read_local_ui_token, OverlayBootstrapPayload, OverlayConfig, OverlayUiStateSummary,
};

pub const BACKOFF_INITIAL_MS: u64 = 500;
pub const BACKOFF_MAX_MS: u64 = 8_000;

/// Вычисляет задержку экспоненциального переподключения к `jarvis.exe` (п. 5 `6.5.md`).
pub fn compute_backoff_delay_ms(attempt: u32) -> u64 {
    if attempt == 0 {
        return BACKOFF_INITIAL_MS;
    }
    let mut delay = BACKOFF_INITIAL_MS as f64;
    for _ in 0..attempt.min(16) {
        delay = (delay * 1.7).round().min(BACKOFF_MAX_MS as f64);
    }
    (delay as u64).clamp(BACKOFF_INITIAL_MS, BACKOFF_MAX_MS)
}

/// Состояние процесса оверлея, управляемое Tauri.
pub struct OverlayRuntimeState {
    pub config: OverlayConfig,
    pub opaque_fallback: bool,
    pub click_through_enabled: AtomicBool,
    pub manual_interactive_pin: AtomicBool,
    pub backend_connected: AtomicBool,
    pub last_token: Mutex<Option<String>>,
}

impl OverlayRuntimeState {
    pub fn new(config: OverlayConfig, opaque_fallback: bool) -> Self {
        Self {
            config,
            opaque_fallback,
            click_through_enabled: AtomicBool::new(true),
            manual_interactive_pin: AtomicBool::new(false),
            backend_connected: AtomicBool::new(false),
            last_token: Mutex::new(None),
        }
    }

    pub fn is_click_through(&self) -> bool {
        self.click_through_enabled.load(Ordering::SeqCst)
    }

    pub fn is_manual_pin(&self) -> bool {
        self.manual_interactive_pin.load(Ordering::SeqCst)
    }

    pub fn is_backend_connected(&self) -> bool {
        self.backend_connected.load(Ordering::SeqCst)
    }

    /// Читает актуальный токен из `data/ui_token` (при перезапуске `jarvis.exe` перечитывает с диска).
    pub fn load_or_refresh_token(&self) -> Result<String, String> {
        match read_local_ui_token(&self.config.token_path) {
            Ok(token) => {
                if let Ok(mut guard) = self.last_token.lock() {
                    *guard = Some(token.clone());
                }
                Ok(token)
            }
            Err(err) => {
                if let Ok(guard) = self.last_token.lock() {
                    if let Some(cached) = guard.as_ref() {
                        return Ok(cached.clone());
                    }
                }
                Err(err.to_string())
            }
        }
    }

    /// Собирает снимок `OverlayBootstrapPayload`.
    pub fn build_bootstrap_payload(&self) -> Result<OverlayBootstrapPayload, String> {
        let ui_token = self.load_or_refresh_token().unwrap_or_default();
        let initial_click_through =
            !ui_token.is_empty() && !self.is_manual_pin() && self.is_click_through();
        Ok(OverlayBootstrapPayload {
            api_base_url: self.config.api_base_url.clone(),
            ws_url: self.config.ws_url.clone(),
            ui_token,
            opaque_fallback: self.opaque_fallback,
            initial_click_through,
        })
    }

    /// Применяет вычисленное значение `click_through` с учётом ручного пина `Alt+J`.
    pub fn apply_state_summary(&self, summary: &OverlayUiStateSummary) -> bool {
        self.backend_connected
            .store(summary.backend_connected, Ordering::SeqCst);
        let ignore_cursor = if self.is_manual_pin() {
            false
        } else {
            summary.should_ignore_cursor_events()
        };
        self.click_through_enabled
            .store(ignore_cursor, Ordering::SeqCst);
        ignore_cursor
    }
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn get_overlay_bootstrap(
    state: tauri::State<'_, OverlayRuntimeState>,
) -> Result<OverlayBootstrapPayload, String> {
    state.build_bootstrap_payload()
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn set_overlay_interactive(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, OverlayRuntimeState>,
    interactive: bool,
) -> Result<bool, String> {
    state
        .manual_interactive_pin
        .store(interactive, Ordering::SeqCst);
    let ignore_cursor = !interactive;
    window
        .set_ignore_cursor_events(ignore_cursor)
        .map_err(|e| format!("не удалось переключить click-through: {e}"))?;
    state
        .click_through_enabled
        .store(ignore_cursor, Ordering::SeqCst);
    Ok(ignore_cursor)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn sync_interactivity_from_state(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, OverlayRuntimeState>,
    summary: OverlayUiStateSummary,
) -> Result<bool, String> {
    let ignore_cursor = state.apply_state_summary(&summary);
    window
        .set_ignore_cursor_events(ignore_cursor)
        .map_err(|e| format!("не удалось обновить click-through по состоянию: {e}"))?;
    Ok(ignore_cursor)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn report_connection_state(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, OverlayRuntimeState>,
    connected: bool,
) -> Result<(), String> {
    state.backend_connected.store(connected, Ordering::SeqCst);
    if !connected {
        let _ = window.set_ignore_cursor_events(false);
        state.click_through_enabled.store(false, Ordering::SeqCst);
    }
    Ok(())
}