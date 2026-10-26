// src/web/profiles.rs
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::web::types::{
    AspectCoverageStatus, CoverageReport, CoverageStatus, LookupBudget, LookupDepth, LookupRequest,
    SourceFetchStatus, WebConfig, WebSource, WebSourceId,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionProfilePlan {
    pub depth: LookupDepth,
    pub budget: LookupBudget,
    /// Список пар `(aspect_name, search_query)` для первого раунда.
    pub round1_queries: Vec<(String, String)>,
    pub allow_second_round_for_gaps: bool,
    /// Допустим ли сниппет как основа первичного ответа (только с явной маркировкой Unverified).
    pub snippet_sufficient_for_primary_answer: bool,
}

/// Строит детерминированный план выполнения по профилю `LookupDepth`.
/// Важно (п. 1 и п. 4): `AnswerForm` (`Brief` / `Normal` / `Detailed`) НЕ меняет глубину проверки.
pub fn build_execution_plan(request: &LookupRequest, config: &WebConfig) -> ExecutionProfilePlan {
    let primary_trimmed = request.primary_query.trim().to_string();
    let normalized_aspects = normalize_aspects(&primary_trimmed, &request.aspects);

    let default_budget = match request.depth {
        LookupDepth::Fast => LookupBudget {
            max_queries: 1,
            max_parallel_queries: 1,
            max_sources: config.fast_max_sources.max(1),
            max_pages_to_fetch: if config.fetcher.enabled {
                config.fast_max_pages_to_fetch
            } else {
                0
            },
            max_evidence_tokens: config.default_max_evidence_tokens,
        },
        LookupDepth::Standard => LookupBudget {
            max_queries: normalized_aspects.len().clamp(1, 3),
            max_parallel_queries: config.max_parallel_queries.clamp(1, 3),
            max_sources: config.standard_max_sources.max(2),
            max_pages_to_fetch: if config.fetcher.enabled {
                config.standard_max_pages_to_fetch
            } else {
                0
            },
            max_evidence_tokens: config.default_max_evidence_tokens,
        },
        LookupDepth::Research => LookupBudget {
            max_queries: (normalized_aspects.len() * 2).clamp(2, 6),
            max_parallel_queries: config.max_parallel_queries.clamp(1, 4),
            max_sources: config.research_max_sources.max(4),
            max_pages_to_fetch: if config.fetcher.enabled {
                config.research_max_pages_to_fetch
            } else {
                0
            },
            max_evidence_tokens: config.default_max_evidence_tokens,
        },
    };

    let mut effective_budget = request.budget.clone().unwrap_or(default_budget);
    effective_budget.max_queries = effective_budget.max_queries.max(1);
    effective_budget.max_parallel_queries = effective_budget
        .max_parallel_queries
        .clamp(1, config.max_parallel_queries.max(1));
    if !config.fetcher.enabled {
        effective_budget.max_pages_to_fetch = 0;
    } else {
        effective_budget.max_pages_to_fetch = effective_budget
            .max_pages_to_fetch
            .min(effective_budget.max_sources.max(1));
    }

    let round1_queries = match request.depth {
        LookupDepth::Fast => {
            vec![(
                normalized_aspects
                    .first()
                    .cloned()
                    .unwrap_or_else(|| primary_trimmed.clone()),
                primary_trimmed,
            )]
        }
        LookupDepth::Standard => normalized_aspects
            .into_iter()
            .take(effective_budget.max_queries)
            .map(|aspect| {
                let query = compose_aspect_query(&primary_trimmed, &aspect);
                (aspect, query)
            })
            .collect(),
        LookupDepth::Research => {
            // В первом раунде Research оставляем резерв бюджета на возможный второй раунд по пробелам
            let round1_cap = if effective_budget.max_queries > 1 {
                (effective_budget.max_queries + 1) / 2
            } else {
                1
            };
            normalized_aspects
                .into_iter()
                .take(round1_cap)
                .map(|aspect| {
                    let query = compose_aspect_query(&primary_trimmed, &aspect);
                    (aspect, query)
                })
                .collect()
        }
    };

    ExecutionProfilePlan {
        depth: request.depth,
        budget: effective_budget,
        round1_queries,
        allow_second_round_for_gaps: matches!(request.depth, LookupDepth::Research),
        snippet_sufficient_for_primary_answer: matches!(request.depth, LookupDepth::Fast),
    }
}

/// Строит запросы второго раунда только для профиля `Research` и только по оставшимся пробелам,
/// в пределах общего `plan.budget.max_queries`.
pub fn plan_second_round_gap_queries(
    request: &LookupRequest,
    plan: &ExecutionProfilePlan,
    round1_coverage: &[AspectCoverageStatus],
) -> Vec<(String, String)> {
    if !plan.allow_second_round_for_gaps {
        return Vec::new();
    }

    let remaining_query_budget = plan
        .budget
        .max_queries
        .saturating_sub(plan.round1_queries.len());
    if remaining_query_budget == 0 {
        return Vec::new();
    }

    let primary_trimmed = request.primary_query.trim();
    let mut second_round = Vec::new();
    let mut seen_aspects: BTreeSet<String> = BTreeSet::new();

    // 1. Аспекты из первого раунда, которые не получили ни одного релевантного сниппета
    for status in round1_coverage {
        if !status.has_snippet_match && seen_aspects.insert(status.aspect.clone()) {
            let refined_query = format!("{primary_trimmed} {} подробности", status.aspect);
            second_round.push((status.aspect.clone(), refined_query));
            if second_round.len() >= remaining_query_budget {
                return second_round;
            }
        }
    }

    // 2. Явные аспекты из запроса, которые не поместились в первый раунд
    let all_aspects = normalize_aspects(primary_trimmed, &request.aspects);
    let already_queried: BTreeSet<&str> = plan
        .round1_queries
        .iter()
        .map(|(a, _)| a.as_str())
        .collect();

    for aspect in all_aspects {
        if !already_queried.contains(aspect.as_str()) && seen_aspects.insert(aspect.clone()) {
            let query = compose_aspect_query(primary_trimmed, &aspect);
            second_round.push((aspect, query));
            if second_round.len() >= remaining_query_budget {
                break;
            }
        }
    }

    second_round
}

/// Оценивает покрытие аспектов по итогам поиска и загрузки страниц.
/// В соответствии с п. 9: если достаточность не установлена (например, нет проверенного полного
/// текста или остались непокрытые аспекты), возвращает `CoverageStatus::Partial`,
/// а не выдуманный `Complete`.
pub fn evaluate_snippet_coverage(
    request: &LookupRequest,
    plan: &ExecutionProfilePlan,
    sources: &[WebSource],
    aspect_matches: &[(String, Vec<WebSourceId>)],
) -> CoverageReport {
    let target_aspects = normalize_aspects(request.primary_query.trim(), &request.aspects);
    let mut aspects_report = Vec::with_capacity(target_aspects.len());
    let mut covered_aspects = Vec::new();
    let mut unverified_or_missing_aspects = Vec::new();
    let mut sufficiency_notes = Vec::new();

    for aspect in target_aspects {
        let matched_ids = aspect_matches
            .iter()
            .find(|(a, _)| a == &aspect)
            .map(|(_, ids)| ids.clone())
            .unwrap_or_default();

        let has_snippet_match = !matched_ids.is_empty();
        let has_verified_fulltext = matched_ids.iter().any(|id| {
            sources
                .iter()
                .find(|s| &s.id == id)
                .map(|s| {
                    s.fetch_status == SourceFetchStatus::Fetched
                        && s.final_url.is_some()
                        && s.content_hash.is_some()
                })
                .unwrap_or(false)
        });

        if has_snippet_match {
            covered_aspects.push(aspect.clone());
        } else {
            unverified_or_missing_aspects.push(aspect.clone());
        }

        aspects_report.push(AspectCoverageStatus {
            aspect,
            covered_by_sources: matched_ids,
            has_verified_fulltext,
            has_snippet_match,
            conflict_note: None,
        });
    }

    if sources.is_empty() {
        sufficiency_notes.push("Поисковая выдача не вернула подходящих источников.".to_string());
        return CoverageReport {
            status: CoverageStatus::Partial,
            aspects: aspects_report,
            covered_aspects,
            unverified_or_missing_aspects,
            conflicts: Vec::new(),
            sufficiency_notes,
        };
    }

    let fetched_count = sources
        .iter()
        .filter(|s| s.fetch_status == SourceFetchStatus::Fetched)
        .count();

    if fetched_count == 0 {
        sufficiency_notes.push(
            "Режим сниппетов: полные страницы не загружены; точные полнотекстовые цитаты недоступны до загрузки документа."
                .to_string(),
        );
    } else {
        sufficiency_notes.push(format!(
            "Загружено и извлечено полных документов: {} из {}.",
            fetched_count,
            sources.len()
        ));
    }

    if !plan.snippet_sufficient_for_primary_answer
        && !aspects_report.iter().all(|a| a.has_verified_fulltext)
    {
        sufficiency_notes.push(format!(
            "Профиль {:?} требует верификации по полному тексту страниц для всех аспектов; статус покрытия ограничен Partial.",
            plan.depth
        ));
    }

    let status = if unverified_or_missing_aspects.is_empty()
        && aspects_report.iter().all(|a| a.has_verified_fulltext)
    {
        CoverageStatus::Complete
    } else {
        CoverageStatus::Partial
    };

    CoverageReport {
        status,
        aspects: aspects_report,
        covered_aspects,
        unverified_or_missing_aspects,
        conflicts: Vec::new(),
        sufficiency_notes,
    }
}

pub(crate) fn normalize_aspects(primary_query: &str, explicit_aspects: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();

    for raw in explicit_aspects {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let key = trimmed.to_lowercase();
            if seen.insert(key) {
                result.push(trimmed.to_string());
            }
        }
    }

    if result.is_empty() && !primary_query.is_empty() {
        result.push(primary_query.to_string());
    }

    result
}

fn compose_aspect_query(primary_query: &str, aspect: &str) -> String {
    if primary_query.eq_ignore_ascii_case(aspect)
        || primary_query
            .to_lowercase()
            .contains(&aspect.to_lowercase())
    {
        primary_query.to_string()
    } else {
        format!("{primary_query} {aspect}")
    }
}