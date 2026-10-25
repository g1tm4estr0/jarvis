// src/web/provider.rs
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use reqwest::header::RETRY_AFTER;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::web::types::{
    split_http_url, DuckDuckGoHtmlConfig, FreshnessRequirement, ProviderEngineDegradation,
    SearxngConfig, UnavailableReason, WebError,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSearchQuery {
    pub query: String,
    pub language: String,
    pub locale: String,
    pub freshness: FreshnessRequirement,
    pub max_results: usize,
    pub page_no: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSearchHit {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub published_date: Option<String>,
    pub engines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderSearchOutcome {
    Success {
        provider: String,
        hits: Vec<RawSearchHit>,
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
pub struct ProviderHealthReport {
    pub provider: String,
    pub available: bool,
    pub reason: Option<UnavailableReason>,
    pub diagnostic: String,
}

pub struct TokenBucketLimiter {
    min_interval: Duration,
    next_allowed_at: tokio::sync::Mutex<Instant>,
}

impl TokenBucketLimiter {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            next_allowed_at: tokio::sync::Mutex::new(Instant::now()),
        }
    }

    pub async fn acquire(&self, cancel: &CancellationToken) -> Result<(), WebError> {
        let sleep_until = {
            let mut guard = self.next_allowed_at.lock().await;
            let now = Instant::now();
            if *guard <= now {
                *guard = now + self.min_interval;
                None
            } else {
                let target = *guard;
                *guard = target + self.min_interval;
                Some(target)
            }
        };

        if let Some(target) = sleep_until {
            tokio::select! {
                _ = cancel.cancelled() => return Err(WebError::Cancelled),
                _ = tokio::time::sleep_until(target) => {}
            }
        } else if cancel.is_cancelled() {
            return Err(WebError::Cancelled);
        }

        Ok(())
    }
}

pub trait SearchProvider: Send + Sync {
    fn name(&self) -> &'static str;

    fn is_enabled(&self) -> bool;

    fn search<'a>(
        &'a self,
        query: &'a ProviderSearchQuery,
        deadline: Instant,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderSearchOutcome, WebError>> + Send + 'a>>;
}

pub struct SearxngProvider {
    config: SearxngConfig,
    client: reqwest::Client,
    limiter: TokenBucketLimiter,
}

impl SearxngProvider {
    pub fn new(config: SearxngConfig) -> Result<Self, WebError> {
        let timeout = Duration::from_millis(config.request_timeout_ms.max(200));
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(timeout)
            .connect_timeout(timeout)
            .user_agent("Jarvis-Local-Assistant/0.1 (SearxngProvider)")
            .build()
            .map_err(|e| WebError::HttpClientBuild(e.to_string()))?;

        let rate = config.rate_limit_per_sec.max(1);
        let min_interval = Duration::from_millis((1_000 / u64::from(rate)).max(10));

        Ok(Self {
            config,
            client,
            limiter: TokenBucketLimiter::new(min_interval),
        })
    }

    pub fn config(&self) -> &SearxngConfig {
        &self.config
    }

    fn build_search_url(&self, query: &ProviderSearchQuery) -> Result<String, WebError> {
        let base = self.config.base_url.trim_end_matches('/');
        if split_http_url(base).is_none() {
            return Err(WebError::InvalidConfig(format!(
                "некорректный URL SearXNG '{base}'"
            )));
        }

        let mut params: Vec<(&str, String)> = vec![
            ("q", query.query.clone()),
            ("format", "json".to_string()),
        ];

        let lang = if !query.language.trim().is_empty() {
            query.language.trim()
        } else {
            self.config.default_language.trim()
        };
        if !lang.is_empty() {
            params.push(("language", lang.to_string()));
        }

        if query.page_no > 1 {
            params.push(("pageno", query.page_no.to_string()));
        }

        if let Some(time_range) = query.freshness.searxng_time_range() {
            params.push(("time_range", time_range.to_string()));
        }

        if !self.config.categories.is_empty() {
            params.push(("categories", self.config.categories.join(",")));
        }

        params.push(("safesearch", self.config.safesearch.to_string()));

        let encoded = encode_query_params(&params);
        Ok(format!("{base}/search?{encoded}"))
    }
}

#[derive(Debug, Deserialize)]
struct SearxngApiResponse {
    #[serde(default)]
    results: Vec<SearxngApiResultItem>,
    #[serde(default)]
    unresponsive_engines: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct SearxngApiResultItem {
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default)]
    engines: Vec<String>,
    #[serde(rename = "publishedDate", default)]
    published_date: Option<String>,
}

impl SearchProvider for SearxngProvider {
    fn name(&self) -> &'static str {
        "searxng"
    }

    fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    fn search<'a>(
        &'a self,
        query: &'a ProviderSearchQuery,
        deadline: Instant,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderSearchOutcome, WebError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.config.enabled {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::AllProvidersDisabled,
                    diagnostic: "SearxngProvider отключён в конфигурации.".to_string(),
                    retry_after_ms: None,
                });
            }

            let url = self.build_search_url(query)?;
            let max_attempts = self.config.max_retries.saturating_add(1);

            for attempt in 0..max_attempts {
                if cancel.is_cancelled() {
                    return Err(WebError::Cancelled);
                }

                let now = Instant::now();
                if now >= deadline {
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                        diagnostic: "Исчерпан общий дедлайн web.lookup до обращения к SearXNG."
                            .to_string(),
                        retry_after_ms: None,
                    });
                }

                self.limiter.acquire(&cancel).await?;

                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                        diagnostic: "Исчерпан дедлайн при ожидании лимитера SearXNG.".to_string(),
                        retry_after_ms: None,
                    });
                }

                let per_attempt_timeout = remaining
                    .min(Duration::from_millis(self.config.request_timeout_ms.max(200)));

                let send_fut = self.client.get(&url).send();
                let resp_result = tokio::select! {
                    _ = cancel.cancelled() => return Err(WebError::Cancelled),
                    timed = tokio::time::timeout(per_attempt_timeout, send_fut) => timed,
                };

                let response = match resp_result {
                    Err(_elapsed) => {
                        if attempt + 1 < max_attempts && Instant::now() < deadline {
                            continue;
                        }
                        return Ok(ProviderSearchOutcome::Unavailable {
                            provider: self.name().to_string(),
                            reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                            diagnostic: format!(
                                "Тайм-аут ответа SearXNG ({}) после {} попыток.",
                                self.config.base_url,
                                attempt + 1
                            ),
                            retry_after_ms: None,
                        });
                    }
                    Ok(Err(req_err)) => {
                        if req_err.is_connect() {
                            return Ok(ProviderSearchOutcome::Unavailable {
                                provider: self.name().to_string(),
                                reason: UnavailableReason::ConnectionRefused,
                                diagnostic: format!(
                                    "SearXNG недоступен по адресу {} (соединение отклонено). Запустите контейнер/сервис SearXNG.",
                                    self.config.base_url
                                ),
                                retry_after_ms: None,
                            });
                        }
                        if req_err.is_timeout() {
                            if attempt + 1 < max_attempts && Instant::now() < deadline {
                                continue;
                            }
                            return Ok(ProviderSearchOutcome::Unavailable {
                                provider: self.name().to_string(),
                                reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                                diagnostic: format!("Тайм-аут запроса к SearXNG: {req_err}"),
                                retry_after_ms: None,
                            });
                        }
                        return Ok(ProviderSearchOutcome::Unavailable {
                            provider: self.name().to_string(),
                            reason: UnavailableReason::ConnectionRefused,
                            diagnostic: format!("Сетевая ошибка обращения к SearXNG: {req_err}"),
                            retry_after_ms: None,
                        });
                    }
                    Ok(Ok(resp)) => resp,
                };

                let status = response.status();
                if status == StatusCode::FORBIDDEN {
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::JsonFormatForbidden403,
                        diagnostic: "SearXNG вернул HTTP 403 Forbidden. Включите 'json' в секции search.formats файла settings.yml вашего SearXNG.".to_string(),
                        retry_after_ms: None,
                    });
                }

                if status == StatusCode::TOO_MANY_REQUESTS {
                    let retry_after_ms = parse_retry_after_ms(response.headers());
                    if attempt + 1 < max_attempts {
                        let wait_ms = retry_after_ms.unwrap_or(200).min(1_500);
                        let wait_dur = Duration::from_millis(wait_ms);
                        if Instant::now() + wait_dur < deadline {
                            tokio::select! {
                                _ = cancel.cancelled() => return Err(WebError::Cancelled),
                                _ = tokio::time::sleep(wait_dur) => continue,
                            }
                        }
                    }
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::RateLimited429,
                        diagnostic: "SearXNG вернул HTTP 429 Too Many Requests.".to_string(),
                        retry_after_ms,
                    });
                }

                if status.is_server_error() {
                    if attempt + 1 < max_attempts {
                        let backoff = Duration::from_millis(150 * (attempt as u64 + 1));
                        if Instant::now() + backoff < deadline {
                            tokio::select! {
                                _ = cancel.cancelled() => return Err(WebError::Cancelled),
                                _ = tokio::time::sleep(backoff) => continue,
                            }
                        }
                    }
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::UpstreamServerError5xx,
                        diagnostic: format!("SearXNG вернул серверную ошибку HTTP {status}."),
                        retry_after_ms: None,
                    });
                }

                if !status.is_success() {
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::UpstreamServerError5xx,
                        diagnostic: format!("Неожиданный HTTP-статус от SearXNG: {status}."),
                        retry_after_ms: None,
                    });
                }

                let body_bytes = match tokio::select! {
                    _ = cancel.cancelled() => return Err(WebError::Cancelled),
                    res = response.bytes() => res,
                } {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        return Ok(ProviderSearchOutcome::Unavailable {
                            provider: self.name().to_string(),
                            reason: UnavailableReason::UpstreamServerError5xx,
                            diagnostic: format!("Ошибка чтения ответа SearXNG: {e}"),
                            retry_after_ms: None,
                        });
                    }
                };

                let parsed: SearxngApiResponse = match serde_json::from_slice(&body_bytes) {
                    Ok(val) => val,
                    Err(e) => {
                        return Ok(ProviderSearchOutcome::Unavailable {
                            provider: self.name().to_string(),
                            reason: UnavailableReason::UpstreamServerError5xx,
                            diagnostic: format!("Некорректный JSON от SearXNG: {e}"),
                            retry_after_ms: None,
                        });
                    }
                };

                let degraded_engines = parse_unresponsive_engines(&parsed.unresponsive_engines);
                let mut hits = Vec::new();
                for item in parsed.results {
                    let trimmed_url = item.url.trim().to_string();
                    if trimmed_url.is_empty() {
                        continue;
                    }
                    let title = if item.title.trim().is_empty() {
                        trimmed_url.clone()
                    } else {
                        item.title.trim().to_string()
                    };
                    let snippet = item.content.unwrap_or_default().trim().to_string();
                    let mut engines = item.engines;
                    if engines.is_empty() {
                        if let Some(single) = item.engine {
                            if !single.trim().is_empty() {
                                engines.push(single.trim().to_string());
                            }
                        }
                    }

                    hits.push(RawSearchHit {
                        url: trimmed_url,
                        title,
                        snippet,
                        published_date: item.published_date.filter(|d| !d.trim().is_empty()),
                        engines,
                    });

                    if hits.len() >= query.max_results.max(1) {
                        break;
                    }
                }

                return Ok(ProviderSearchOutcome::Success {
                    provider: self.name().to_string(),
                    hits,
                    degraded_engines,
                });
            }

            Ok(ProviderSearchOutcome::Unavailable {
                provider: self.name().to_string(),
                reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                diagnostic: "Попытки обращения к SearXNG исчерпаны.".to_string(),
                retry_after_ms: None,
            })
        })
    }
}

pub struct DuckDuckGoHtmlProvider {
    config: DuckDuckGoHtmlConfig,
    client: reqwest::Client,
    limiter: TokenBucketLimiter,
}

impl DuckDuckGoHtmlProvider {
    pub fn new(config: DuckDuckGoHtmlConfig) -> Result<Self, WebError> {
        let timeout = Duration::from_millis(config.request_timeout_ms.max(500));
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent("Jarvis-Assistant/0.1 (experimental-ddg-html)")
            .build()
            .map_err(|e| WebError::HttpClientBuild(e.to_string()))?;

        let interval_ms = config.min_interval_ms.max(1_000);
        Ok(Self {
            config,
            client,
            limiter: TokenBucketLimiter::new(Duration::from_millis(interval_ms)),
        })
    }

    pub fn config(&self) -> &DuckDuckGoHtmlConfig {
        &self.config
    }
}

impl SearchProvider for DuckDuckGoHtmlProvider {
    fn name(&self) -> &'static str {
        "duckduckgo_html_experimental"
    }

    fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    fn search<'a>(
        &'a self,
        query: &'a ProviderSearchQuery,
        deadline: Instant,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderSearchOutcome, WebError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.config.enabled {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::AllProvidersDisabled,
                    diagnostic:
                        "DuckDuckGoHtmlProvider (experimental) выключен по умолчанию в конфиге."
                            .to_string(),
                    retry_after_ms: None,
                });
            }

            if Instant::now() >= deadline {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                    diagnostic: "Дедлайн исчерпан до вызова DuckDuckGoHtmlProvider.".to_string(),
                    retry_after_ms: None,
                });
            }

            self.limiter.acquire(&cancel).await?;

            if split_http_url(&self.config.endpoint_url).is_none() {
                return Err(WebError::InvalidConfig(format!(
                    "некорректный URL DuckDuckGo HTML: '{}'",
                    self.config.endpoint_url
                )));
            }
            let sep = if self.config.endpoint_url.contains('?') {
                '&'
            } else {
                '?'
            };
            let full_url = format!(
                "{}{}q={}",
                self.config.endpoint_url,
                sep,
                percent_encode_component(&query.query)
            );

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                    diagnostic: "Дедлайн исчерпан после ожидания rate-limit DuckDuckGo.".to_string(),
                    retry_after_ms: None,
                });
            }

            let send_fut = self.client.get(&full_url).send();
            let response = match tokio::select! {
                _ = cancel.cancelled() => return Err(WebError::Cancelled),
                timed = tokio::time::timeout(remaining, send_fut) => timed,
            } {
                Err(_) => {
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::TimeoutOrDeadlineExceeded,
                        diagnostic: "Тайм-аут ответа DuckDuckGo HTML endpoint.".to_string(),
                        retry_after_ms: None,
                    });
                }
                Ok(Err(e)) => {
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::ConnectionRefused,
                        diagnostic: format!("Ошибка соединения с DuckDuckGo HTML: {e}"),
                        retry_after_ms: None,
                    });
                }
                Ok(Ok(resp)) => resp,
            };

            let status = response.status();
            if status == StatusCode::ACCEPTED
                || status == StatusCode::FORBIDDEN
                || status == StatusCode::UNAUTHORIZED
            {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::CaptchaOrBotChallenge,
                    diagnostic: format!(
                        "DuckDuckGo HTML вернул статус {status} (защита от автоматических запросов/капча)."
                    ),
                    retry_after_ms: None,
                });
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::RateLimited429,
                    diagnostic: "DuckDuckGo HTML вернул HTTP 429.".to_string(),
                    retry_after_ms: parse_retry_after_ms(response.headers()),
                });
            }

            if !status.is_success() {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::UpstreamServerError5xx,
                    diagnostic: format!("DuckDuckGo HTML вернул HTTP {status}."),
                    retry_after_ms: None,
                });
            }

            let html_body = match response.text().await {
                Ok(t) => t,
                Err(e) => {
                    return Ok(ProviderSearchOutcome::Unavailable {
                        provider: self.name().to_string(),
                        reason: UnavailableReason::UpstreamServerError5xx,
                        diagnostic: format!("Ошибка чтения HTML ответа DuckDuckGo: {e}"),
                        retry_after_ms: None,
                    });
                }
            };

            let lower = html_body.to_ascii_lowercase();
            if lower.contains("anomaly-modal")
                || lower.contains("captcha")
                || lower.contains("bots use duckduckgo too")
            {
                return Ok(ProviderSearchOutcome::Unavailable {
                    provider: self.name().to_string(),
                    reason: UnavailableReason::CaptchaOrBotChallenge,
                    diagnostic: "Обнаружена страница проверки капчи DuckDuckGo HTML.".to_string(),
                    retry_after_ms: None,
                });
            }

            let hits = parse_ddg_html_snippets_lightweight(&html_body, query.max_results.max(1));
            Ok(ProviderSearchOutcome::Success {
                provider: self.name().to_string(),
                hits,
                degraded_engines: Vec::new(),
            })
        })
    }
}

fn encode_query_params(params: &[(&str, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode_component(k), percent_encode_component(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push_str(&format!("%{other:02X}"));
            }
        }
    }
    out
}

fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let val = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = val.parse::<u64>() {
        return Some(seconds.saturating_mul(1_000));
    }
    None
}

fn parse_unresponsive_engines(raw: &[serde_json::Value]) -> Vec<ProviderEngineDegradation> {
    let mut out = Vec::new();
    for entry in raw {
        if let Some(arr) = entry.as_array() {
            let engine = arr
                .first()
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let reason = arr
                .get(1)
                .and_then(|v| v.as_str())
                .unwrap_or("unresponsive")
                .to_string();
            out.push(ProviderEngineDegradation { engine, reason });
        } else if let Some(obj) = entry.as_object() {
            let engine = obj
                .get("engine")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let reason = obj
                .get("error")
                .or_else(|| obj.get("reason"))
                .and_then(|v| v.as_str())
                .unwrap_or("unresponsive")
                .to_string();
            out.push(ProviderEngineDegradation { engine, reason });
        }
    }
    out
}

fn parse_ddg_html_snippets_lightweight(html: &str, max_results: usize) -> Vec<RawSearchHit> {
    let mut hits = Vec::new();
    let marker = "result__a";
    let mut cursor = html;

    while let Some(pos) = cursor.find(marker) {
        let after_marker = &cursor[pos + marker.len()..];
        cursor = after_marker;

        let Some(href_pos) = after_marker.find("href=\"") else {
            continue;
        };
        let after_href = &after_marker[href_pos + 6..];
        let Some(end_quote) = after_href.find('"') else {
            continue;
        };
        let url = after_href[..end_quote].trim().to_string();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }

        let after_url = &after_href[end_quote + 1..];
        let Some(tag_close) = after_url.find('>') else {
            continue;
        };
        let after_tag = &after_url[tag_close + 1..];
        let Some(end_a) = after_tag.find("</a>") else {
            continue;
        };
        let raw_title = strip_html_tags(&after_tag[..end_a]);

        let remainder = &after_tag[end_a + 4..];
        let snippet = if let Some(snip_pos) = remainder.find("result__snippet") {
            let after_snip = &remainder[snip_pos..];
            if let Some(gt) = after_snip.find('>') {
                let text_part = &after_snip[gt + 1..];
                let end_tag = text_part
                    .find("</a>")
                    .or_else(|| text_part.find("</div>"))
                    .or_else(|| text_part.find("</span>"))
                    .unwrap_or_else(|| text_part.len().min(400));
                strip_html_tags(&text_part[..end_tag])
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        hits.push(RawSearchHit {
            url,
            title: raw_title,
            snippet,
            published_date: None,
            engines: vec!["duckduckgo_html".to_string()],
        });

        if hits.len() >= max_results {
            break;
        }
    }

    hits
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}