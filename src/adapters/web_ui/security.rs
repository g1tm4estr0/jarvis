// src/adapters/web_ui/security.rs
use std::fs;
use std::path::{Path, PathBuf};

use axum::http::{header, HeaderMap};

use crate::adapters::web_ui::WebUiError;

pub const HEADER_UI_TOKEN: &str = "x-ui-token";
pub const HEADER_SEC_FETCH_SITE: &str = "sec-fetch-site";
pub const HEADER_SEC_FETCH_MODE: &str = "sec-fetch-mode";
pub const HEADER_SEC_FETCH_USER: &str = "sec-fetch-user";
const MIN_TOKEN_LEN: usize = 32;

#[derive(Debug, Clone)]
pub struct UiSecurityConfig {
    pub port: u16,
    pub expected_token: String,
}

#[derive(Debug, Clone)]
pub struct UiTokenStore {
    path: PathBuf,
    token: String,
}

impl UiTokenStore {
    /// Загружает существующий токен из `data/ui_token` или создаёт новый 256-битный криптостойкий токен.
    pub fn load_or_create(path: impl AsRef<Path>) -> Result<Self, WebUiError> {
        let path_buf = path.as_ref().to_path_buf();
        if path_buf.exists() {
            let raw = fs::read_to_string(&path_buf).map_err(|e| WebUiError::TokenIo {
                path: path_buf.display().to_string(),
                reason: e.to_string(),
            })?;
            let trimmed = raw.trim();
            if is_valid_token_format(trimmed) {
                return Ok(Self {
                    path: path_buf,
                    token: trimmed.to_string(),
                });
            }
        }

        let token = generate_random_hex_token();
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| WebUiError::TokenIo {
                    path: path_buf.display().to_string(),
                    reason: e.to_string(),
                })?;
            }
        }

        let tmp_path = path_buf.with_extension("tmp");
        fs::write(&tmp_path, format!("{token}\n")).map_err(|e| WebUiError::TokenIo {
            path: tmp_path.display().to_string(),
            reason: e.to_string(),
        })?;
        fs::rename(&tmp_path, &path_buf).map_err(|e| WebUiError::TokenIo {
            path: path_buf.display().to_string(),
            reason: e.to_string(),
        })?;

        Ok(Self {
            path: path_buf,
            token,
        })
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn generate_random_hex_token() -> String {
    let hi: u128 = rand::random();
    let lo: u128 = rand::random();
    format!("{hi:032x}{lo:032x}")
}

fn is_valid_token_format(token: &str) -> bool {
    token.len() >= MIN_TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Защита от DNS rebinding (п. 3 `6.5.md`):
/// разрешены только `127.0.0.1:<port>` и `localhost:<port>`.
pub fn verify_host_header(headers: &HeaderMap, expected_port: u16) -> Result<(), WebUiError> {
    let raw_host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .ok_or(WebUiError::ForbiddenHost)?;

    let expected_ip = format!("127.0.0.1:{expected_port}");
    let expected_localhost = format!("localhost:{expected_port}");

    if raw_host == expected_ip || raw_host.eq_ignore_ascii_case(&expected_localhost) {
        Ok(())
    } else {
        Err(WebUiError::ForbiddenHost)
    }
}

/// Проверяет, принадлежит ли `Origin` локальному окну Tauri v2 (`jarvis-overlay.exe`).
pub fn is_tauri_overlay_origin(origin: &str) -> bool {
    origin.eq_ignore_ascii_case("http://tauri.localhost")
        || origin.eq_ignore_ascii_case("https://tauri.localhost")
        || origin.eq_ignore_ascii_case("tauri://localhost")
}

/// Защита `POST /api/*` и `GET /ws` от межсайтовых обращений (п. 3 и п. 5 `6.5.md`):
/// разрешены только `http://127.0.0.1:<port>`, `http://localhost:<port>`
/// и встроенный Origin Tauri v2 (`http://tauri.localhost` / `https://tauri.localhost` / `tauri://localhost`).
pub fn verify_origin_header(headers: &HeaderMap, expected_port: u16) -> Result<(), WebUiError> {
    let raw_origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .ok_or(WebUiError::ForbiddenOrigin)?;

    let expected_ip_origin = format!("http://127.0.0.1:{expected_port}");
    let expected_localhost_origin = format!("http://localhost:{expected_port}");

    if raw_origin.eq_ignore_ascii_case(&expected_ip_origin)
        || raw_origin.eq_ignore_ascii_case(&expected_localhost_origin)
        || is_tauri_overlay_origin(raw_origin)
    {
        Ok(())
    } else {
        Err(WebUiError::ForbiddenOrigin)
    }
}

/// Проверяет, что запрос за главной страницей (`GET /`) не является фоновым `fetch` со стороннего сайта.
/// Разрешает прямую навигацию пользователя в браузере (`same-origin`, `same-site`, `none`, либо `Sec-Fetch-Mode: navigate` + `Sec-Fetch-User: ?1`).
pub fn verify_same_origin_navigation(
    headers: &HeaderMap,
    expected_port: u16,
) -> Result<(), WebUiError> {
    verify_host_header(headers, expected_port)?;
    if let Some(sec_site) = headers
        .get(HEADER_SEC_FETCH_SITE)
        .and_then(|v| v.to_str().ok())
    {
        let normalized = sec_site.trim().to_ascii_lowercase();
        let is_user_top_navigation = headers
            .get(HEADER_SEC_FETCH_MODE)
            .and_then(|v| v.to_str().ok())
            .map(|m| m.trim().eq_ignore_ascii_case("navigate"))
            .unwrap_or(false)
            && headers
                .get(HEADER_SEC_FETCH_USER)
                .and_then(|v| v.to_str().ok())
                .map(|u| u.trim() == "?1")
                .unwrap_or(false);

        if normalized != "same-origin"
            && normalized != "same-site"
            && normalized != "none"
            && !is_user_top_navigation
        {
            return Err(WebUiError::ForbiddenOrigin);
        }
    }
    if headers.contains_key(header::ORIGIN) {
        verify_origin_header(headers, expected_port)?;
    }
    Ok(())
}

/// Проверка локального токена (`X-Ui-Token`, `Authorization: Bearer <token>` или `?token=` для WS).
pub fn verify_ui_token(
    headers: &HeaderMap,
    query_token: Option<&str>,
    expected_token: &str,
) -> Result<(), WebUiError> {
    if expected_token.trim().is_empty() {
        return Err(WebUiError::UnauthorizedToken);
    }

    let candidate = headers
        .get(HEADER_UI_TOKEN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.trim().strip_prefix("Bearer "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| query_token.map(str::trim).filter(|s| !s.is_empty()))
        .ok_or(WebUiError::UnauthorizedToken)?;

    if constant_time_eq(candidate.as_bytes(), expected_token.as_bytes()) {
        Ok(())
    } else {
        Err(WebUiError::UnauthorizedToken)
    }
}

/// Встраивает локальный `ui_token` в `<meta name="jarvis-ui-token" content="...">` при раздаче `index.html`.
pub fn inject_bootstrap_token_into_html(raw_html: &str, token: &str) -> String {
    let meta_tag = format!(r#"<meta name="jarvis-ui-token" content="{token}" />"#);
    let placeholder = r#"<meta name="jarvis-ui-token" content="" />"#;
    if raw_html.contains(placeholder) {
        return raw_html.replacen(placeholder, &meta_tag, 1);
    }
    if let Some(head_close) = raw_html.find("</head>") {
        let mut out = String::with_capacity(raw_html.len() + meta_tag.len() + 8);
        out.push_str(&raw_html[..head_close]);
        out.push_str("    ");
        out.push_str(&meta_tag);
        out.push('\n');
        out.push_str(&raw_html[head_close..]);
        return out;
    }
    format!("{meta_tag}\n{raw_html}")
}