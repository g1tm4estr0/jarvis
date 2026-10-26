// src/web/fetcher.rs
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use jiff::Timestamp;
use reqwest::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH,
    LAST_MODIFIED, LOCATION, RETRY_AFTER,
};
use reqwest::StatusCode;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::web::provider::TokenBucketLimiter;
use crate::web::ssrf::{SsrfGuard, SsrfSafeReqwestResolver};
use crate::web::types::{
    compute_content_sha256, FetcherConfig, SourceFetchStatus, WebError,
};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConditionalValidators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedWebDocument {
    pub requested_url: String,
    pub final_url: String,
    pub status_code: u16,
    pub content_type: String,
    pub body_text: String,
    pub raw_byte_len: usize,
    pub content_hash: String,
    pub fetched_at: Timestamp,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub cache_control_max_age_secs: Option<u64>,
    pub redirect_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchPageOutcome {
    Fetched(FetchedWebDocument),
    NotModified {
        final_url: String,
        fetched_at: Timestamp,
        etag: Option<String>,
        last_modified: Option<String>,
        cache_control_max_age_secs: Option<u64>,
    },
    BlockedByPolicy {
        url: String,
        reason: String,
    },
    RateLimited {
        url: String,
        retry_after_ms: Option<u64>,
    },
    Failed {
        url: String,
        status: SourceFetchStatus,
        reason: String,
    },
}

struct DomainGate {
    semaphore: Arc<Semaphore>,
    rate_limiter: Arc<TokenBucketLimiter>,
}

pub struct PublicWebFetcher {
    config: FetcherConfig,
    ssrf_guard: Arc<SsrfGuard>,
    resolver: Arc<SsrfSafeReqwestResolver>,
    client: reqwest::Client,
    global_semaphore: Arc<Semaphore>,
    domain_gates: Mutex<HashMap<String, DomainGate>>,
}

impl PublicWebFetcher {
    pub fn new(config: FetcherConfig, ssrf_guard: Arc<SsrfGuard>) -> Result<Self, WebError> {
        let resolver = Arc::new(SsrfSafeReqwestResolver::new(ssrf_guard.clone()));
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(resolver.clone())
            .user_agent(config.user_agent.clone())
            .connect_timeout(Duration::from_millis(config.connect_timeout_ms.max(100)))
            .build()
            .map_err(|e| WebError::HttpClientBuild(e.to_string()))?;

        let global_semaphore = Arc::new(Semaphore::new(
            config.max_total_concurrent_fetches.max(1),
        ));

        Ok(Self {
            config,
            ssrf_guard,
            resolver,
            client,
            global_semaphore,
            domain_gates: Mutex::new(HashMap::new()),
        })
    }

    pub fn config(&self) -> &FetcherConfig {
        &self.config
    }

    pub fn ssrf_guard(&self) -> &Arc<SsrfGuard> {
        &self.ssrf_guard
    }

    pub async fn fetch_page(
        &self,
        raw_url: &str,
        validators: Option<&ConditionalValidators>,
        deadline: Instant,
        cancel: CancellationToken,
    ) -> Result<FetchPageOutcome, WebError> {
        if cancel.is_cancelled() {
            return Err(WebError::Cancelled);
        }

        // Проверяем первый URL через SSRF-политику до захвата сетевых слотов
        let first_verified = match self.ssrf_guard.verify_url(raw_url).await {
            Ok(v) => v,
            Err(WebError::SsrfBlocked { url, reason }) => {
                return Ok(FetchPageOutcome::BlockedByPolicy { url, reason });
            }
            Err(e) => return Err(e),
        };
        self.resolver.register_verified_target(&first_verified);

        let now = Instant::now();
        if now >= deadline {
            return Ok(FetchPageOutcome::Failed {
                url: raw_url.to_string(),
                status: SourceFetchStatus::Failed,
                reason: "общий дедлайн web.lookup истёк до начала загрузки страницы".to_string(),
            });
        }

        let page_budget = Duration::from_millis(self.config.page_timeout_ms.max(100))
            .min(deadline.saturating_duration_since(now));
        let page_deadline = now + page_budget;

        // Захватываем общий семафор параллельных загрузок
        let _global_permit = tokio::select! {
            _ = cancel.cancelled() => return Err(WebError::Cancelled),
            _ = tokio::time::sleep_until(page_deadline) => {
                return Ok(FetchPageOutcome::Failed {
                    url: raw_url.to_string(),
                    status: SourceFetchStatus::Failed,
                    reason: "тайм-аут ожидания слота загрузки".to_string(),
                });
            }
            res = self.global_semaphore.clone().acquire_owned() => {
                res.map_err(|_| WebError::Cancelled)?
            }
        };

        let mut current_verified = first_verified;
        let mut redirect_count = 0usize;

        loop {
            if cancel.is_cancelled() {
                return Err(WebError::Cancelled);
            }
            if Instant::now() >= page_deadline {
                return Ok(FetchPageOutcome::Failed {
                    url: current_verified.canonical_url.as_str().to_string(),
                    status: SourceFetchStatus::Failed,
                    reason: "превышен тайм-аут загрузки страницы".to_string(),
                });
            }

            let (domain_sem, domain_limiter) = self.domain_gate_for(&current_verified.host);
            let _domain_permit = tokio::select! {
                _ = cancel.cancelled() => return Err(WebError::Cancelled),
                _ = tokio::time::sleep_until(page_deadline) => {
                    return Ok(FetchPageOutcome::Failed {
                        url: current_verified.canonical_url.as_str().to_string(),
                        status: SourceFetchStatus::Failed,
                        reason: "превышен тайм-аут ожидания доменного лимита".to_string(),
                    });
                }
                res = domain_sem.acquire_owned() => res.map_err(|_| WebError::Cancelled)?,
            };

            tokio::select! {
                _ = tokio::time::sleep_until(page_deadline) => {
                    return Ok(FetchPageOutcome::Failed {
                        url: current_verified.canonical_url.as_str().to_string(),
                        status: SourceFetchStatus::Failed,
                        reason: "превышен тайм-аут rate-limiter домена".to_string(),
                    });
                }
                res = domain_limiter.acquire(&cancel) => {
                    res?;
                }
            }

            let mut req_builder = self.client.get(current_verified.canonical_url.clone());
            if redirect_count == 0 {
                if let Some(cond) = validators {
                    if let Some(etag) = &cond.etag {
                        req_builder = req_builder.header(IF_NONE_MATCH, etag);
                    }
                    if let Some(lm) = &cond.last_modified {
                        req_builder = req_builder.header(IF_MODIFIED_SINCE, lm);
                    }
                }
            }

            let response = tokio::select! {
                _ = cancel.cancelled() => return Err(WebError::Cancelled),
                _ = tokio::time::sleep_until(page_deadline) => {
                    return Ok(FetchPageOutcome::Failed {
                        url: current_verified.canonical_url.as_str().to_string(),
                        status: SourceFetchStatus::Failed,
                        reason: "тайм-аут получения HTTP-заголовков".to_string(),
                    });
                }
                res = req_builder.send() => match res {
                    Ok(resp) => resp,
                    Err(err) => {
                        return Ok(FetchPageOutcome::Failed {
                            url: current_verified.canonical_url.as_str().to_string(),
                            status: SourceFetchStatus::Failed,
                            reason: format!("ошибка HTTP-соединения: {err}"),
                        });
                    }
                }
            };

            let status = response.status();

            // Обработка контролируемых редиректов (301, 302, 303, 307, 308)
            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                if redirect_count >= self.config.max_redirects {
                    return Ok(FetchPageOutcome::BlockedByPolicy {
                        url: current_verified.canonical_url.as_str().to_string(),
                        reason: format!(
                            "превышен лимит редиректов (max_redirects = {})",
                            self.config.max_redirects
                        ),
                    });
                }
                let Some(loc_header) = response.headers().get(LOCATION) else {
                    return Ok(FetchPageOutcome::Failed {
                        url: current_verified.canonical_url.as_str().to_string(),
                        status: SourceFetchStatus::Failed,
                        reason: format!("редирект {status} без заголовка Location"),
                    });
                };
                let Ok(loc_str) = loc_header.to_str() else {
                    return Ok(FetchPageOutcome::BlockedByPolicy {
                        url: current_verified.canonical_url.as_str().to_string(),
                        reason: "некорректный заголовок Location в редиректе".to_string(),
                    });
                };
                let Ok(next_url) = current_verified.canonical_url.join(loc_str.trim()) else {
                    return Ok(FetchPageOutcome::BlockedByPolicy {
                        url: current_verified.canonical_url.as_str().to_string(),
                        reason: format!("не удалось разрешить относительный редирект '{loc_str}'"),
                    });
                };

                // Полная повторная SSRF/DNS-проверка следующего hop
                match self.ssrf_guard.verify_url(next_url.as_str()).await {
                    Ok(next_verified) => {
                        self.resolver.register_verified_target(&next_verified);
                        current_verified = next_verified;
                        redirect_count += 1;
                        continue;
                    }
                    Err(WebError::SsrfBlocked { url, reason }) => {
                        return Ok(FetchPageOutcome::BlockedByPolicy {
                            url,
                            reason: format!("редирект заблокирован SSRF: {reason}"),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }

            let final_url_str = current_verified.canonical_url.as_str().to_string();
            let etag = header_string(response.headers(), ETAG);
            let last_modified = header_string(response.headers(), LAST_MODIFIED);
            let max_age = parse_cache_control_max_age(
                header_string(response.headers(), CACHE_CONTROL).as_deref(),
            );

            if status == StatusCode::NOT_MODIFIED {
                return Ok(FetchPageOutcome::NotModified {
                    final_url: final_url_str,
                    fetched_at: Timestamp::now(),
                    etag,
                    last_modified,
                    cache_control_max_age_secs: max_age,
                });
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after_ms = header_string(response.headers(), RETRY_AFTER)
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|secs| secs.saturating_mul(1_000));
                return Ok(FetchPageOutcome::RateLimited {
                    url: final_url_str,
                    retry_after_ms,
                });
            }

            if !status.is_success() {
                return Ok(FetchPageOutcome::Failed {
                    url: final_url_str,
                    status: SourceFetchStatus::Failed,
                    reason: format!("HTTP статус {}", status.as_u16()),
                });
            }

            // Проверка Content-Type
            let content_type_raw = header_string(response.headers(), CONTENT_TYPE)
                .unwrap_or_else(|| "text/html".to_string());
            let mime_essence = content_type_raw
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();

            if !is_allowed_content_type(&mime_essence) {
                return Ok(FetchPageOutcome::BlockedByPolicy {
                    url: final_url_str,
                    reason: format!("неподдерживаемый Content-Type '{mime_essence}'"),
                });
            }

            // Предварительная проверка Content-Length, если сервер его прислал
            if let Some(cl_str) = header_string(response.headers(), CONTENT_LENGTH) {
                if let Ok(cl_bytes) = cl_str.trim().parse::<usize>() {
                    if cl_bytes > self.config.max_compressed_bytes
                        || cl_bytes > self.config.max_decompressed_bytes
                    {
                        return Ok(FetchPageOutcome::BlockedByPolicy {
                            url: final_url_str,
                            reason: format!(
                                "Content-Length ({cl_bytes} байт) превышает лимит ({} байт)",
                                self.config.max_compressed_bytes
                            ),
                        });
                    }
                }
            }

            let byte_limit = self
                .config
                .max_decompressed_bytes
                .min(self.config.max_compressed_bytes);
            let mut body_buf = Vec::with_capacity(byte_limit.min(65_536));
            let mut stream = response.bytes_stream();

            loop {
                let next_chunk = tokio::select! {
                    _ = cancel.cancelled() => return Err(WebError::Cancelled),
                    _ = tokio::time::sleep_until(page_deadline) => {
                        return Ok(FetchPageOutcome::Failed {
                            url: final_url_str,
                            status: SourceFetchStatus::Failed,
                            reason: "тайм-аут при потоковом чтении тела страницы".to_string(),
                        });
                    }
                    chunk = stream.next() => chunk,
                };

                let Some(chunk_res) = next_chunk else {
                    break;
                };
                let chunk = match chunk_res {
                    Ok(c) => c,
                    Err(e) => {
                        return Ok(FetchPageOutcome::Failed {
                            url: final_url_str,
                            status: SourceFetchStatus::Failed,
                            reason: format!("ошибка чтения тела ответа: {e}"),
                        });
                    }
                };

                if body_buf.len().saturating_add(chunk.len()) > byte_limit {
                    return Ok(FetchPageOutcome::BlockedByPolicy {
                        url: final_url_str,
                        reason: format!(
                            "размер тела страницы превысил лимит ({byte_limit} байт)"
                        ),
                    });
                }
                body_buf.extend_from_slice(&chunk);
            }

            let raw_byte_len = body_buf.len();
            let content_hash = compute_content_sha256(&body_buf);
            let body_text = String::from_utf8_lossy(&body_buf).into_owned();

            return Ok(FetchPageOutcome::Fetched(FetchedWebDocument {
                requested_url: raw_url.to_string(),
                final_url: final_url_str,
                status_code: status.as_u16(),
                content_type: mime_essence,
                body_text,
                raw_byte_len,
                content_hash,
                fetched_at: Timestamp::now(),
                etag,
                last_modified,
                cache_control_max_age_secs: max_age,
                redirect_count,
            }));
        }
    }

    fn domain_gate_for(&self, host: &str) -> (Arc<Semaphore>, Arc<TokenBucketLimiter>) {
        let key = host.trim_end_matches('.').to_ascii_lowercase();
        let mut map = self.domain_gates.lock().expect("domain_gates lock");
        let gate = map.entry(key).or_insert_with(|| DomainGate {
            semaphore: Arc::new(Semaphore::new(
                self.config.max_per_domain_concurrent_fetches.max(1),
            )),
            rate_limiter: Arc::new(TokenBucketLimiter::new(Duration::from_millis(
                self.config.min_domain_interval_ms.max(1),
            ))),
        });
        (gate.semaphore.clone(), gate.rate_limiter.clone())
    }
}

fn is_allowed_content_type(mime: &str) -> bool {
    matches!(
        mime,
        "" | "text/html" | "application/xhtml+xml" | "text/plain"
    )
}

fn header_string(headers: &reqwest::header::HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_cache_control_max_age(header_val: Option<&str>) -> Option<u64> {
    let raw = header_val?;
    for directive in raw.split(',') {
        let d = directive.trim().to_ascii_lowercase();
        if d == "no-store" || d == "no-cache" {
            return Some(0);
        }
        if let Some(rest) = d.strip_prefix("max-age=") {
            if let Ok(secs) = rest.trim_matches('"').parse::<u64>() {
                return Some(secs);
            }
        }
    }
    None
}