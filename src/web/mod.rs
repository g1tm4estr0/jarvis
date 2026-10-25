// src/web/mod.rs
pub mod privacy;
pub mod profiles;
pub mod provider;
pub mod types;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::llm::prompt_builder::EvidenceBlock;
use crate::llm::token_budget::TokenBudgetManager;
use crate::skills::types::VerificationState;
use crate::web::privacy::OutboundPrivacyGuard;
use crate::web::profiles::{
    build_execution_plan, evaluate_snippet_coverage, plan_second_round_gap_queries,
};
use crate::web::provider::{
    DuckDuckGoHtmlProvider, ProviderHealthReport, ProviderSearchOutcome, ProviderSearchQuery,
    RawSearchHit, SearchProvider, SearxngProvider,
};
use crate::web::types::{
    compute_snippet_sha256, AspectCoverageStatus, CoverageReport, CoverageStatus, EvidenceId,
    EvidenceItem, EvidenceKind, EvidenceLocator, EvidencePacket, FreshnessRequirement,
    LookupAvailability, LookupRequest, ProviderEngineDegradation, SourceFetchStatus, SourceKind,
    UnavailableReason, WebConfig, WebError, WebSource, WebSourceId,
};

#[derive(Clone)]
pub struct WebLookupEngine {
    config: WebConfig,
    primary_provider: Arc<dyn SearchProvider>,
    experimental_fallback_provider: Option<Arc<dyn SearchProvider>>,
    privacy_guard: Arc<OutboundPrivacyGuard>,
}

impl WebLookupEngine {
    pub fn new(
        config: WebConfig,
        primary_provider: Arc<dyn SearchProvider>,
        experimental_fallback_provider: Option<Arc<dyn SearchProvider>>,
        privacy_guard: Arc<OutboundPrivacyGuard>,
    ) -> Self {
        Self {
            config,
            primary_provider,
            experimental_fallback_provider,
            privacy_guard,
        }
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

        Ok(Self {
            config,
            primary_provider: searxng,
            experimental_fallback_provider: ddg,
            privacy_guard,
        })
    }

    pub fn config(&self) -> &WebConfig {
        &self.config
    }

    pub fn privacy_guard(&self) -> &Arc<OutboundPrivacyGuard> {
        &self.privacy_guard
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

                let pq = ProviderSearchQuery {
                    query: query_owned.clone(),
                    language,
                    locale,
                    freshness,
                    max_results: max_results_per_query.max(1),
                    page_no: 1,
                };

                let outcome = prov.search(&pq, deadline, cancel_clone).await?;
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