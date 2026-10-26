// src/web/types.rs
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::skills::types::VerificationState;

pub mod ts_serde {
    use super::*;

    pub fn serialize<S>(ts: &Timestamp, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&ts.to_string())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Timestamp, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        s.parse::<Timestamp>().map_err(serde::de::Error::custom)
    }
}

pub mod opt_ts_serde {
    use super::*;

    pub fn serialize<S>(ts: &Option<Timestamp>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match ts {
            Some(v) => serializer.serialize_some(&v.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Timestamp>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt = Option::<String>::deserialize(deserializer)?;
        match opt {
            Some(s) => s
                .parse::<Timestamp>()
                .map(Some)
                .map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WebSourceId(pub String);

impl WebSourceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EvidenceId(pub String);

impl EvidenceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LookupDepth {
    Fast,
    Standard,
    Research,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnswerForm {
    Brief,
    Normal,
    Detailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FreshnessRequirement {
    Any,
    PastDay,
    PastWeek,
    PastMonth,
    PastYear,
}

impl FreshnessRequirement {
    pub fn searxng_time_range(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::PastDay => Some("day"),
            Self::PastWeek => Some("week"),
            Self::PastMonth => Some("month"),
            Self::PastYear => Some("year"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupBudget {
    pub max_queries: usize,
    pub max_parallel_queries: usize,
    pub max_sources: usize,
    /// В Части 4A допускает 0 (сниппет-режим); в 4B задаёт лимит загружаемых страниц.
    pub max_pages_to_fetch: usize,
    pub max_evidence_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupPrivacyContext {
    pub allow_personal_wiki_details: bool,
    pub approved_personal_terms: Vec<String>,
    pub redact_local_paths_and_secrets: bool,
}

impl Default for LookupPrivacyContext {
    fn default() -> Self {
        Self {
            allow_personal_wiki_details: false,
            approved_personal_terms: Vec::new(),
            redact_local_paths_and_secrets: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupRequest {
    pub primary_query: String,
    pub aspects: Vec<String>,
    pub locale: String,
    pub language: String,
    pub depth: LookupDepth,
    pub answer_form: AnswerForm,
    pub freshness: FreshnessRequirement,
    pub deadline_ms: u64,
    pub budget: Option<LookupBudget>,
    pub privacy: LookupPrivacyContext,
}

impl LookupRequest {
    pub fn new_fast(query: impl Into<String>) -> Self {
        Self {
            primary_query: query.into(),
            aspects: Vec::new(),
            locale: "ru-RU".to_string(),
            language: "ru".to_string(),
            depth: LookupDepth::Fast,
            answer_form: AnswerForm::Normal,
            freshness: FreshnessRequirement::Any,
            deadline_ms: 6_000,
            budget: None,
            privacy: LookupPrivacyContext::default(),
        }
    }

    pub fn deadline_duration(&self) -> Duration {
        Duration::from_millis(self.deadline_ms.max(100))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    SearchEngineResult,
    OfficialDocumentation,
    NewsOrArticle,
    ForumOrDiscussion,
    RepositoryOrCode,
    UnknownWeb,
}

impl SourceKind {
    pub fn classify_by_url(raw_url: &str) -> Self {
        let Some((scheme, host_port, path)) = split_http_url(raw_url) else {
            return Self::UnknownWeb;
        };
        if scheme != "http" && scheme != "https" {
            return Self::UnknownWeb;
        }
        let host = host_port
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let path_lower = path.to_ascii_lowercase();

        if host.contains("docs.")
            || host.starts_with("doc.")
            || host == "docs.rs"
            || host == "doc.rust-lang.org"
            || path_lower.starts_with("/docs/")
            || path_lower.starts_with("/documentation/")
        {
            Self::OfficialDocumentation
        } else if host == "github.com" || host == "gitlab.com" || host == "crates.io" {
            Self::RepositoryOrCode
        } else if host.contains("forum")
            || host.contains("reddit.com")
            || host.contains("stackoverflow.com")
            || host.contains("habr.com")
        {
            Self::ForumOrDiscussion
        } else if host.contains("news")
            || path_lower.contains("/news/")
            || path_lower.contains("/articles/")
        {
            Self::NewsOrArticle
        } else {
            Self::SearchEngineResult
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceFetchStatus {
    /// Сниппет-режим 4A или страница не запрашивалась.
    NotFetched,
    /// Заполняется в 4B после реальной загрузки страницы.
    Fetched,
    SkippedByBudget,
    BlockedByPolicy,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSource {
    pub id: WebSourceId,
    /// Адрес результата из поисковой выдачи (доступен сразу в 4A).
    pub search_result_url: String,
    /// Конечный адрес после редиректов и загрузки страницы (до загрузки строго `None`).
    pub final_url: Option<String>,
    pub title: String,
    /// Время загрузки полного документа (до загрузки строго `None`).
    #[serde(with = "opt_ts_serde")]
    pub fetched_at: Option<Timestamp>,
    pub published_at: Option<String>,
    /// SHA-256 нормализованного сниппета поисковой выдачи (доступен сразу в 4A).
    pub snippet_hash: String,
    /// SHA-256 загруженного тела документа (до загрузки строго `None`).
    pub content_hash: Option<String>,
    pub source_kind: SourceKind,
    pub fetch_status: SourceFetchStatus,
    pub provider_name: String,
    pub upstream_engines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceKind {
    SnippetOnly,
    FullTextExcerpt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceLocator {
    SearchResultRank {
        query: String,
        rank: usize,
    },
    DocumentSection {
        heading_path: Vec<String>,
        paragraph_index: usize,
        char_range: (usize, usize),
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceItem {
    pub id: EvidenceId,
    pub source_id: WebSourceId,
    pub exact_quote: String,
    pub locator: EvidenceLocator,
    pub relevant_aspect: String,
    pub kind: EvidenceKind,
    pub verification_state: VerificationState,
    pub limitations: Vec<String>,
    pub estimated_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AspectCoverageStatus {
    pub aspect: String,
    pub covered_by_sources: Vec<WebSourceId>,
    pub has_verified_fulltext: bool,
    pub has_snippet_match: bool,
    pub conflict_note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoverageStatus {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageReport {
    pub status: CoverageStatus,
    pub aspects: Vec<AspectCoverageStatus>,
    pub covered_aspects: Vec<String>,
    pub unverified_or_missing_aspects: Vec<String>,
    pub conflicts: Vec<String>,
    pub sufficiency_notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnavailableReason {
    ConnectionRefused,
    JsonFormatForbidden403,
    RateLimited429,
    UpstreamServerError5xx,
    CaptchaOrBotChallenge,
    TimeoutOrDeadlineExceeded,
    AllProvidersDisabled,
    PrivacyBlocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEngineDegradation {
    pub engine: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LookupAvailability {
    Available {
        provider: String,
        degraded_engines: Vec<ProviderEngineDegradation>,
    },
    Unavailable {
        provider: String,
        reason: UnavailableReason,
        diagnostic: String,
        retry_after_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidencePacket {
    pub depth: LookupDepth,
    pub answer_form: AnswerForm,
    pub availability: LookupAvailability,
    pub executed_queries: Vec<String>,
    pub sources: Vec<WebSource>,
    pub evidence: Vec<EvidenceItem>,
    pub coverage: CoverageReport,
    pub elapsed_ms: u64,
}

impl EvidencePacket {
    pub fn find_source(&self, id: &WebSourceId) -> Option<&WebSource> {
        self.sources.iter().find(|s| &s.id == id)
    }

    pub fn is_available(&self) -> bool {
        matches!(self.availability, LookupAvailability::Available { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearxngConfig {
    pub enabled: bool,
    pub base_url: String,
    pub default_language: String,
    pub categories: Vec<String>,
    pub safesearch: u8,
    pub request_timeout_ms: u64,
    pub max_retries: usize,
    pub rate_limit_per_sec: u32,
}

impl Default for SearxngConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            base_url: "http://127.0.0.1:8888".to_string(),
            default_language: "ru".to_string(),
            categories: vec!["general".to_string()],
            safesearch: 0,
            request_timeout_ms: 3_500,
            max_retries: 1,
            rate_limit_per_sec: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DuckDuckGoHtmlConfig {
    /// Experimental: по умолчанию выключен (`false`).
    pub enabled: bool,
    pub endpoint_url: String,
    pub request_timeout_ms: u64,
    /// Строгий лимит ≤ 1 запрос/с (>= 1000 мс).
    pub min_interval_ms: u64,
}

impl Default for DuckDuckGoHtmlConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint_url: "https://html.duckduckgo.com/html/".to_string(),
            request_timeout_ms: 4_000,
            min_interval_ms: 1_100,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FetcherConfig {
    pub enabled: bool,
    pub user_agent: String,
    pub connect_timeout_ms: u64,
    pub page_timeout_ms: u64,
    pub max_total_concurrent_fetches: usize,
    pub max_per_domain_concurrent_fetches: usize,
    pub min_domain_interval_ms: u64,
    pub max_redirects: usize,
    pub max_compressed_bytes: usize,
    pub max_decompressed_bytes: usize,
    pub max_html_parse_bytes: usize,
    pub allowed_ports: Vec<u16>,
    pub allow_http: bool,
}

impl Default for FetcherConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            user_agent: "JarvisLocalAssistant/0.1 (+local-research)".to_string(),
            connect_timeout_ms: 2_000,
            page_timeout_ms: 3_500,
            max_total_concurrent_fetches: 4,
            max_per_domain_concurrent_fetches: 2,
            min_domain_interval_ms: 200,
            max_redirects: 3,
            max_compressed_bytes: 1_048_576,   // 1 MiB
            max_decompressed_bytes: 2_097_152, // 2 MiB
            max_html_parse_bytes: 1_048_576,   // 1 MiB
            allowed_ports: vec![80, 443],
            allow_http: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebCacheConfig {
    pub enabled: bool,
    pub max_search_entries: usize,
    pub max_http_documents: usize,
    pub max_extracted_documents: usize,
    pub max_evidence_entries: usize,
    pub default_search_ttl_secs: u64,
    pub default_document_ttl_secs: u64,
}

impl Default for WebCacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_search_entries: 128,
            max_http_documents: 128,
            max_extracted_documents: 128,
            max_evidence_entries: 256,
            default_search_ttl_secs: 300,
            default_document_ttl_secs: 900,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub searxng: SearxngConfig,
    pub duckduckgo_html: DuckDuckGoHtmlConfig,
    pub fetcher: FetcherConfig,
    pub cache: WebCacheConfig,
    pub default_deadline_ms: u64,
    pub max_parallel_queries: usize,
    pub fast_max_sources: usize,
    pub standard_max_sources: usize,
    pub research_max_sources: usize,
    pub fast_max_pages_to_fetch: usize,
    pub standard_max_pages_to_fetch: usize,
    pub research_max_pages_to_fetch: usize,
    pub default_max_evidence_tokens: u32,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            searxng: SearxngConfig::default(),
            duckduckgo_html: DuckDuckGoHtmlConfig::default(),
            fetcher: FetcherConfig::default(),
            cache: WebCacheConfig::default(),
            default_deadline_ms: 8_000,
            max_parallel_queries: 3,
            fast_max_sources: 5,
            standard_max_sources: 10,
            research_max_sources: 16,
            fast_max_pages_to_fetch: 2,
            standard_max_pages_to_fetch: 3,
            research_max_pages_to_fetch: 5,
            default_max_evidence_tokens: 1_536,
        }
    }
}

impl WebConfig {
    pub fn validate(&self) -> Result<(), WebError> {
        let Some((scheme, host_port, _)) = split_http_url(&self.searxng.base_url) else {
            return Err(WebError::InvalidConfig(format!(
                "некорректный URL SearXNG '{}'",
                self.searxng.base_url
            )));
        };
        if scheme != "http" && scheme != "https" {
            return Err(WebError::InvalidConfig(
                "SearXNG base_url должен использовать схему http или https".to_string(),
            ));
        }
        let port = host_port
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok());
        if port == Some(8080) {
            return Err(WebError::InvalidConfig(
                "порт 8080 занят llama-server; укажите другой порт для SearXNG (например, 8888)"
                    .to_string(),
            ));
        }
        if self.searxng.rate_limit_per_sec == 0 {
            return Err(WebError::InvalidConfig(
                "searxng.rate_limit_per_sec должен быть >= 1".to_string(),
            ));
        }
        if self.duckduckgo_html.min_interval_ms < 1_000 {
            return Err(WebError::InvalidConfig(
                "duckduckgo_html.min_interval_ms должен быть >= 1000 мс (не более 1 запроса/с)"
                    .to_string(),
            ));
        }
        if self.max_parallel_queries == 0 || self.max_parallel_queries > 8 {
            return Err(WebError::InvalidConfig(
                "web.max_parallel_queries должен быть в диапазоне 1..=8".to_string(),
            ));
        }
        if self.fetcher.max_total_concurrent_fetches == 0
            || self.fetcher.max_total_concurrent_fetches > 16
        {
            return Err(WebError::InvalidConfig(
                "web.fetcher.max_total_concurrent_fetches должен быть в диапазоне 1..=16"
                    .to_string(),
            ));
        }
        if self.fetcher.max_per_domain_concurrent_fetches == 0
            || self.fetcher.max_per_domain_concurrent_fetches
                > self.fetcher.max_total_concurrent_fetches
        {
            return Err(WebError::InvalidConfig(
                "web.fetcher.max_per_domain_concurrent_fetches должен быть >= 1 и <= max_total_concurrent_fetches"
                    .to_string(),
            ));
        }
        if self.fetcher.max_compressed_bytes == 0
            || self.fetcher.max_decompressed_bytes < self.fetcher.max_compressed_bytes
        {
            return Err(WebError::InvalidConfig(
                "web.fetcher.max_decompressed_bytes должен быть >= max_compressed_bytes > 0"
                    .to_string(),
            ));
        }
        if self.fetcher.allowed_ports.contains(&8080) || self.fetcher.allowed_ports.contains(&8888)
        {
            return Err(WebError::InvalidConfig(
                "web.fetcher.allowed_ports не должен включать локальные сервисные порты 8080 (llama-server) и 8888 (SearXNG)"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum WebError {
    #[error("некорректная конфигурация web: {0}")]
    InvalidConfig(String),
    #[error("пустой поисковый запрос")]
    EmptyQuery,
    #[error("запрос заблокирован политикой исходящей приватности: {reason}")]
    PrivacyViolation { reason: String },
    #[error("загрузка URL '{url}' заблокирована SSRF-политикой: {reason}")]
    SsrfBlocked { url: String, reason: String },
    #[error("ошибка загрузки URL '{url}': {reason}")]
    FetchFailed { url: String, reason: String },
    #[error("размер ответа URL '{url}' превысил лимит ({limit_bytes} байт)")]
    BodyTooLarge { url: String, limit_bytes: usize },
    #[error("неподдерживаемый Content-Type '{content_type}' для URL '{url}'")]
    UnsupportedContentType { url: String, content_type: String },
    #[error("ошибка извлечения контента из '{url}': {reason}")]
    ExtractionFailed { url: String, reason: String },
    #[error("неизвестный или неподтверждённый идентификатор цитаты/источника: {0}")]
    UnknownCitationId(String),
    #[error("операция web.lookup отменена")]
    Cancelled,
    #[error("внутренняя ошибка HTTP-клиента провайдера: {0}")]
    HttpClientBuild(String),
}

pub fn compute_snippet_sha256(snippet: &str) -> String {
    let normalized = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    format!("{:x}", hasher.finalize())
}

pub fn compute_content_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub(crate) fn split_http_url(raw: &str) -> Option<(&str, &str, &str)> {
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    if scheme.is_empty() || rest.is_empty() {
        return None;
    }
    let without_frag = rest.split('#').next().unwrap_or(rest);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let (host_port, path) = match without_query.find('/') {
        Some(idx) => (&without_query[..idx], &without_query[idx..]),
        None => (without_query, "/"),
    };
    if host_port.is_empty() {
        return None;
    }
    Some((scheme, host_port, path))
}