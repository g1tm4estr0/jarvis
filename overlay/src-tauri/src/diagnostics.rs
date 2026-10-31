// overlay/src-tauri/src/diagnostics.rs
use serde::{Deserialize, Serialize};

use crate::OverlayError;

/// Понятная инструкция для владельца при отсутствии Microsoft Edge WebView2 Runtime (п. 5 `6.5.md`).
pub const WEBVIEW2_INSTALL_INSTRUCTIONS_RU: &str = concat!(
    "Для работы jarvis-overlay.exe требуется Microsoft Edge WebView2 Runtime.\n",
    "1. Скачайте официальный установщик Evergreen Bootstrapper:\n",
    "   https://go.microsoft.com/fwlink/p/?LinkId=2124703\n",
    "2. Запустите MicrosoftEdgeWebview2Setup.exe от имени пользователя или администратора.\n",
    "3. После завершения установки перезапустите jarvis-overlay.exe.\n",
    "Пока оверлей не запущен, вы можете полноценно пользоваться Jarvis в браузере: http://127.0.0.1:8765"
);

/// Статус наличия Microsoft Edge WebView2 Runtime в системе (п. 5 `6.5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WebView2RuntimeStatus {
    Installed { version: String, source: String },
    Missing { instructions: String },
}

impl WebView2RuntimeStatus {
    pub fn is_installed(&self) -> bool {
        matches!(self, Self::Installed { .. })
    }
}

/// Статус поддержки прозрачности окон DWM / темы Windows 10 (п. 5 `6.5.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DwmTransparencyStatus {
    pub composition_enabled: bool,
    pub transparency_allowed: bool,
    pub use_opaque_fallback: bool,
}

/// Итоговый отчёт pre-flight диагностики до создания окна WebView.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayPreflightReport {
    pub webview2: WebView2RuntimeStatus,
    pub dwm: DwmTransparencyStatus,
}

/// Чистая функция проверки кандидатов версий WebView2 (из переменных окружения или веток реестра Windows).
/// Валидная версия в реестре (`pv`) должна быть непустой и отличной от `"0.0.0.0"`.
pub fn evaluate_webview2_candidates(
    env_override: Option<&str>,
    registry_versions: &[(&str, Option<String>)],
) -> WebView2RuntimeStatus {
    if let Some(raw_override) = env_override {
        let trimmed = raw_override.trim();
        if trimmed.eq_ignore_ascii_case("missing") || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
            return WebView2RuntimeStatus::Missing {
                instructions: WEBVIEW2_INSTALL_INSTRUCTIONS_RU.to_string(),
            };
        }
        if is_valid_webview2_version(trimmed) {
            return WebView2RuntimeStatus::Installed {
                version: trimmed.to_string(),
                source: "env:JARVIS_WEBVIEW2_OVERRIDE".to_string(),
            };
        }
    }

    for (source_label, maybe_ver) in registry_versions {
        if let Some(ver) = maybe_ver {
            let trimmed = ver.trim();
            if is_valid_webview2_version(trimmed) {
                return WebView2RuntimeStatus::Installed {
                    version: trimmed.to_string(),
                    source: (*source_label).to_string(),
                };
            }
        }
    }

    WebView2RuntimeStatus::Missing {
        instructions: WEBVIEW2_INSTALL_INSTRUCTIONS_RU.to_string(),
    }
}

fn is_valid_webview2_version(ver: &str) -> bool {
    !ver.is_empty()
        && ver != "0.0.0.0"
        && ver.chars().any(|c| c.is_ascii_digit() && c != '0')
}

/// Чистая функция вычисления режима прозрачности/непрозрачного fallback по состоянию DWM и темы.
/// Если DWM отключён, тема запрещает прозрачность или задан `force_opaque`, оверлей переключается
/// в непрозрачный режим (`use_opaque_fallback = true`), а не падает.
pub fn evaluate_dwm_transparency(
    composition_enabled: bool,
    transparency_allowed: bool,
    force_opaque: bool,
) -> DwmTransparencyStatus {
    let use_opaque_fallback = force_opaque || !composition_enabled || !transparency_allowed;
    DwmTransparencyStatus {
        composition_enabled,
        transparency_allowed,
        use_opaque_fallback,
    }
}

/// Проверяет наличие WebView2 Runtime до создания WebView (реестр Windows + `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER`).
pub fn check_webview2_runtime() -> WebView2RuntimeStatus {
    let test_override = std::env::var("JARVIS_WEBVIEW2_OVERRIDE").ok();
    let exe_folder_override = std::env::var("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER")
        .ok()
        .filter(|p| std::path::Path::new(p.trim()).exists())
        .map(|p| format!("1.0.0-fixed({p})"));

    let mut candidates: Vec<(&str, Option<String>)> = Vec::new();
    if exe_folder_override.is_some() {
        candidates.push(("env:WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", exe_folder_override));
    }

    #[cfg(windows)]
    {
        for (label, hive, subkey) in [
            (
                "HKLM\\WOW6432Node\\WebView2",
                windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE,
                "SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
            ),
            (
                "HKLM\\WebView2",
                windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE,
                "SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
            ),
            (
                "HKCU\\WebView2",
                windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
                "Software\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
            ),
        ] {
            candidates.push((label, read_registry_sz_value(hive, subkey, "pv")));
        }
    }

    #[cfg(not(windows))]
    {
        if test_override.is_none() && candidates.is_empty() {
            candidates.push(("non-windows-host", Some("120.0.0.0".to_string())));
        }
    }

    evaluate_webview2_candidates(test_override.as_deref(), &candidates)
}

/// Проверяет состояние DWM (`DwmIsCompositionEnabled`) и настройки прозрачности темы Windows 10 (`EnableTransparency`).
pub fn check_dwm_transparency(force_opaque: bool) -> DwmTransparencyStatus {
    if let Ok(sim) = std::env::var("JARVIS_DWM_OVERRIDE") {
        let norm = sim.trim().to_ascii_lowercase();
        if norm == "off" || norm == "disabled" || norm == "0" {
            return evaluate_dwm_transparency(false, false, force_opaque);
        }
        if norm == "no_transparency" {
            return evaluate_dwm_transparency(true, false, force_opaque);
        }
        if norm == "on" || norm == "enabled" || norm == "1" {
            return evaluate_dwm_transparency(true, true, force_opaque);
        }
    }

    #[cfg(windows)]
    {
        let composition_enabled = query_dwm_composition_enabled();
        let transparency_allowed = query_personalize_transparency_enabled();
        evaluate_dwm_transparency(composition_enabled, transparency_allowed, force_opaque)
    }

    #[cfg(not(windows))]
    {
        evaluate_dwm_transparency(true, true, force_opaque)
    }
}

/// Выполняет полную pre-flight проверку перед созданием окна Tauri.
pub fn run_preflight_diagnostics(force_opaque: bool) -> Result<OverlayPreflightReport, OverlayError> {
    let webview2 = check_webview2_runtime();
    if let WebView2RuntimeStatus::Missing { instructions } = webview2 {
        return Err(OverlayError::WebView2Missing { instructions });
    }
    let dwm = check_dwm_transparency(force_opaque);
    Ok(OverlayPreflightReport { webview2, dwm })
}

/// Сообщает пользователю об отсутствии WebView2 Runtime (вывод в stderr и нативное окно MessageBoxW на Windows).
pub fn report_missing_webview2_to_user(instructions: &str) {
    eprintln!("[jarvis-overlay] ОШИБКА ЗАПУСКА:\n{instructions}");

    #[cfg(windows)]
    {
        if std::env::var("JARVIS_SUPPRESS_MESSAGEBOX").is_err() {
            show_windows_error_box("Jarvis Overlay — отсутствует WebView2 Runtime", instructions);
        }
    }
}

#[cfg(windows)]
fn read_registry_sz_value(
    hive: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: &str,
) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, KEY_READ, REG_SZ,
    };

    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = std::ptr::null_mut();

    // SAFETY: стандартный вызов Win32 RegOpenKeyExW с нуль-терминированной UTF-16 строкой и локальным указателем.
    let status = unsafe { RegOpenKeyExW(hive, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return None;
    }

    let mut data_type: u32 = 0;
    let mut buf = vec![0u16; 128];
    let mut byte_len: u32 = (buf.len() * std::mem::size_of::<u16>()) as u32;

    // SAFETY: буфер `buf` выделен на стеке/куче достаточного размера, `hkey` закрывается сразу после чтения.
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            value_w.as_ptr(),
            std::ptr::null(),
            &mut data_type,
            buf.as_mut_ptr() as *mut u8,
            &mut byte_len,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }

    if query_status != ERROR_SUCCESS || data_type != REG_SZ {
        return None;
    }

    let u16_len = (byte_len as usize) / 2;
    let slice = &buf[..u16_len.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

#[cfg(windows)]
fn query_dwm_composition_enabled() -> bool {
    use windows_sys::Win32::Graphics::Dwm::DwmIsCompositionEnabled;
    let mut enabled: i32 = 0;
    // SAFETY: передаём валидный указатель на локальную переменную `BOOL` (`i32`).
    let hr = unsafe { DwmIsCompositionEnabled(&mut enabled) };
    hr == 0 && enabled != 0
}

#[cfg(windows)]
fn query_personalize_transparency_enabled() -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };

    let subkey = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = "EnableTransparency"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey = std::ptr::null_mut();

    // SAFETY: чтение пользовательского ключа реестра HKCU.
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return true;
    }

    let mut data_type: u32 = 0;
    let mut dword_val: u32 = 1;
    let mut byte_len: u32 = std::mem::size_of::<u32>() as u32;

    // SAFETY: чтение 4-байтового DWORD в `dword_val`.
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null(),
            &mut data_type,
            &mut dword_val as *mut u32 as *mut u8,
            &mut byte_len,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }

    if query_status != ERROR_SUCCESS || data_type != REG_DWORD {
        return true;
    }
    dword_val != 0
}

#[cfg(windows)]
fn show_windows_error_box(title: &str, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let msg_w: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: модальное информационное окно без родительского HWND с нуль-терминированными UTF-16 строками.
    unsafe {
        MessageBoxW(std::ptr::null_mut(), msg_w.as_ptr(), title_w.as_ptr(), MB_OK | MB_ICONERROR);
    }
}