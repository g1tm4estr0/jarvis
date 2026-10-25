// src/web/privacy.rs
use std::sync::Mutex;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::web::types::{ts_serde, LookupPrivacyContext, WebError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivacyViolationKind {
    SecretOrTokenDetected,
    LocalFilePathDetected,
    PrivateNetworkTargetDetected,
    UnapprovedPersonalWikiData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundSearchAuditRecord {
    #[serde(with = "ts_serde")]
    pub timestamp: Timestamp,
    pub provider_target: String,
    pub query_sha256: String,
    pub masked_query_preview: String,
    pub allowed: bool,
    pub violation_kind: Option<PrivacyViolationKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedOutboundQuery {
    pub sanitized_query: String,
    pub query_sha256: String,
    pub masked_preview: String,
}

pub struct OutboundPrivacyGuard {
    known_secrets: Vec<String>,
    forbidden_personal_markers: Vec<String>,
    audit_log: Mutex<Vec<OutboundSearchAuditRecord>>,
    max_audit_entries: usize,
}

impl OutboundPrivacyGuard {
    pub fn new(known_secrets: Vec<String>, forbidden_personal_markers: Vec<String>) -> Self {
        let cleaned_secrets = known_secrets
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() >= 4)
            .collect();
        let cleaned_markers = forbidden_personal_markers
            .into_iter()
            .map(|m| m.trim().to_lowercase())
            .filter(|m| !m.is_empty())
            .collect();

        Self {
            known_secrets: cleaned_secrets,
            forbidden_personal_markers: cleaned_markers,
            audit_log: Mutex::new(Vec::new()),
            max_audit_entries: 256,
        }
    }

    pub fn validate_query(
        &self,
        raw_query: &str,
        context: &LookupPrivacyContext,
        provider_target: &str,
    ) -> Result<ValidatedOutboundQuery, WebError> {
        let normalized_ws = raw_query.split_whitespace().collect::<Vec<_>>().join(" ");

        if normalized_ws.is_empty() {
            return Err(WebError::EmptyQuery);
        }

        let query_sha256 = sha256_hex(&normalized_ws);
        let masked_preview = build_masked_preview(&normalized_ws, &self.known_secrets);

        if context.redact_local_paths_and_secrets {
            if self.contains_secret_or_token(&normalized_ws) {
                self.record_audit(
                    provider_target,
                    &query_sha256,
                    &masked_preview,
                    false,
                    Some(PrivacyViolationKind::SecretOrTokenDetected),
                );
                tracing::warn!(
                    target: "jarvis::web::privacy",
                    provider = provider_target,
                    query_sha256 = %query_sha256,
                    "исходящий поисковый запрос заблокирован: обнаружен секрет или токен"
                );
                return Err(WebError::PrivacyViolation {
                    reason: "обнаружен секрет, пароль или API-токен в поисковом запросе"
                        .to_string(),
                });
            }

            if contains_local_filesystem_path(&normalized_ws) {
                self.record_audit(
                    provider_target,
                    &query_sha256,
                    &masked_preview,
                    false,
                    Some(PrivacyViolationKind::LocalFilePathDetected),
                );
                tracing::warn!(
                    target: "jarvis::web::privacy",
                    provider = provider_target,
                    query_sha256 = %query_sha256,
                    "исходящий поисковый запрос заблокирован: обнаружен локальный путь ФС"
                );
                return Err(WebError::PrivacyViolation {
                    reason: "обнаружен локальный путь файловой системы в публичном запросе"
                        .to_string(),
                });
            }

            if contains_private_network_credential_or_host(&normalized_ws) {
                self.record_audit(
                    provider_target,
                    &query_sha256,
                    &masked_preview,
                    false,
                    Some(PrivacyViolationKind::PrivateNetworkTargetDetected),
                );
                tracing::warn!(
                    target: "jarvis::web::privacy",
                    provider = provider_target,
                    query_sha256 = %query_sha256,
                    "исходящий поисковый запрос заблокирован: обнаружен внутренний сетевой адрес/учётные данные"
                );
                return Err(WebError::PrivacyViolation {
                    reason:
                        "обнаружены учётные данные URL или внутренний адрес в поисковом запросе"
                            .to_string(),
                });
            }
        }

        if !context.allow_personal_wiki_details {
            if let Some(marker) = self.contains_unapproved_personal_wiki_data(
                &normalized_ws,
                &context.approved_personal_terms,
            ) {
                self.record_audit(
                    provider_target,
                    &query_sha256,
                    &masked_preview,
                    false,
                    Some(PrivacyViolationKind::UnapprovedPersonalWikiData),
                );
                tracing::warn!(
                    target: "jarvis::web::privacy",
                    provider = provider_target,
                    query_sha256 = %query_sha256,
                    "исходящий поисковый запрос заблокирован: неразрешённые персональные данные Wiki ({})",
                    marker
                );
                return Err(WebError::PrivacyViolation {
                    reason:
                        "попытка отправить приватные данные из личной памяти Wiki без разрешения"
                            .to_string(),
                });
            }
        }

        self.record_audit(provider_target, &query_sha256, &masked_preview, true, None);
        tracing::info!(
            target: "jarvis::web::privacy",
            provider = provider_target,
            query_sha256 = %query_sha256,
            preview = %masked_preview,
            "разрешено внешнее поисковое обращение"
        );

        Ok(ValidatedOutboundQuery {
            sanitized_query: normalized_ws,
            query_sha256,
            masked_preview,
        })
    }

    pub fn recent_audit_records(&self) -> Vec<OutboundSearchAuditRecord> {
        let guard = self.audit_log.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    }

    fn record_audit(
        &self,
        provider_target: &str,
        query_sha256: &str,
        masked_query_preview: &str,
        allowed: bool,
        violation_kind: Option<PrivacyViolationKind>,
    ) {
        let mut guard = self.audit_log.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= self.max_audit_entries {
            guard.remove(0);
        }
        guard.push(OutboundSearchAuditRecord {
            timestamp: Timestamp::now(),
            provider_target: provider_target.to_string(),
            query_sha256: query_sha256.to_string(),
            masked_query_preview: masked_query_preview.to_string(),
            allowed,
            violation_kind,
        });
    }

    fn contains_secret_or_token(&self, query: &str) -> bool {
        for secret in &self.known_secrets {
            if query.contains(secret) {
                return true;
            }
        }

        let lower = query.to_ascii_lowercase();
        let token_prefixes = [
            "sk-",
            "ghp_",
            "gho_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "glpat-",
            "ai_key=",
            "api_key=",
            "apikey=",
            "password=",
            "passwd=",
            "secret=",
            "authorization: bearer ",
            "bearer eyj",
            "-----begin private key-----",
        ];
        if token_prefixes.iter().any(|p| lower.contains(p)) {
            return true;
        }

        for token in query.split_whitespace() {
            if let Some((left, right)) = token.split_once(':') {
                if left.len() >= 7
                    && left.chars().all(|c| c.is_ascii_digit())
                    && right.len() >= 25
                    && right
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    return true;
                }
            }
        }

        false
    }

    fn contains_unapproved_personal_wiki_data(
        &self,
        query: &str,
        approved_terms: &[String],
    ) -> Option<&'static str> {
        let lower = query.to_lowercase();

        let builtin_wiki_markers: &[(&str, &'static str)] = &[
            ("wiki://private", "wiki://private"),
            ("[private_claim]", "private_claim_tag"),
            ("sensitivity:private", "sensitivity_private"),
            ("sensitivity:secret", "sensitivity_secret"),
            ("личные паспортные данные", "passport_marker"),
            ("номер карты", "card_number_marker"),
        ];

        for (pattern, label) in builtin_wiki_markers {
            if lower.contains(pattern) {
                return Some(label);
            }
        }

        for marker in &self.forbidden_personal_markers {
            let is_approved = approved_terms.iter().any(|approved| {
                approved.trim().eq_ignore_ascii_case(marker)
                    || approved.to_lowercase() == *marker
            });
            if !is_approved && lower.contains(marker) {
                return Some("custom_personal_wiki_marker");
            }
        }

        None
    }
}

fn contains_local_filesystem_path(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    if lower.contains("c:\\users\\")
        || lower.contains("d:\\users\\")
        || lower.contains("c:/users/")
        || lower.contains("\\appdata\\local\\")
        || lower.contains("\\appdata\\roaming\\")
        || lower.contains("/home/")
        || lower.contains("file:///")
    {
        return true;
    }

    let bytes = query.as_bytes();
    for i in 0..bytes.len().saturating_sub(2) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'"';
            if prev_ok {
                return true;
            }
        }
    }

    false
}

fn contains_private_network_credential_or_host(query: &str) -> bool {
    for token in query.split_whitespace() {
        if (token.starts_with("http://") || token.starts_with("https://")) && token.contains('@') {
            return true;
        }
    }
    false
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn build_masked_preview(query: &str, known_secrets: &[String]) -> String {
    let mut masked = query.to_string();
    for secret in known_secrets {
        if !secret.is_empty() && masked.contains(secret) {
            masked = masked.replace(secret, "[REDACTED_SECRET]");
        }
    }
    let chars: Vec<char> = masked.chars().collect();
    if chars.len() <= 48 {
        masked
    } else {
        let prefix: String = chars[..32].iter().collect();
        format!("{prefix}... [len={}]", chars.len())
    }
}