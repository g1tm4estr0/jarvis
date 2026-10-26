// src/web/mod.rs
pub mod cache;
pub mod extractor;
pub mod fetcher;
pub mod privacy;
pub mod profiles;
pub mod provider;
pub mod ssrf;
pub mod types;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::core::cpu_pool::CpuPool;
use crate::llm::prompt_builder::EvidenceBlock;
use crate::llm::token_budget::TokenBudgetManager;
use crate::skills::types::VerificationState;
use crate::web::cache::{CacheFreshnessClass, CacheLookupState, WebCacheStore};
use crate::web::extractor::{ExtractedWebPage, HtmlExtractor};
use crate::web::fetcher::{FetchPageOutcome, FetchedWebDocument, PublicWebFetcher};
use crate::web::privacy::OutboundPrivacyGuard;
use crate::web::profiles::{
    build_execution_plan, evaluate_snippet_coverage, normalize_aspects,
    plan_second_round_gap_queries,
};
use crate::web::provider::{
    DuckDuckGoHtmlProvider, ProviderHealthReport, ProviderSearchOutcome, ProviderSearchQuery,
    RawSearchHit, SearchProvider, SearxngProvider,
};
use crate::web::ssrf::{SsrfGuard, SsrfPolicy};
use crate::web::types::{
    compute_snippet_sha256, opt_ts_serde, AspectCoverageStatus, CoverageReport, CoverageStatus,
    EvidenceId, EvidenceItem, EvidenceKind, EvidenceLocator, EvidencePacket, FreshnessRequirement,
    LookupAvailability, LookupRequest, ProviderEngineDegradation, SourceFetchStatus, SourceKind,
    UnavailableReason, WebConfig, WebError, WebSource, WebSourceId,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSourceSnapshotCandidate {
    pub source_id: WebSourceId,
    pub final_url: String,
    pub title: String,
    #[serde(with = "opt_ts_serde")]
    pub fetched_at: Option<Timestamp>,
    pub content_hash: String,
    pub clean_text: String,
}

#[derive(Clone)]
pub struct WebLookupEngine {
    config: WebConfig,
    primary_provider: Arc<dyn SearchProvider>,
    experimental_fallback_provider: Option<Arc<dyn SearchProvider>>,
    privacy_guard: Arc<OutboundPrivacyGuard>,
    fetcher: Option<Arc<PublicWebFetcher>>,
    cache: Arc<WebCacheStore>,
    extractor: Arc<HtmlExtractor>,
    cpu_pool: Option<CpuPool>,
}

impl WebLookupEngine {
    pub fn new(
        config: WebConfig,
        primary_provider: Arc<dyn SearchProvider>,
        experimental_fallback_provider: Option<Arc<dyn SearchProvider>>,
        privacy_guard: Arc<OutboundPrivacyGuard>,
    ) -> Self {
        let ssrf_policy = SsrfPolicy::strict_public(
            config.fetcher.allow_http,
            config.fetcher.allowed_ports.clone(),
        );
        let fetcher = SsrfGuard::new_system(ssrf_policy)
            .ok()
            .and_then(|g| PublicWebFetcher::new(config.fetcher.clone(), Arc::new(g)).ok())
            .map(Arc::new);
        let cache = Arc::new(WebCacheStore::new(config.cache.clone()));
        let extractor = Arc::new(HtmlExtractor::new(
            config.fetcher.max_html_parse_bytes,
            24,
        ));

        Self {
            config,
            primary_provider,
            experimental_fallback_provider,
            privacy_guard,
            fetcher,
            cache,
            extractor,
            cpu_pool: None,
        }
    }

    pub fn with_fetcher_and_cache(
        config: WebConfig,
        primary_provider: Arc<dyn SearchProvider>,
        experimental_fallback_provider: Option<Arc<dyn SearchProvider>>,
        privacy_guard: Arc<OutboundPrivacyGuard>,
        fetcher: Arc<PublicWebFetcher>,
        cache: Arc<WebCacheStore>,
    ) -> Self {
        let extractor = Arc::new(HtmlExtractor::new(
            config.fetcher.max_html_parse_bytes,
            24,
        ));
        Self {
            config,
            primary_provider,
            experimental_fallback_provider,
            privacy_guard,
            fetcher: Some(fetcher),
            cache,
            extractor,
            cpu_pool: None,
        }
    }

    pub fn with_cpu_pool(mut self, cpu_pool: CpuPool) -> Self {
        self.cpu_pool = Some(cpu_pool);
        self
    }

    pub fn from_config(config: WebConfig, known_secrets: Vec<String>) -> Result<Self, WebError> {
        config.validate()?;

        let searxng = Arc::new(SearxngProvider::new(config.searxng.clone())?);
        let ddg: Option<Arc<dyn SearchProvider>> = if config.duckduckgo_html.enabled {
            Some(Arc::new(DuckDuckGoHtmlProvider::new(
                config.duckduckgo_html.clone(),
            )?))
        } else {
            None
        };

        let privacy_guard = Arc::new(OutboundPrivacyGuard::new(known_secrets, Vec::new()));
        let ssrf_policy = SsrfPolicy::strict_public(
            config.fetcher.allow_http,
            config.fetcher.allowed_ports.clone(),
        );
        let ssrf_guard = Arc::new(SsrfGuard::new_system(ssrf_policy)?);
        let fetcher = Arc::new(PublicWebFetcher::new(config.fetcher.clone(), ssrf_guard)?);
        let cache = Arc::new(WebCacheStore::new(config.cache.clone()));
        let extractor = Arc::new(HtmlExtractor::new(
            config.fetcher.max_html_parse_bytes,
            24,
        ));

        Ok(Self {
            config,
            primary_provider: searxng,
            experimental_fallback_provider: ddg,
            privacy_guard,
            fetcher: Some(fetcher),
            cache,
            extractor,
            cpu_pool: None,
        })
    }

    pub fn config(&self) -> &WebConfig {
        &self.config
    }

    pub fn privacy_guard(&self) -> &Arc<OutboundPrivacyGuard> {
        &self.privacy_guard
    }

    pub fn cache(&self) -> &Arc<WebCacheStore> {
        &self.cache
    }
    pub async fn lookup(
        &self,
        request: LookupRequest,
        cancel: CancellationToken,
    ) -> Result<EvidencePacket, WebError> {
        if cancel.is_cancelled() {
            return Err(WebError::Cancelled);
        }

        let started_at = Instant::now();
        let deadline = started_at + request.deadline_duration();

        // Выбираем активного провайдера
        let active_provider: Arc<dyn SearchProvider> = if self.primary_provider.is_enabled() {
            self.primary_provider.clone()
        } else if let Some(fb) = &self.experimental_fallback_provider {
            if fb.is_enabled() {
                fb.clone()
            } else {
                return Ok(build_unavailable_packet(
                    &request,
                    self.primary_provider.name(),
                    UnavailableReason::AllProvidersDisabled,
                    "Все поисковые провайдеры отключены в конфигурации.".to_string(),
                    None,
                    started_at.elapsed().as_millis() as u64,
                ));
            }
        } else {
            return Ok(build_unavailable_packet(
                &request,
                self.primary_provider.name(),
                UnavailableReason::AllProvidersDisabled,
                "Основной провайдер SearXNG отключён, а экспериментальный резерв не активирован."
                    .to_string(),
                None,
                started_at.elapsed().as_millis() as u64,
            ));
        };

        let plan = build_execution_plan(&request, &self.config);

        // Проверяем все запланированные запросы первого раунда через OutboundPrivacyGuard
        let mut validated_round1 = Vec::with_capacity(plan.round1_queries.len());
        for (aspect, raw_q) in &plan.round1_queries {
            let validated = self.privacy_guard.validate_query(
                raw_q,
                &request.privacy,
                active_provider.name(),
            )?;
            validated_round1.push((aspect.clone(), validated.sanitized_query));
        }

        let mut executed_queries = Vec::new();
        let mut degraded_engines: Vec<ProviderEngineDegradation> = Vec::new();
        let mut sources: Vec<WebSource> = Vec::new();
        let mut evidence: Vec<EvidenceItem> = Vec::new();
        let mut url_to_source_id: BTreeMap<String, WebSourceId> = BTreeMap::new();
        let mut aspect_to_sources: BTreeMap<String, Vec<WebSourceId>> = BTreeMap::new();

        // Выполняем первый раунд
        let round1_outcomes = self
            .execute_query_batch(
                &active_provider,
                &validated_round1,
                &request,
                plan.budget.max_parallel_queries,
                plan.budget.max_sources,
                deadline,
                &cancel,
            )
            .await?;

        let mut first_unavailable: Option<(UnavailableReason, String, Option<u64>)> = None;
        let mut any_query_succeeded = false;

        for (aspect, query_str, outcome) in round1_outcomes {
            executed_queries.push(query_str.clone());
            match outcome {
                ProviderSearchOutcome::Success {
                    provider: _,
                    hits,
                    degraded_engines: deg,
                } => {
                    any_query_succeeded = true;
                    merge_degradations(&mut degraded_engines, deg);
                    ingest_hits_into_packet(
                        active_provider.name(),
                        &aspect,
                        &query_str,
                        hits,
                        plan.budget.max_sources,
                        &mut sources,
                        &mut evidence,
                        &mut url_to_source_id,
                        &mut aspect_to_sources,
                    );
                }
                ProviderSearchOutcome::Unavailable {
                    reason,
                    diagnostic,
                    retry_after_ms,
                    ..
                } => {
                    if first_unavailable.is_none() {
                        first_unavailable = Some((reason, diagnostic, retry_after_ms));
                    }
                }
            }
        }

        if !any_query_succeeded {
            let (reason, diagnostic, retry_after_ms) = first_unavailable.unwrap_or((
                UnavailableReason::ConnectionRefused,
                "Провайдер поиска не вернул успешного ответа.".to_string(),
                None,
            ));
            return Ok(build_unavailable_packet(
                &request,
                active_provider.name(),
                reason,
                diagnostic,
                retry_after_ms,
                started_at.elapsed().as_millis() as u64,
            ));
        }

        // Оцениваем покрытие после первого раунда для возможного второго раунда в Research
        let round1_aspect_statuses: Vec<AspectCoverageStatus> = plan
            .round1_queries
            .iter()
            .map(|(aspect, _)| {
                let ids = aspect_to_sources.get(aspect).cloned().unwrap_or_default();
                AspectCoverageStatus {
                    has_snippet_match: !ids.is_empty(),
                    aspect: aspect.clone(),
                    covered_by_sources: ids,
                    has_verified_fulltext: false,
                    conflict_note: None,
                }
            })
            .collect();

        let round2_raw = plan_second_round_gap_queries(&request, &plan, &round1_aspect_statuses);
        if !round2_raw.is_empty()
            && sources.len() < plan.budget.max_sources
            && Instant::now() < deadline
        {
            let mut validated_round2 = Vec::new();
            for (aspect, raw_q) in &round2_raw {
                let validated = self.privacy_guard.validate_query(
                    raw_q,
                    &request.privacy,
                    active_provider.name(),
                )?;
                validated_round2.push((aspect.clone(), validated.sanitized_query));
            }

            let round2_outcomes = self
                .execute_query_batch(
                    &active_provider,
                    &validated_round2,
                    &request,
                    plan.budget.max_parallel_queries,
                    plan.budget.max_sources,
                    deadline,
                    &cancel,
                )
                .await?;

            for (aspect, query_str, outcome) in round2_outcomes {
                executed_queries.push(query_str.clone());
                if let ProviderSearchOutcome::Success {
                    hits,
                    degraded_engines: deg,
                    ..
                } = outcome
                {
                    merge_degradations(&mut degraded_engines, deg);
                    ingest_hits_into_packet(
                        active_provider.name(),
                        &aspect,
                        &query_str,
                        hits,
                        plan.budget.max_sources,
                        &mut sources,
                        &mut evidence,
                        &mut url_to_source_id,
                        &mut aspect_to_sources,
                    );
                }
            }
        }

        // Этап 4B: загрузка и извлечение полного текста страниц в рамках plan.budget.max_pages_to_fetch
        if self.config.fetcher.enabled && plan.budget.max_pages_to_fetch > 0 {
            self.fetch_and_enrich_sources(
                &request,
                plan.budget.max_pages_to_fetch,
                &mut sources,
                &mut evidence,
                &mut aspect_to_sources,
                deadline,
                &cancel,
            )
            .await?;
        }

        let aspect_matches_vec: Vec<(String, Vec<WebSourceId>)> =
            aspect_to_sources.into_iter().collect();
        let coverage =
            evaluate_snippet_coverage(&request, &plan, &sources, &aspect_matches_vec);

        Ok(EvidencePacket {
            depth: request.depth,
            answer_form: request.answer_form,
            availability: LookupAvailability::Available {
                provider: active_provider.name().to_string(),
                degraded_engines,
            },
            executed_queries,
            sources,
            evidence,
            coverage,
            elapsed_ms: started_at.elapsed().as_millis() as u64,
        })
    }

    /// Проверяет, что идентификатор цитаты (`EvidenceId`) или источника (`WebSourceId`)
    /// реально присутствует в `EvidencePacket` и разрешается в сохранённый `WebSource` (Пункт 10).
    pub fn verify_citation_id<'a>(
        &self,
        packet: &'a EvidencePacket,
        citation_id: &str,
    ) -> Result<(&'a EvidenceItem, &'a WebSource), WebError> {
        let trimmed = citation_id.trim();
        if let Some(ev) = packet.evidence.iter().find(|e| e.id.as_str() == trimmed) {
            if let Some(src) = packet.find_source(&ev.source_id) {
                return Ok((ev, src));
            }
        }
        if let Some(src) = packet.sources.iter().find(|s| s.id.as_str() == trimmed) {
            if let Some(ev) = packet.evidence.iter().find(|e| e.source_id == src.id) {
                return Ok((ev, src));
            }
        }
        Err(WebError::UnknownCitationId(trimmed.to_string()))
    }

    /// Явно подготавливает проверенный загруженный веб-источник для сохранения в `SourceSnapshot` Wiki
    /// (Связь с Этапом 2: только по явному запросу к конкретному источнику, а не весь кэш автоматически).
    pub fn export_verified_snapshot_candidate(
        &self,
        packet: &EvidencePacket,
        source_id: &WebSourceId,
    ) -> Option<WebSourceSnapshotCandidate> {
        let source = packet.find_source(source_id)?;
        if source.fetch_status != SourceFetchStatus::Fetched {
            return None;
        }
        let final_url = source.final_url.clone()?;
        let content_hash = source.content_hash.clone()?;
        let extracted = self.cache.get_extracted_page(&content_hash)?;

        Some(WebSourceSnapshotCandidate {
            source_id: source.id.clone(),
            final_url,
            title: extracted
                .title
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| source.title.clone()),
            fetched_at: source.fetched_at,
            content_hash,
            clean_text: extracted.clean_full_text,
        })
    }

    pub async fn to_prompt_evidence_blocks(
        &self,
        packet: &EvidencePacket,
        max_evidence_tokens: u32,
        budget_mgr: Option<&TokenBudgetManager>,
    ) -> Vec<EvidenceBlock> {
        let mut blocks = Vec::new();
        let mut used_tokens = 0u32;

        for (idx, item) in packet.evidence.iter().enumerate() {
            let Some(source) = packet.find_source(&item.source_id) else {
                continue;
            };

            let url_or_origin = source
                .final_url
                .as_deref()
                .unwrap_or(&source.search_result_url)
                .to_string();

            let formatted_snippet = format!(
                "[verification={:?}, fetch_status={:?}] {}",
                item.verification_state, source.fetch_status, item.exact_quote
            );

            let token_cost = if let Some(mgr) = budget_mgr {
                mgr.count_tokens_or_heuristic(&formatted_snippet).await.tokens
            } else {
                item.estimated_tokens.max(1)
            };

            if used_tokens.saturating_add(token_cost) > max_evidence_tokens && !blocks.is_empty() {
                break;
            }
            used_tokens = used_tokens.saturating_add(token_cost);

            blocks.push(EvidenceBlock {
                evidence_id: item.id.0.clone(),
                source_title: source.title.clone(),
                url_or_origin,
                snippet: formatted_snippet,
                is_primary: idx == 0,
                token_cost,
            });
        }

        blocks
    }

    pub async fn check_primary_provider_health(
        &self,
        cancel: CancellationToken,
    ) -> ProviderHealthReport {
        let probe_query = ProviderSearchQuery {
            query: "jarvis healthcheck".to_string(),
            language: self.config.searxng.default_language.clone(),
            locale: "ru-RU".to_string(),
            freshness: FreshnessRequirement::Any,
            max_results: 1,
            page_no: 1,
        };
        let deadline = Instant::now() + std::time::Duration::from_millis(3_000);

        match self
            .primary_provider
            .search(&probe_query, deadline, cancel)
            .await
        {
            Ok(ProviderSearchOutcome::Success {
                provider,
                degraded_engines,
                ..
            }) => {
                let diag = if degraded_engines.is_empty() {
                    "OK (format=json доступен)".to_string()
                } else {
                    format!(
                        "OK (format=json доступен; частичный отказ движков: {})",
                        degraded_engines.len()
                    )
                };
                ProviderHealthReport {
                    provider,
                    available: true,
                    reason: None,
                    diagnostic: diag,
                }
            }
            Ok(ProviderSearchOutcome::Unavailable {
                provider,
                reason,
                diagnostic,
                ..
            }) => ProviderHealthReport {
                provider,
                available: false,
                reason: Some(reason),
                diagnostic,
            },
            Err(err) => ProviderHealthReport {
                provider: self.primary_provider.name().to_string(),
                available: false,
                reason: Some(UnavailableReason::ConnectionRefused),
                diagnostic: err.to_string(),
            },
        }
    }

    async fn execute_query_batch(
        &self,
        provider: &Arc<dyn SearchProvider>,
        queries: &[(String, String)],
        request: &LookupRequest,
        max_parallel: usize,
        max_results_per_query: usize,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Vec<(String, String, ProviderSearchOutcome)>, WebError> {
        let semaphore = Arc::new(Semaphore::new(max_parallel.max(1)));
        let mut futures = Vec::with_capacity(queries.len());

        for (aspect, query_str) in queries {
            let sem = semaphore.clone();
            let prov = provider.clone();
            let cancel_clone = cancel.clone();
            let aspect_owned = aspect.clone();
            let query_owned = query_str.clone();
            let language = request.language.clone();
            let locale = request.locale.clone();
            let freshness = request.freshness;

            futures.push(async move {
                let _permit = tokio::select! {
                    _ = cancel_clone.cancelled() => return Err(WebError::Cancelled),
                    res = sem.acquire_owned() => res.map_err(|_| WebError::Cancelled)?,
                };

                if let Some(cached_hits) =
                    self.cache
                        .get_search_hits(&query_owned, &language, freshness, Timestamp::now())
                {
                    return Ok::<(String, String, ProviderSearchOutcome), WebError>((
                        aspect_owned,
                        query_owned,
                        ProviderSearchOutcome::Success {
                            provider: prov.name().to_string(),
                            hits: cached_hits,
                            degraded_engines: Vec::new(),
                        },
                    ));
                }

                let pq = ProviderSearchQuery {
                    query: query_owned.clone(),
                    language: language.clone(),
                    locale,
                    freshness,
                    max_results: max_results_per_query.max(1),
                    page_no: 1,
                };

                let outcome = prov.search(&pq, deadline, cancel_clone).await?;
                if let ProviderSearchOutcome::Success { ref hits, .. } = outcome {
                    self.cache.put_search_hits(
                        &query_owned,
                        &language,
                        freshness,
                        hits.clone(),
                        Timestamp::now(),
                    );
                }
                Ok::<(String, String, ProviderSearchOutcome), WebError>((
                    aspect_owned,
                    query_owned,
                    outcome,
                ))
            });
        }

        let results = join_all(futures).await;
        let mut out = Vec::with_capacity(results.len());
        for res in results {
            out.push(res?);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_and_enrich_sources(
        &self,
        request: &LookupRequest,
        max_pages_to_fetch: usize,
        sources: &mut [WebSource],
        evidence: &mut Vec<EvidenceItem>,
        aspect_to_sources: &mut BTreeMap<String, Vec<WebSourceId>>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<(), WebError> {
        let Some(fetcher) = &self.fetcher else {
            return Ok(());
        };
        if sources.is_empty() || Instant::now() >= deadline {
            return Ok(());
        }

        let target_aspects =
            normalize_aspects(request.primary_query.trim(), &request.aspects);

        let mut fetch_futures = Vec::new();
        for (idx, src) in sources.iter_mut().enumerate() {
            if idx >= max_pages_to_fetch {
                src.fetch_status = SourceFetchStatus::SkippedByBudget;
                continue;
            }
            let url = src.search_result_url.clone();
            let source_id = src.id.clone();
            let source_kind = src.source_kind;
            let freshness = request.freshness;
            let fetcher_clone = fetcher.clone();
            let cache_clone = self.cache.clone();
            let cancel_clone = cancel.clone();

            fetch_futures.push(async move {
                let doc_res = fetch_or_revalidate_document(
                    &fetcher_clone,
                    &cache_clone,
                    &url,
                    source_kind,
                    freshness,
                    deadline,
                    cancel_clone,
                )
                .await;
                (idx, source_id, doc_res)
            });
        }

        let outcomes = join_all(fetch_futures).await;
        let mut seen_final_urls: BTreeSet<String> = BTreeSet::new();
        let mut seen_content_hashes: BTreeSet<String> = BTreeSet::new();

        for (idx, source_id, outcome_res) in outcomes {
            if cancel.is_cancelled() {
                return Err(WebError::Cancelled);
            }
            let outcome = outcome_res?;
            let src = &mut sources[idx];

            match outcome {
                FetchPageOutcome::Fetched(doc) => {
                    let canonical_final = normalize_url_key(&doc.final_url);
                    let is_dup_page = !seen_final_urls.insert(canonical_final)
                        || !seen_content_hashes.insert(doc.content_hash.clone());

                    src.final_url = Some(doc.final_url.clone());
                    src.fetched_at = Some(doc.fetched_at);
                    src.content_hash = Some(doc.content_hash.clone());
                    src.fetch_status = SourceFetchStatus::Fetched;

                    if is_dup_page {
                        continue;
                    }

                    let extracted_opt: Option<ExtractedWebPage> = if let Some(cached_ext) =
                        self.cache.get_extracted_page(&doc.content_hash)
                    {
                        Some(cached_ext)
                    } else {
                        let ext_res = if let Some(pool) = &self.cpu_pool {
                            self.extractor
                                .extract_on_cpu_pool(
                                    pool,
                                    doc.final_url.clone(),
                                    doc.content_hash.clone(),
                                    doc.body_text.clone(),
                                    doc.content_type.clone(),
                                )
                                .await
                        } else {
                            self.extractor.extract_deterministic(
                                &doc.final_url,
                                &doc.content_hash,
                                &doc.body_text,
                                &doc.content_type,
                            )
                        };
                        if let Ok(page) = ext_res {
                            self.cache.put_extracted_page(page.clone());
                            Some(page)
                        } else {
                            None
                        }
                    };

                    if let Some(page) = extracted_opt {
                        if let Some(ref page_title) = page.title {
                            if !page_title.is_empty() && src.title.trim().is_empty() {
                                src.title = page_title.clone();
                            }
                        }

                        let aspect_key = target_aspects.join("|");
                        let selected_items = if let Some(cached_ev) =
                            self.cache
                                .get_selected_evidence(&doc.content_hash, &aspect_key)
                        {
                            cached_ev
                        } else {
                            let items = self.extractor.select_relevant_evidence(
                                &source_id,
                                &page,
                                &target_aspects,
                                2,
                            );
                            self.cache.put_selected_evidence(
                                &doc.content_hash,
                                &aspect_key,
                                items.clone(),
                            );
                            items
                        };

                        for mut item in selected_items {
                            item.id = EvidenceId(format!("webev-{}", evidence.len() + 1));
                            let aspect_entry = aspect_to_sources
                                .entry(item.relevant_aspect.clone())
                                .or_default();
                            if !aspect_entry.contains(&source_id) {
                                aspect_entry.push(source_id.clone());
                            }
                            evidence.push(item);
                        }
                    }
                }
                FetchPageOutcome::BlockedByPolicy { .. } => {
                    src.fetch_status = SourceFetchStatus::BlockedByPolicy;
                }
                FetchPageOutcome::RateLimited { .. } | FetchPageOutcome::Failed { .. } => {
                    src.fetch_status = SourceFetchStatus::Failed;
                }
                FetchPageOutcome::NotModified { .. } => {
                    src.fetch_status = SourceFetchStatus::Failed;
                }
            }
        }

        // Помещаем полнотекстовые цитаты перед сниппетными для приоритетной упаковки в контекст
        evidence.sort_by_key(|ev| match ev.kind {
            EvidenceKind::FullTextExcerpt => 0u8,
            EvidenceKind::SnippetOnly => 1u8,
        });

        Ok(())
    }
}

async fn fetch_or_revalidate_document(
    fetcher: &Arc<PublicWebFetcher>,
    cache: &Arc<WebCacheStore>,
    url: &str,
    source_kind: SourceKind,
    freshness: FreshnessRequirement,
    deadline: Instant,
    cancel: CancellationToken,
) -> Result<FetchPageOutcome, WebError> {
    let now = Timestamp::now();
    let freshness_class = match source_kind {
        SourceKind::NewsOrArticle => CacheFreshnessClass::Volatile,
        SourceKind::OfficialDocumentation => CacheFreshnessClass::ImmutableOrReference,
        _ => CacheFreshnessClass::Standard,
    };

    match cache.get_http_document(url, freshness, now) {
        CacheLookupState::Fresh(doc) => Ok(FetchPageOutcome::Fetched(doc)),
        CacheLookupState::Stale {
            value: stale_doc,
            validators,
            ..
        } => {
            let has_validators = validators.etag.is_some() || validators.last_modified.is_some();
            let cond = if has_validators {
                Some(&validators)
            } else {
                None
            };
            let outcome = fetcher.fetch_page(url, cond, deadline, cancel).await?;
            match outcome {
                FetchPageOutcome::Fetched(fresh_doc) => {
                    cache.put_http_document(
                        fresh_doc.clone(),
                        freshness_class,
                        fresh_doc.fetched_at,
                    );
                    Ok(FetchPageOutcome::Fetched(fresh_doc))
                }
                FetchPageOutcome::NotModified {
                    fetched_at,
                    cache_control_max_age_secs,
                    ..
                } => {
                    let refreshed: FetchedWebDocument = cache
                        .refresh_http_document_timestamp(
                            url,
                            fetched_at,
                            cache_control_max_age_secs,
                        )
                        .unwrap_or_else(|| {
                            let mut d = stale_doc;
                            d.fetched_at = fetched_at;
                            d
                        });
                    Ok(FetchPageOutcome::Fetched(refreshed))
                }
                other => {
                    // В соответствии с п. 7: stale cache НЕ выдаётся как свежее подтверждение
                    Ok(other)
                }
            }
        }
        CacheLookupState::Miss => {
            let outcome = fetcher.fetch_page(url, None, deadline, cancel).await?;
            if let FetchPageOutcome::Fetched(ref doc) = outcome {
                cache.put_http_document(doc.clone(), freshness_class, doc.fetched_at);
            }
            Ok(outcome)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ingest_hits_into_packet(
    provider_name: &str,
    aspect: &str,
    query_str: &str,
    hits: Vec<RawSearchHit>,
    max_sources: usize,
    sources: &mut Vec<WebSource>,
    evidence: &mut Vec<EvidenceItem>,
    url_to_source_id: &mut BTreeMap<String, WebSourceId>,
    aspect_to_sources: &mut BTreeMap<String, Vec<WebSourceId>>,
) {
    for (idx, hit) in hits.into_iter().enumerate() {
        let canonical_key = normalize_url_key(&hit.url);
        if canonical_key.is_empty() {
            continue;
        }

        let snippet_text = if hit.snippet.trim().is_empty() {
            hit.title.trim().to_string()
        } else {
            hit.snippet.trim().to_string()
        };

        let source_id = if let Some(existing_id) = url_to_source_id.get(&canonical_key) {
            existing_id.clone()
        } else {
            if sources.len() >= max_sources {
                continue;
            }
            let new_id = WebSourceId(format!("websrc-{}", sources.len() + 1));
            let snippet_hash = compute_snippet_sha256(&snippet_text);

            // В Части 4A (сниппет-режим):
            // - search_result_url и snippet_hash известны сразу;
            // - final_url, content_hash и fetched_at строго None (не выдумываются);
            // - fetch_status = SourceFetchStatus::NotFetched.
            let source = WebSource {
                id: new_id.clone(),
                search_result_url: hit.url.clone(),
                final_url: None,
                title: hit.title.clone(),
                fetched_at: None,
                published_at: hit.published_date.clone(),
                snippet_hash,
                content_hash: None,
                source_kind: SourceKind::classify_by_url(&hit.url),
                fetch_status: SourceFetchStatus::NotFetched,
                provider_name: provider_name.to_string(),
                upstream_engines: hit.engines.clone(),
            };
            sources.push(source);
            url_to_source_id.insert(canonical_key, new_id.clone());
            new_id
        };

        let aspect_entry = aspect_to_sources.entry(aspect.to_string()).or_default();
        if !aspect_entry.contains(&source_id) {
            aspect_entry.push(source_id.clone());
        }

        let ev_id = EvidenceId(format!("webev-{}", evidence.len() + 1));
        let estimated_tokens = estimate_tokens_fast(&snippet_text);

        evidence.push(EvidenceItem {
            id: ev_id,
            source_id,
            exact_quote: snippet_text,
            locator: EvidenceLocator::SearchResultRank {
                query: query_str.to_string(),
                rank: idx + 1,
            },
            relevant_aspect: aspect.to_string(),
            kind: EvidenceKind::SnippetOnly,
            // Инвариант N12 и п. 4/9: сниппет без загрузки и проверки страницы остаётся Unverified
            verification_state: VerificationState::Unverified,
            limitations: vec![
                "snippet_only_not_fetched".to_string(),
                "unverified_search_snippet".to_string(),
            ],
            estimated_tokens,
        });
    }
}

fn normalize_url_key(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        parsed.set_fragment(None);
        parsed.as_str().trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    }
}

fn merge_degradations(
    target: &mut Vec<ProviderEngineDegradation>,
    incoming: Vec<ProviderEngineDegradation>,
) {
    let mut seen: BTreeSet<(String, String)> = target
        .iter()
        .map(|d| (d.engine.clone(), d.reason.clone()))
        .collect();
    for item in incoming {
        if seen.insert((item.engine.clone(), item.reason.clone())) {
            target.push(item);
        }
    }
}

fn estimate_tokens_fast(text: &str) -> u32 {
    let chars = text.chars().count() as u32;
    (chars / 3).max(4)
}

fn build_unavailable_packet(
    request: &LookupRequest,
    provider: &str,
    reason: UnavailableReason,
    diagnostic: String,
    retry_after_ms: Option<u64>,
    elapsed_ms: u64,
) -> EvidencePacket {
    let unverified = if request.aspects.is_empty() {
        vec![request.primary_query.trim().to_string()]
    } else {
        request.aspects.clone()
    };

    EvidencePacket {
        depth: request.depth,
        answer_form: request.answer_form,
        availability: LookupAvailability::Unavailable {
            provider: provider.to_string(),
            reason,
            diagnostic: diagnostic.clone(),
            retry_after_ms,
        },
        executed_queries: Vec::new(),
        sources: Vec::new(),
        evidence: Vec::new(),
        coverage: CoverageReport {
            status: CoverageStatus::Unavailable,
            aspects: Vec::new(),
            covered_aspects: Vec::new(),
            unverified_or_missing_aspects: unverified,
            conflicts: Vec::new(),
            sufficiency_notes: vec![diagnostic],
        },
        elapsed_ms,
    }
}