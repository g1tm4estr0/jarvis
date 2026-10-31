// overlay/src-tauri/tests/overlay_preflight_and_state_tests.rs
use std::fs;
use std::path::PathBuf;

use jarvis_overlay::{
    compute_backoff_delay_ms, evaluate_dwm_transparency, evaluate_webview2_candidates,
    read_local_ui_token, OverlayConfig, OverlayError, OverlayRuntimeState, OverlayUiStateSummary,
    WebView2RuntimeStatus, BACKOFF_INITIAL_MS, BACKOFF_MAX_MS, WEBVIEW2_INSTALL_INSTRUCTIONS_RU,
};

fn unique_temp_token_path(prefix: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    path.push(format!("{prefix}_{}_{nanos}.token", std::process::id()));
    path
}

#[test]
fn test_webview2_missing_diagnosed_with_clear_instructions() {
    // 1. В реестре нет ключей или стоит заглушка "0.0.0.0"
    let candidates = vec![
        ("HKLM\\WOW6432Node\\WebView2", None),
        ("HKLM\\WebView2", Some("0.0.0.0".to_string())),
        ("HKCU\\WebView2", Some("   ".to_string())),
    ];
    let status = evaluate_webview2_candidates(None, &candidates);
    assert!(!status.is_installed());
    match status {
        WebView2RuntimeStatus::Missing { instructions } => {
            assert!(instructions.contains("Microsoft Edge WebView2 Runtime"));
            assert!(instructions.contains("MicrosoftEdgeWebview2Setup.exe"));
            assert!(instructions.contains("http://127.0.0.1:8765"));
            assert_eq!(instructions, WEBVIEW2_INSTALL_INSTRUCTIONS_RU);
        }
        WebView2RuntimeStatus::Installed { .. } => panic!("ожидался статус Missing"),
    }

    // 2. Явная симуляция отсутствия через переменную окружения
    let status_override = evaluate_webview2_candidates(
        Some("missing"),
        &[("HKLM\\WebView2", Some("130.0.2849.56".to_string()))],
    );
    assert!(!status_override.is_installed());

    // 3. Валидная версия в реестре
    let status_ok = evaluate_webview2_candidates(
        None,
        &[
            ("HKLM\\WOW6432Node\\WebView2", None),
            ("HKCU\\WebView2", Some("130.0.2849.56".to_string())),
        ],
    );
    assert_eq!(
        status_ok,
        WebView2RuntimeStatus::Installed {
            version: "130.0.2849.56".to_string(),
            source: "HKCU\\WebView2".to_string(),
        }
    );
}

#[test]
fn test_dwm_disabled_or_no_transparency_switches_to_opaque_fallback() {
    // Обычный режим Windows 10 с включённым DWM и прозрачностью темы
    let normal = evaluate_dwm_transparency(true, true, false);
    assert!(normal.composition_enabled);
    assert!(normal.transparency_allowed);
    assert!(!normal.use_opaque_fallback);

    // DWM отключён — оверлей переходит в непрозрачный режим, а не падает
    let dwm_off = evaluate_dwm_transparency(false, true, false);
    assert!(!dwm_off.composition_enabled);
    assert!(dwm_off.use_opaque_fallback);

    // Тема Windows 10 без прозрачности (EnableTransparency = 0)
    let theme_opaque = evaluate_dwm_transparency(true, false, false);
    assert!(!theme_opaque.transparency_allowed);
    assert!(theme_opaque.use_opaque_fallback);

    // Принудительный флаг force_opaque в конфигурации
    let forced = evaluate_dwm_transparency(true, true, true);
    assert!(forced.use_opaque_fallback);
}

#[test]
fn test_click_through_interactivity_transitions_by_state() {
    // 1. Standby, соединение активно, запросов и подтверждений нет -> click-through ВКЛЮЧЁН (true)
    let standby = OverlayUiStateSummary::default();
    assert!(standby.should_ignore_cursor_events());

    // 2. Появилась карточка ApprovalRequested -> click-through ВЫКЛЮЧЕН (false), кнопки кликабельны
    let with_approval = OverlayUiStateSummary {
        pending_approvals_count: 1,
        ..OverlayUiStateSummary::default()
    };
    assert!(!with_approval.should_ignore_cursor_events());

    // 3. Активный запрос (нужна кнопка «Стоп») -> click-through ВЫКЛЮЧЕН (false)
    let active_req = OverlayUiStateSummary {
        has_active_request: true,
        ..OverlayUiStateSummary::default()
    };
    assert!(!active_req.should_ignore_cursor_events());

    // 4. Состояния голоса после wake / генерация / озвучка / ошибка микрофона -> интерактивно (false)
    for interactive_voice_state in [
        "WakeConfirmed",
        "CapturingQuery",
        "Finalizing",
        "Thinking",
        "Speaking",
        "Training",
        "DeviceError",
    ] {
        let s = OverlayUiStateSummary {
            voice_state: interactive_voice_state.to_string(),
            ..OverlayUiStateSummary::default()
        };
        assert!(
            !s.should_ignore_cursor_events(),
            "состояние {interactive_voice_state} должно быть интерактивным"
        );
    }

    // 5. Потеряна связь с jarvis.exe -> плашка «Нет связи» и кнопка «Повторить» интерактивны (false)
    let disconnected = OverlayUiStateSummary {
        backend_connected: false,
        ..OverlayUiStateSummary::default()
    };
    assert!(!disconnected.should_ignore_cursor_events());
}

#[test]
fn test_overlay_runtime_reloads_token_and_computes_backoff_on_jarvis_restart() {
    // Проверка экспоненциального backoff с потолком 8000 мс
    let d0 = compute_backoff_delay_ms(0);
    let d1 = compute_backoff_delay_ms(1);
    let d2 = compute_backoff_delay_ms(2);
    let d10 = compute_backoff_delay_ms(10);
    assert_eq!(d0, BACKOFF_INITIAL_MS);
    assert!(d1 > d0);
    assert!(d2 > d1);
    assert_eq!(d10, BACKOFF_MAX_MS);

    let token_path = unique_temp_token_path("jarvis_overlay_restart");
    let cfg = OverlayConfig {
        api_base_url: "http://127.0.0.1:8765".to_string(),
        ws_url: "ws://127.0.0.1:8765/ws".to_string(),
        token_path: token_path.clone(),
        force_opaque: false,
    };
    let runtime = OverlayRuntimeState::new(cfg, true);

    // Сценарий 1: jarvis.exe ещё не запущен, файла токена нет — bootstrap не падает
    let boot_initial = runtime.build_bootstrap_payload().expect("bootstrap ok");
    assert_eq!(boot_initial.ui_token, "");
    assert!(boot_initial.opaque_fallback);
    assert!(!boot_initial.initial_click_through);

    // Сценарий 2: jarvis.exe запустился и записал первый токен
    let token_v1 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    fs::write(&token_path, format!("{token_v1}\n")).expect("write token v1");
    let boot_v1 = runtime.build_bootstrap_payload().expect("bootstrap v1");
    assert_eq!(boot_v1.ui_token, token_v1);

    // Сценарий 3: jarvis.exe перезапустился с новым токеном — оверлей подхватывает новый токен при переподключении
    let token_v2 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    fs::write(&token_path, format!("{token_v2}\n")).expect("write token v2");
    let boot_v2 = runtime.build_bootstrap_payload().expect("bootstrap v2");
    assert_eq!(boot_v2.ui_token, token_v2);

    // Сценарий 4: некорректный короткий токен отвергается `read_local_ui_token`
    fs::write(&token_path, "short_invalid\n").expect("write invalid token");
    let err = read_local_ui_token(&token_path).expect_err("short token must fail");
    assert!(matches!(err, OverlayError::TokenInvalid { .. }));

    let _ = fs::remove_file(&token_path);
}