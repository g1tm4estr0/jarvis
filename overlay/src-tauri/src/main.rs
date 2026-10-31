// overlay/src-tauri/src/main.rs
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use jarvis_overlay::{
    report_missing_webview2_to_user, run_preflight_diagnostics, OverlayConfig, OverlayError,
    OverlayRuntimeState,
};

fn main() {
    let config = OverlayConfig::from_env();

    let preflight = match run_preflight_diagnostics(config.force_opaque) {
        Ok(report) => report,
        Err(OverlayError::WebView2Missing { instructions }) => {
            report_missing_webview2_to_user(&instructions);
            std::process::exit(2);
        }
        Err(err) => {
            eprintln!("[jarvis-overlay] ошибка инициализации: {err}");
            std::process::exit(1);
        }
    };

    let runtime_state = OverlayRuntimeState::new(config, preflight.dwm.use_opaque_fallback);

    #[cfg(feature = "gui")]
    {
        run_tauri_app(runtime_state);
    }

    #[cfg(not(feature = "gui"))]
    {
        let payload = runtime_state
            .build_bootstrap_payload()
            .unwrap_or_else(|e| panic!("bootstrap error: {e}"));
        println!(
            "jarvis-overlay (headless profile): api={}, ws={}, opaque_fallback={}, token_loaded={}",
            payload.api_base_url,
            payload.ws_url,
            payload.opaque_fallback,
            !payload.ui_token.is_empty()
        );
    }
}

#[cfg(feature = "gui")]
fn run_tauri_app(runtime_state: OverlayRuntimeState) {
    use tauri::Manager;

    let opaque_fallback = runtime_state.opaque_fallback;

    let app_result = tauri::Builder::default()
        .manage(runtime_state)
        .invoke_handler(tauri::generate_handler![
            jarvis_overlay::get_overlay_bootstrap,
            jarvis_overlay::set_overlay_interactive,
            jarvis_overlay::sync_interactivity_from_state,
            jarvis_overlay::report_connection_state,
        ])
        .setup(move |app| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_always_on_top(true);
                let _ = window.set_skip_taskbar(true);
                let _ = window.set_decorations(false);
                let _ = window.set_ignore_cursor_events(false);
                if opaque_fallback {
                    let _ = window.show();
                }

                #[cfg(windows)]
                spawn_windows_hotkey_listener(app.handle().clone());
            }
            Ok(())
        })
        .run(tauri::generate_context!());

    if let Err(err) = app_result {
        eprintln!("[jarvis-overlay] фатальная ошибка рантайма Tauri: {err}");
        std::process::exit(1);
    }
}

/// Регистрирует глобальные горячие клавиши Windows `Alt + J` (и `F8`) для переключения
/// режима «Сквозной / Интерактивный (Ручной)» даже тогда, когда оверлей пропускает клики.
#[cfg(all(feature = "gui", windows))]
fn spawn_windows_hotkey_listener(app_handle: tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    use tauri::Manager;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_ALT, MOD_NOREPEAT, VK_F8,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    const HOTKEY_ALT_J: i32 = 1001;
    const HOTKEY_F8: i32 = 1002;
    const VK_J: u32 = 0x4A;

    std::thread::spawn(move || {
        // SAFETY: регистрация глобальных хоткеев для текущего потока ОС без привязки к HWND.
        unsafe {
            let _ = RegisterHotKey(
                std::ptr::null_mut(),
                HOTKEY_ALT_J,
                MOD_ALT | MOD_NOREPEAT,
                VK_J,
            );
            let _ = RegisterHotKey(
                std::ptr::null_mut(),
                HOTKEY_F8,
                MOD_NOREPEAT,
                VK_F8 as u32,
            );
        }
        eprintln!("[jarvis-overlay] Глобальный хоткей активен: нажмите Alt+J (или F8) для переключения Интерактивного/Сквозного режима.");

        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: стандартный цикл выборки сообщений потока Win32.
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            if msg.message == WM_HOTKEY {
                if let Some(window) = app_handle.get_webview_window("main") {
                    let state = app_handle.state::<OverlayRuntimeState>();
                    let next_pin = !state.manual_interactive_pin.load(Ordering::SeqCst);
                    state
                        .manual_interactive_pin
                        .store(next_pin, Ordering::SeqCst);

                    let ignore_cursor = !next_pin;
                    let _ = window.set_ignore_cursor_events(ignore_cursor);
                    state
                        .click_through_enabled
                        .store(ignore_cursor, Ordering::SeqCst);

                    let js = format!(
                        "window.__JARVIS_OVERLAY__ && window.__JARVIS_OVERLAY__.onExternalManualPinChanged({});",
                        if next_pin { "true" } else { "false" }
                    );
                    let _ = window.eval(&js);
                }
            }
        }
    });
}