// overlay/src-tauri/src/commands.rs
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use tauri::{State, WebviewWindow};

use crate::{OverlayBootstrapPayload, OverlayConfig, OverlayUiStateSummary};

/// Состояние процесса оверлея, управляемое Tauri.
pub struct OverlayRuntimeState {
    pub config: OverlayConfig,
    pub opaque_fallback: bool,
    pub click_through_enabled: AtomicBool,
    pub backend_connected: AtomicBool,
    pub last_token: Mutex<Option<String>>,
}

impl OverlayRuntimeState {
    pub fn new(config: OverlayConfig, opaque_fallback: bool) -> Self;
    pub fn is_click_through(&self) -> bool;
}

/// IPC-команда: возвращает `OverlayBootstrapPayload` (URL `jarvis.exe`, свежий токен из `data/ui_token`, флаг `opaque_fallback`).
#[tauri::command]
pub fn get_overlay_bootstrap(
    state: State<'_, OverlayRuntimeState>,
) -> Result<OverlayBootstrapPayload, String>;

/// IPC-команда: явно переключает интерактивность окна (`interactive = true` -> клики работают; `false` -> click-through).
#[tauri::command]
pub fn set_overlay_interactive(
    window: WebviewWindow,
    state: State<'_, OverlayRuntimeState>,
    interactive: bool,
) -> Result<bool, String>;

/// IPC-команда: синхронизирует `click-through` по текущему `OverlayUiStateSummary`.
#[tauri::command]
pub fn sync_interactivity_from_state(
    window: WebviewWindow,
    state: State<'_, OverlayRuntimeState>,
    summary: OverlayUiStateSummary,
) -> Result<bool, String>;

/// IPC-команда: уведомляет процесс оверлея о смене статуса связи с `jarvis.exe`.
#[tauri::command]
pub fn report_connection_state(
    window: WebviewWindow,
    state: State<'_, OverlayRuntimeState>,
    connected: bool,
) -> Result<(), String>;