// src/skills/builtin.rs
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::adapters::telegram::TelegramUpdateDispatcher;
use crate::core::request::OperationOutcome;
use crate::error::CoreError;
use crate::jobs::scheduler::JobScheduler;
use crate::jobs::types::JobStatus;
use crate::security::policy::Capability;
use crate::skills::catalog::{
    SelectedSkillSchema, SkillCatalog, SkillCatalogSearchHit, SkillCatalogSearchRequest,
};
use crate::skills::types::{
    contains_forbidden_control_or_traversal, ApprovalRequirement, IdempotencyCapabilities,
    ObservedEffect, ResolvedTarget, Retryability, SideEffectClass, Skill, SkillContext,
    SkillDescriptor, SkillError, SkillEvidenceRef, SkillExecutionOutput, SkillResultLimits,
    SkillRetryPolicy, SkillRiskClass, SkillSmokeTestCase, VerificationState,
};
use crate::web::types::{
    AnswerForm, FreshnessRequirement, LookupAvailability, LookupBudget, LookupDepth,
    LookupPrivacyContext, LookupRequest, WebConfig,
};
use crate::web::WebLookupEngine;
use crate::wiki::models::{FreshnessStatus, Page, PageId};
use crate::wiki::repository::{get_page, get_page_by_slug, get_page_revision, list_claims_for_page};
use crate::wiki::retriever::{split_markdown_into_sections, WikiRetriever};
use crate::wiki::WikiEngine;

fn generate_clean_schema<T: JsonSchema>() -> Value {
    let root = schema_for!(T);
    serde_json::to_value(&root).unwrap_or_else(|_| json!({ "type": "object" }))
}

/// Регистрирует базовый каталог v1 (6 навыков п. 2 `5.md`) в переданном `SkillCatalog`.
pub fn register_v1_builtin_catalog(
    catalog: &SkillCatalog,
    web_engine: Option<Arc<WebLookupEngine>>,
    wiki_engine: Option<Arc<WikiEngine>>,
    wiki_retriever: Option<Arc<WikiRetriever>>,
) -> Result<(), SkillError> {
    if let Some(web) = web_engine {
        catalog.register(Arc::new(WebLookupSkill::new(web)))?;
    }
    if let Some(retriever) = wiki_retriever {
        catalog.register(Arc::new(WikiSearchSkill::new(retriever)))?;
    }
    if let Some(wiki) = wiki_engine {
        catalog.register(Arc::new(WikiReadSkill::new(wiki)))?;
    }
    catalog.register(Arc::new(SkillsSearchSkill::new(catalog.clone())))?;
    catalog.register(Arc::new(JobsListPlaceholderSkill::new()))?;
    catalog.register(Arc::new(TelegramNotifyOwnerPlaceholderSkill::new()))?;
    Ok(())
}

// ============================================================================
// 1. Навык `web.lookup`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebLookupSkillArgs {
    /// Поисковый запрос на русском или английском языке (без приватных секретов и локальных путей).
    pub query: String,
    /// Глубина поиска: `fast`, `standard` или `research` (независима от `answer_form`).
    #[serde(default)]
    pub depth: Option<String>,
    /// Форма ожидаемого ответа: `brief`, `normal`, `detailed`.
    #[serde(default)]
    pub answer_form: Option<String>,
    /// Требование к свежести данных: `any`, `past_day` (`day`), `past_week` (`week`/`recent`), `past_month` (`month`), `past_year` (`year`).
    #[serde(default)]
    pub freshness: Option<String>,
    /// Ключевые аспекты вопроса (для многоаспектной проверки покрытия).
    #[serde(default)]
    pub required_aspects: Vec<String>,
    /// Максимальное число источников (1..=12).
    #[serde(default)]
    pub max_sources: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WebLookupSourceDto {
    pub source_id: String,
    pub url: String,
    pub title: String,
    pub fetch_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WebLookupExcerptDto {
    pub evidence_id: String,
    pub source_id: String,
    pub kind: String,
    pub text: String,
    pub verification_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WebLookupSkillResult {
    pub availability: String,
    pub coverage_status: String,
    pub sources: Vec<WebLookupSourceDto>,
    pub evidence_items: Vec<WebLookupExcerptDto>,
}

pub struct WebLookupSkill {
    descriptor: SkillDescriptor,
    engine: Arc<WebLookupEngine>,
}

impl WebLookupSkill {
    pub fn new(engine: Arc<WebLookupEngine>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::NetworkSearch);
        capabilities.insert(Capability::NetworkFetch);

        let descriptor = SkillDescriptor {
            name: "web.lookup".to_string(),
            description: "Поиск актуальной внешней информации в вебе через SearXNG и безопасное извлечение фрагментов страниц".to_string(),
            required_capability: Capability::NetworkSearch,
            risk_class: SkillRiskClass::ReadOnly,
            read_only: true,
            parameters_json_schema: generate_clean_schema::<WebLookupSkillArgs>(),
            id: "web.lookup".to_string(),
            version: "1.0.0".to_string(),
            semantic_description: "Выполняет внешний веб-поиск и извлечение проверяемых доказательств (snippets и разделов публичных веб-страниц) с проверкой исходящей приватности и SSRF.".to_string(),
            aliases: vec![
                "web_search".to_string(),
                "internet_lookup".to_string(),
                "поиск_в_интернете".to_string(),
            ],
            intent_examples: vec![
                "найди в интернете свежую документацию или релиз".to_string(),
                "проверь актуальные новости или цены на сайте".to_string(),
            ],
            result_json_schema: generate_clean_schema::<WebLookupSkillResult>(),
            capabilities,
            side_effect_class: SideEffectClass::ExternalNetworkRead,
            timeout_ms: 12_000,
            retry_policy: SkillRetryPolicy::no_retry(),
            idempotency: IdempotencyCapabilities::pure_read_only(),
            approval_requirement: ApprovalRequirement::Never,
            result_limits: SkillResultLimits {
                max_output_bytes: 24 * 1024,
                max_items: 16,
            },
            test_cases: vec![
                SkillSmokeTestCase {
                    name: "valid_standard_web_lookup".to_string(),
                    args_json: json!({
                        "query": "rust 1.99 release notes",
                        "depth": "standard",
                        "answer_form": "brief"
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                },
                SkillSmokeTestCase {
                    name: "empty_query_rejected_semantically".to_string(),
                    args_json: json!({ "query": "   " }),
                    expect_schema_valid: true,
                    expect_semantic_valid: false,
                },
                SkillSmokeTestCase {
                    name: "local_path_in_query_rejected_semantically".to_string(),
                    args_json: json!({ "query": "C:\\Users\\user\\secret.txt" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: false,
                },
            ],
        };

        Self { descriptor, engine }
    }

    fn parse_depth(raw: Option<&str>) -> Result<LookupDepth, String> {
        match raw.unwrap_or("standard").trim().to_lowercase().as_str() {
            "fast" => Ok(LookupDepth::Fast),
            "standard" => Ok(LookupDepth::Standard),
            "research" => Ok(LookupDepth::Research),
            other => Err(format!(
                "unsupported depth '{other}' (expected 'fast', 'standard', or 'research')"
            )),
        }
    }

    fn parse_answer_form(raw: Option<&str>) -> Result<AnswerForm, String> {
        match raw.unwrap_or("normal").trim().to_lowercase().as_str() {
            "brief" => Ok(AnswerForm::Brief),
            "normal" => Ok(AnswerForm::Normal),
            "detailed" => Ok(AnswerForm::Detailed),
            other => Err(format!(
                "unsupported answer_form '{other}' (expected 'brief', 'normal', or 'detailed')"
            )),
        }
    }

    fn parse_freshness(raw: Option<&str>) -> Result<FreshnessRequirement, String> {
        match raw.unwrap_or("any").trim().to_lowercase().as_str() {
            "any" => Ok(FreshnessRequirement::Any),
            "past_day" | "day" | "current" => Ok(FreshnessRequirement::PastDay),
            "past_week" | "week" | "recent" => Ok(FreshnessRequirement::PastWeek),
            "past_month" | "month" => Ok(FreshnessRequirement::PastMonth),
            "past_year" | "year" => Ok(FreshnessRequirement::PastYear),
            other => Err(format!(
                "unsupported freshness '{other}' (expected 'any', 'past_day', 'past_week', 'past_month', or 'past_year')"
            )),
        }
    }

    fn default_budget_for_depth(depth: LookupDepth, cfg: &WebConfig) -> LookupBudget {
        let (max_queries, max_sources, max_pages_to_fetch) = match depth {
            LookupDepth::Fast => (1, cfg.fast_max_sources, cfg.fast_max_pages_to_fetch),
            LookupDepth::Standard => (2, cfg.standard_max_sources, cfg.standard_max_pages_to_fetch),
            LookupDepth::Research => (4, cfg.research_max_sources, cfg.research_max_pages_to_fetch),
        };
        LookupBudget {
            max_queries,
            max_parallel_queries: cfg.max_parallel_queries,
            max_sources,
            max_pages_to_fetch,
            max_evidence_tokens: cfg.default_max_evidence_tokens,
        }
    }
}

impl Skill for WebLookupSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let parsed: WebLookupSkillArgs = serde_json::from_value(validated_args.clone())
            .map_err(|e| format!("failed to deserialize WebLookupSkillArgs: {e}"))?;

        let q = parsed.query.trim();
        if q.is_empty() {
            return Err("field 'query' cannot be empty".to_string());
        }
        if q.chars().count() > 400 {
            return Err("field 'query' exceeds maximum length of 400 characters".to_string());
        }
        if let Some(reason) = contains_forbidden_control_or_traversal(q, true) {
            return Err(format!("unsafe web query: {reason}"));
        }
        Self::parse_depth(parsed.depth.as_deref())?;
        Self::parse_answer_form(parsed.answer_form.as_deref())?;
        Self::parse_freshness(parsed.freshness.as_deref())?;
        if let Some(max_s) = parsed.max_sources {
            if !(1..=12).contains(&max_s) {
                return Err("field 'max_sources' must be between 1 and 12".to_string());
            }
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let q = validated_args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        Ok(vec![ResolvedTarget {
            kind: "external_web_query".to_string(),
            identifier: q.to_string(),
            summary: format!("Веб-поиск по запросу: '{q}'"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let parsed: WebLookupSkillArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(format!("invalid WebLookupSkillArgs: {e}")))?;

            let depth = Self::parse_depth(parsed.depth.as_deref())
                .map_err(CoreError::ResourceRejected)?;
            let answer_form = Self::parse_answer_form(parsed.answer_form.as_deref())
                .map_err(CoreError::ResourceRejected)?;
            let freshness = Self::parse_freshness(parsed.freshness.as_deref())
                .map_err(CoreError::ResourceRejected)?;

            let mut budget = Self::default_budget_for_depth(depth, self.engine.config());
            if let Some(max_sources) = parsed.max_sources {
                budget.max_sources = max_sources;
            }

            let lookup_req = LookupRequest {
                primary_query: parsed.query.trim().to_string(),
                aspects: parsed.required_aspects,
                locale: "ru-RU".to_string(),
                language: "ru".to_string(),
                depth,
                answer_form,
                freshness,
                deadline_ms: self.engine.config().default_deadline_ms,
                budget: Some(budget),
                privacy: LookupPrivacyContext::default(),
            };

            let packet = self
                .engine
                .lookup(lookup_req, ctx.cancel_token.clone())
                .await
                .map_err(|e| CoreError::ResourceRejected(format!("web.lookup failed: {e}")))?;

            let (outcome, availability_str, provider_ref) = match &packet.availability {
                LookupAvailability::Available {
                    provider,
                    degraded_engines,
                } => {
                    if degraded_engines.is_empty() {
                        (
                            OperationOutcome::Succeeded,
                            "available".to_string(),
                            provider.clone(),
                        )
                    } else {
                        (
                            OperationOutcome::Partial,
                            "available_degraded".to_string(),
                            provider.clone(),
                        )
                    }
                }
                LookupAvailability::Unavailable {
                    provider, reason, ..
                } => (
                    OperationOutcome::Failed,
                    format!("unavailable:{reason:?}"),
                    provider.clone(),
                ),
            };

            let sources_dto: Vec<WebLookupSourceDto> = packet
                .sources
                .iter()
                .take(self.descriptor.result_limits.max_items)
                .map(|s| WebLookupSourceDto {
                    source_id: s.id.as_str().to_string(),
                    url: s
                        .final_url
                        .clone()
                        .unwrap_or_else(|| s.search_result_url.clone()),
                    title: s.title.clone(),
                    fetch_status: format!("{:?}", s.fetch_status),
                })
                .collect();

            let mut evidence_refs = Vec::new();
            let mut items_dto = Vec::new();

            for item in packet
                .evidence
                .iter()
                .take(self.descriptor.result_limits.max_items)
            {
                evidence_refs.push(SkillEvidenceRef {
                    evidence_id: item.id.as_str().to_string(),
                    source_id: item.source_id.as_str().to_string(),
                    locator_summary: format!("{:?}", item.locator),
                    verification_state: item.verification_state,
                });
                items_dto.push(WebLookupExcerptDto {
                    evidence_id: item.id.as_str().to_string(),
                    source_id: item.source_id.as_str().to_string(),
                    kind: format!("{:?}", item.kind),
                    text: item.exact_quote.clone(),
                    verification_state: format!("{:?}", item.verification_state),
                });
            }

            let result_dto = WebLookupSkillResult {
                availability: availability_str.clone(),
                coverage_status: format!("{:?}", packet.coverage.status),
                sources: sources_dto,
                evidence_items: items_dto,
            };

            let structured = serde_json::to_value(&result_dto)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let content = serde_json::to_string(&structured).unwrap_or_default();

            Ok(SkillExecutionOutput {
                content,
                contains_external_claims: true,
                structured_output: Some(structured),
                outcome,
                provider_reference: Some(provider_ref),
                observed_effect: ObservedEffect::ReadItems {
                    count: evidence_refs.len(),
                },
                safe_summary: format!(
                    "web.lookup ({availability_str}): {} источников, {} фрагментов доказательств",
                    packet.sources.len(),
                    evidence_refs.len()
                ),
                retryability: Retryability::Retryable,
                evidence: evidence_refs,
            })
        })
    }
}

// ============================================================================
// 2. Навык `wiki.search`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WikiSearchArgs {
    /// Поисковый запрос по долговременной памяти Wiki (поддерживает названия, алиасы, пути, версии).
    pub query: String,
    /// Максимальное число возвращаемых разделов (1..=16).
    #[serde(default)]
    pub max_items: Option<usize>,
    /// Опциональный лимит токенов на выборку (64..=4096).
    #[serde(default)]
    pub token_budget: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WikiSearchHitDto {
    pub page_id: String,
    pub page_slug: String,
    pub page_title: String,
    pub revision_id: String,
    pub section_id: String,
    pub section_heading: String,
    pub fragment: String,
    pub verification_state: String,
    pub freshness: String,
    pub is_superseded: bool,
    pub is_stale_summary: bool,
    pub reason_selected: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WikiSearchResult {
    pub normalized_query: String,
    pub total_token_cost: u32,
    pub items: Vec<WikiSearchHitDto>,
}

pub struct WikiSearchSkill {
    descriptor: SkillDescriptor,
    retriever: Arc<WikiRetriever>,
}

impl WikiSearchSkill {
    pub fn new(retriever: Arc<WikiRetriever>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::ReadWiki);

        let descriptor = SkillDescriptor {
            name: "wiki.search".to_string(),
            description: "Поиск релевантных разделов и фактов в локальной базе знаний Wiki (FTS5 + алиасы + граф)".to_string(),
            required_capability: Capability::ReadWiki,
            risk_class: SkillRiskClass::ReadOnly,
            read_only: true,
            parameters_json_schema: generate_clean_schema::<WikiSearchArgs>(),
            id: "wiki.search".to_string(),
            version: "1.0.0".to_string(),
            semantic_description: "Ищет проверенные знания, заметки, решения и разделы страниц в локальной памяти Wiki по ключевым словам, алиасам и связям графа.".to_string(),
            aliases: vec![
                "memory_search".to_string(),
                "search_wiki".to_string(),
                "поиск_в_памяти".to_string(),
            ],
            intent_examples: vec![
                "найди в моей памяти заметки про проект".to_string(),
                "что записано в вики про конфигурацию сервера".to_string(),
            ],
            result_json_schema: generate_clean_schema::<WikiSearchResult>(),
            capabilities,
            side_effect_class: SideEffectClass::ReadOnly,
            timeout_ms: 4_000,
            retry_policy: SkillRetryPolicy::read_only_default(),
            idempotency: IdempotencyCapabilities::pure_read_only(),
            approval_requirement: ApprovalRequirement::Never,
            result_limits: SkillResultLimits {
                max_output_bytes: 16 * 1024,
                max_items: 16,
            },
            test_cases: vec![
                SkillSmokeTestCase {
                    name: "valid_wiki_search".to_string(),
                    args_json: json!({ "query": "архитектура jarvis", "max_items": 5 }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                },
                SkillSmokeTestCase {
                    name: "invalid_zero_max_items".to_string(),
                    args_json: json!({ "query": "jarvis", "max_items": 0 }),
                    expect_schema_valid: true,
                    expect_semantic_valid: false,
                },
            ],
        };

        Self {
            descriptor,
            retriever,
        }
    }
}

impl Skill for WikiSearchSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let parsed: WikiSearchArgs = serde_json::from_value(validated_args.clone())
            .map_err(|e| format!("invalid WikiSearchArgs: {e}"))?;
        let q = parsed.query.trim();
        if q.is_empty() {
            return Err("field 'query' cannot be empty".to_string());
        }
        if let Some(reason) = contains_forbidden_control_or_traversal(q, false) {
            return Err(reason.to_string());
        }
        if let Some(max_items) = parsed.max_items {
            if !(1..=16).contains(&max_items) {
                return Err("field 'max_items' must be between 1 and 16".to_string());
            }
        }
        if let Some(budget) = parsed.token_budget {
            if !(64..=4096).contains(&budget) {
                return Err("field 'token_budget' must be between 64 and 4096".to_string());
            }
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let q = validated_args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        Ok(vec![ResolvedTarget {
            kind: "wiki_search_query".to_string(),
            identifier: q.to_string(),
            summary: format!("Поиск в локальной Wiki по запросу: '{q}'"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            if ctx.cancel_token.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            let parsed: WikiSearchArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let max_items = parsed
                .max_items
                .unwrap_or(8)
                .min(self.descriptor.result_limits.max_items);

            let candidates = self
                .retriever
                .retrieve(&parsed.query, parsed.token_budget)
                .await
                .map_err(|e| CoreError::Storage(e.to_string()))?;

            let mut evidence_refs = Vec::new();
            let mut hits_dto = Vec::new();

            for item in candidates.items.into_iter().take(max_items) {
                let source_ref = item
                    .provenance
                    .source_ids
                    .first()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("page:{}", item.page_id));

                evidence_refs.push(SkillEvidenceRef {
                    evidence_id: item.provenance.section_id.clone(),
                    source_id: source_ref,
                    locator_summary: format!(
                        "{}#{}",
                        item.provenance.page_slug, item.provenance.section_heading
                    ),
                    verification_state: item.provenance.verification_state,
                });

                hits_dto.push(WikiSearchHitDto {
                    page_id: item.page_id.to_string(),
                    page_slug: item.provenance.page_slug,
                    page_title: item.provenance.page_title,
                    revision_id: item.revision.to_string(),
                    section_id: item.provenance.section_id,
                    section_heading: item.provenance.section_heading,
                    fragment: item.fragment,
                    verification_state: format!("{:?}", item.provenance.verification_state),
                    freshness: format!("{:?}", item.freshness),
                    is_superseded: item.provenance.is_superseded,
                    is_stale_summary: item.provenance.is_stale_summary,
                    reason_selected: format!("{:?}", item.reason_selected),
                });
            }

            let res_dto = WikiSearchResult {
                normalized_query: candidates.normalized_query,
                total_token_cost: candidates.total_token_cost,
                items: hits_dto,
            };

            let structured = serde_json::to_value(&res_dto)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let content = serde_json::to_string(&structured).unwrap_or_default();

            Ok(SkillExecutionOutput {
                content,
                contains_external_claims: true,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("local_wiki_fts5".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: evidence_refs.len(),
                },
                safe_summary: format!(
                    "wiki.search: найдено {} разделов ({} токенов)",
                    evidence_refs.len(),
                    res_dto.total_token_cost
                ),
                retryability: Retryability::Retryable,
                evidence: evidence_refs,
            })
        })
    }
}

// ============================================================================
// 3. Навык `wiki.read`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WikiReadArgs {
    /// Точный UUID страницы (`page_id`) ИЛИ канонический `slug` страницы Wiki (не файловый путь!).
    pub page_id_or_slug: String,
    /// Опциональный заголовок или номер раздела для точечного чтения.
    #[serde(default)]
    pub section_heading: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WikiReadSectionDto {
    pub ordinal: usize,
    pub heading: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WikiReadResult {
    pub found: bool,
    pub page_id: Option<String>,
    pub slug: Option<String>,
    pub title: Option<String>,
    pub revision_id: Option<String>,
    pub verification_state: String,
    pub freshness: String,
    pub is_stale_summary: bool,
    pub sections: Vec<WikiReadSectionDto>,
}

pub struct WikiReadSkill {
    descriptor: SkillDescriptor,
    wiki: Arc<WikiEngine>,
}

impl WikiReadSkill {
    pub fn new(wiki: Arc<WikiEngine>) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::ReadWiki);

        let descriptor = SkillDescriptor {
            name: "wiki.read".to_string(),
            description: "Чтение принятой ревизии страницы или конкретного раздела из локальной Wiki по page_id или slug".to_string(),
            required_capability: Capability::ReadWiki,
            risk_class: SkillRiskClass::ReadOnly,
            read_only: true,
            parameters_json_schema: generate_clean_schema::<WikiReadArgs>(),
            id: "wiki.read".to_string(),
            version: "1.0.0".to_string(),
            semantic_description: "Читает полное содержимое или конкретный раздел страницы локальной базы знаний Wiki по её стабильному page_id или slug.".to_string(),
            aliases: vec![
                "read_wiki_page".to_string(),
                "get_wiki_page".to_string(),
                "прочитать_страницу_вики".to_string(),
            ],
            intent_examples: vec![
                "открой и прочитай страницу вики целиком".to_string(),
                "покажи раздел из страницы памяти по её slug".to_string(),
            ],
            result_json_schema: generate_clean_schema::<WikiReadResult>(),
            capabilities,
            side_effect_class: SideEffectClass::ReadOnly,
            timeout_ms: 3_000,
            retry_policy: SkillRetryPolicy::read_only_default(),
            idempotency: IdempotencyCapabilities::pure_read_only(),
            approval_requirement: ApprovalRequirement::Never,
            result_limits: SkillResultLimits {
                max_output_bytes: 16 * 1024,
                max_items: 24,
            },
            test_cases: vec![
                SkillSmokeTestCase {
                    name: "valid_slug_read".to_string(),
                    args_json: json!({ "page_id_or_slug": "jarvis-architecture" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                },
                SkillSmokeTestCase {
                    name: "path_traversal_in_slug_rejected".to_string(),
                    args_json: json!({ "page_id_or_slug": "../../etc/passwd" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: false,
                },
            ],
        };

        Self { descriptor, wiki }
    }
}

impl Skill for WikiReadSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let parsed: WikiReadArgs = serde_json::from_value(validated_args.clone())
            .map_err(|e| format!("invalid WikiReadArgs: {e}"))?;
        let target = parsed.page_id_or_slug.trim();
        if target.is_empty() {
            return Err("field 'page_id_or_slug' cannot be empty".to_string());
        }
        if let Some(reason) = contains_forbidden_control_or_traversal(target, true) {
            return Err(format!("unsafe page_id_or_slug: {reason}"));
        }
        if target.contains('/') || target.contains('\\') || target.ends_with(".md") {
            return Err(
                "page_id_or_slug must be a logical Wiki PageId or slug, not a file path"
                    .to_string(),
            );
        }
        if let Some(sec) = &parsed.section_heading {
            if sec.trim().is_empty() {
                return Err("field 'section_heading' cannot be blank when provided".to_string());
            }
            if let Some(reason) = contains_forbidden_control_or_traversal(sec, false) {
                return Err(reason.to_string());
            }
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let target = validated_args
            .get("page_id_or_slug")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        Ok(vec![ResolvedTarget {
            kind: "wiki_page".to_string(),
            identifier: target.to_string(),
            summary: format!("Чтение страницы Wiki '{target}'"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            if ctx.cancel_token.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            let parsed: WikiReadArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let key = parsed.page_id_or_slug.trim().to_string();
            let heading_filter = parsed.section_heading.map(|s| s.trim().to_lowercase());
            let max_sections = self.descriptor.result_limits.max_items;

            let read_out = self
                .wiki
                .storage()
                .execute_read(move |conn| {
                    let page_opt: Option<Page> = if let Ok(pid) = PageId::parse_str(&key) {
                        get_page(conn, pid)?
                    } else {
                        get_page_by_slug(conn, &key)?
                    };

                    let Some(page) = page_opt.filter(|p| !p.is_deleted) else {
                        return Ok(None);
                    };
                    let Some(rev_id) = page.current_revision_id else {
                        return Ok(None);
                    };
                    let Some(revision) = get_page_revision(conn, rev_id)? else {
                        return Ok(None);
                    };
                    if !revision.accepted {
                        return Ok(None);
                    }
                    let claims = list_claims_for_page(conn, page.page_id)?;
                    Ok(Some((page, revision, claims)))
                })
                .await
                .map_err(|e| CoreError::Storage(e.to_string()))?;

            let Some((page, revision, claims)) = read_out else {
                let not_found = WikiReadResult {
                    found: false,
                    page_id: None,
                    slug: None,
                    title: None,
                    revision_id: None,
                    verification_state: format!("{:?}", VerificationState::Unverified),
                    freshness: format!("{:?}", FreshnessStatus::Current),
                    is_stale_summary: false,
                    sections: Vec::new(),
                };
                let structured = serde_json::to_value(&not_found)
                    .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
                return Ok(SkillExecutionOutput {
                    content: serde_json::to_string(&structured).unwrap_or_default(),
                    contains_external_claims: false,
                    structured_output: Some(structured),
                    outcome: OperationOutcome::Succeeded,
                    provider_reference: Some("local_wiki_db".to_string()),
                    observed_effect: ObservedEffect::ReadItems { count: 0 },
                    safe_summary: format!(
                        "wiki.read: страница '{}' не найдена",
                        parsed.page_id_or_slug
                    ),
                    retryability: Retryability::NonRetryable,
                    evidence: Vec::new(),
                });
            };

            let all_sections =
                split_markdown_into_sections(&revision.title, &page.slug, &revision.markdown_body);
            let filtered_sections: Vec<WikiReadSectionDto> = all_sections
                .into_iter()
                .filter(|sec| {
                    if let Some(ref hf) = heading_filter {
                        sec.section_heading.to_lowercase().contains(hf)
                    } else {
                        true
                    }
                })
                .take(max_sections)
                .map(|sec| WikiReadSectionDto {
                    ordinal: sec.section_ordinal,
                    heading: sec.section_heading,
                    text: sec.original_text,
                })
                .collect();

            let active_claims: Vec<_> = claims
                .iter()
                .filter(|c| c.freshness_status != FreshnessStatus::Superseded)
                .collect();

            let verification = if active_claims.is_empty() {
                VerificationState::Unverified
            } else if active_claims
                .iter()
                .all(|c| c.verification_status == VerificationState::Supported)
            {
                VerificationState::Supported
            } else if active_claims
                .iter()
                .any(|c| c.verification_status == VerificationState::Disputed)
            {
                VerificationState::Disputed
            } else {
                VerificationState::Assumption
            };

            let freshness = if page.is_stale_summary {
                FreshnessStatus::Stale
            } else {
                FreshnessStatus::Current
            };

            let evidence: Vec<SkillEvidenceRef> = filtered_sections
                .iter()
                .map(|sec| SkillEvidenceRef {
                    evidence_id: format!(
                        "{}:{}:{}",
                        page.page_id, revision.revision_id, sec.ordinal
                    ),
                    source_id: format!("page:{}", page.page_id),
                    locator_summary: format!("{}#{}", page.slug, sec.heading),
                    verification_state: verification,
                })
                .collect();

            let res_dto = WikiReadResult {
                found: true,
                page_id: Some(page.page_id.to_string()),
                slug: Some(page.slug.clone()),
                title: Some(revision.title.clone()),
                revision_id: Some(revision.revision_id.to_string()),
                verification_state: format!("{:?}", verification),
                freshness: format!("{:?}", freshness),
                is_stale_summary: page.is_stale_summary,
                sections: filtered_sections,
            };

            let structured = serde_json::to_value(&res_dto)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: true,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("local_wiki_db".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: evidence.len(),
                },
                safe_summary: format!(
                    "wiki.read '{}': прочитано {} разделов",
                    page.slug,
                    evidence.len()
                ),
                retryability: Retryability::Retryable,
                evidence,
            })
        })
    }
}

// ============================================================================
// 4. Навык `skills.search`
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillsSearchArgs {
    /// Описание намерения, имя или алиас искомого инструмента.
    pub query: String,
    /// Максимальное число карточек навыков (1..=12).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Включать ли навыки с побочными эффектами / требующие подтверждения.
    #[serde(default)]
    pub include_mutating: Option<bool>,
    /// Опциональный список отобранных `skill_id`, для которых нужно подгрузить полные JSON-схемы.
    #[serde(default)]
    pub load_schemas_for: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SkillsSearchResult {
    /// Компактные карточки найденных навыков (без полных JSON-схем).
    pub hits: Vec<SkillCatalogSearchHit>,
    /// Полные JSON-схемы, подгруженные ТОЛЬКО для явно запрошенных `load_schemas_for`.
    pub selected_schemas: Vec<SelectedSkillSchema>,
}

pub struct SkillsSearchSkill {
    descriptor: SkillDescriptor,
    catalog: SkillCatalog,
}

impl SkillsSearchSkill {
    pub fn new(catalog: SkillCatalog) -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::ReadLocalState);

        let descriptor = SkillDescriptor {
            name: "skills.search".to_string(),
            description: "Поиск доступных навыков Jarvis по описаниям, алиасам и примерам намерений с подгрузкой полных схем после отбора".to_string(),
            required_capability: Capability::ReadLocalState,
            risk_class: SkillRiskClass::ReadOnly,
            read_only: true,
            parameters_json_schema: generate_clean_schema::<SkillsSearchArgs>(),
            id: "skills.search".to_string(),
            version: "1.0.0".to_string(),
            semantic_description: "Находит подходящие инструменты в каталоге навыков по текстовому запросу или намерению. Возвращает компактные карточки, а полные схемы подгружает только для отобранных ID.".to_string(),
            aliases: vec![
                "tool_search".to_string(),
                "find_skill".to_string(),
                "поиск_навыков".to_string(),
            ],
            intent_examples: vec![
                "какие инструменты есть для работы с памятью или задачами".to_string(),
                "найди навык для отправки уведомления в телеграм".to_string(),
            ],
            result_json_schema: generate_clean_schema::<SkillsSearchResult>(),
            capabilities,
            side_effect_class: SideEffectClass::ReadOnly,
            timeout_ms: 2_000,
            retry_policy: SkillRetryPolicy::no_retry(),
            idempotency: IdempotencyCapabilities::pure_read_only(),
            approval_requirement: ApprovalRequirement::Never,
            result_limits: SkillResultLimits {
                max_output_bytes: 16 * 1024,
                max_items: 12,
            },
            test_cases: vec![
                SkillSmokeTestCase {
                    name: "search_by_intent".to_string(),
                    args_json: json!({ "query": "поиск в памяти", "limit": 4 }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                },
                SkillSmokeTestCase {
                    name: "invalid_limit_zero".to_string(),
                    args_json: json!({ "query": "wiki", "limit": 0 }),
                    expect_schema_valid: true,
                    expect_semantic_valid: false,
                },
            ],
        };

        Self {
            descriptor,
            catalog,
        }
    }
}

impl Skill for SkillsSearchSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let parsed: SkillsSearchArgs = serde_json::from_value(validated_args.clone())
            .map_err(|e| format!("invalid SkillsSearchArgs: {e}"))?;
        if let Some(reason) = contains_forbidden_control_or_traversal(&parsed.query, false) {
            return Err(reason.to_string());
        }
        if let Some(limit) = parsed.limit {
            if !(1..=12).contains(&limit) {
                return Err("field 'limit' must be between 1 and 12".to_string());
            }
        }
        if parsed.load_schemas_for.len() > 6 {
            return Err(
                "field 'load_schemas_for' cannot request more than 6 schemas at once".to_string(),
            );
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let q = validated_args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        Ok(vec![ResolvedTarget {
            kind: "skill_catalog".to_string(),
            identifier: if q.is_empty() {
                "*".to_string()
            } else {
                q.to_string()
            },
            summary: format!("Поиск навыков в каталоге по запросу '{q}'"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            if ctx.cancel_token.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            let parsed: SkillsSearchArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            let hits = self.catalog.search(&SkillCatalogSearchRequest {
                query: parsed.query,
                limit: parsed.limit.unwrap_or(6),
                include_mutating: parsed.include_mutating.unwrap_or(true),
            });

            let selected_schemas = if parsed.load_schemas_for.is_empty() {
                Vec::new()
            } else {
                self.catalog.load_selected_schemas(&parsed.load_schemas_for)
            };

            let res_dto = SkillsSearchResult {
                hits,
                selected_schemas,
            };
            let structured = serde_json::to_value(&res_dto)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;

            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("local_skill_catalog".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: res_dto.hits.len(),
                },
                safe_summary: format!(
                    "skills.search: найдено {} навыков, подгружено {} полных схем",
                    res_dto.hits.len(),
                    res_dto.selected_schemas.len()
                ),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}

// ============================================================================
// 5. Дескриптор `jobs.list` (исполнение Unavailable до этапа 6/11, п. 2 `5.md`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobsListArgs {
    /// Фильтр статуса задач: `active`, `scheduled`, `completed`, `all`.
    #[serde(default)]
    pub status_filter: Option<String>,
    /// Максимальное число возвращаемых задач (1..=50).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct JobsListResult {
    pub status: String,
    pub jobs: Vec<Value>,
}

pub struct JobsListPlaceholderSkill {
    descriptor: SkillDescriptor,
    scheduler: Option<Arc<JobScheduler>>,
}

impl Default for JobsListPlaceholderSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl JobsListPlaceholderSkill {
    pub fn new() -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::ReadLocalState);

        let descriptor = SkillDescriptor {
            name: "jobs.list".to_string(),
            description: "Просмотр списка фоновых и запланированных задач Jarvis (доступно после этапа 6)".to_string(),
            required_capability: Capability::ReadLocalState,
            risk_class: SkillRiskClass::ReadOnly,
            read_only: true,
            parameters_json_schema: generate_clean_schema::<JobsListArgs>(),
            id: "jobs.list".to_string(),
            version: "1.0.0".to_string(),
            semantic_description: "Возвращает список активных, отложенных и завершённых фоновых задач и напоминаний пользователя.".to_string(),
            aliases: vec![
                "list_jobs".to_string(),
                "scheduled_tasks".to_string(),
                "список_задач".to_string(),
            ],
            intent_examples: vec![
                "покажи список запланированных задач и напоминаний".to_string(),
                "какие фоновые задания сейчас выполняются".to_string(),
            ],
            result_json_schema: generate_clean_schema::<JobsListResult>(),
            capabilities,
            side_effect_class: SideEffectClass::ReadOnly,
            timeout_ms: 2_000,
            retry_policy: SkillRetryPolicy::no_retry(),
            idempotency: IdempotencyCapabilities::pure_read_only(),
            approval_requirement: ApprovalRequirement::Never,
            result_limits: SkillResultLimits {
                max_output_bytes: 8 * 1024,
                max_items: 50,
            },
            test_cases: vec![
                SkillSmokeTestCase {
                    name: "valid_active_jobs_filter".to_string(),
                    args_json: json!({ "status_filter": "active", "limit": 10 }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                },
                SkillSmokeTestCase {
                    name: "invalid_status_filter".to_string(),
                    args_json: json!({ "status_filter": "unknown_state" }),
                    expect_schema_valid: true,
                    expect_semantic_valid: false,
                },
            ],
        };

        Self {
            descriptor,
            scheduler: None,
        }
    }

    pub fn with_scheduler(scheduler: Arc<JobScheduler>) -> Self {
        let mut s = Self::new();
        s.scheduler = Some(scheduler);
        s
    }
}

impl Skill for JobsListPlaceholderSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let parsed: JobsListArgs = serde_json::from_value(validated_args.clone())
            .map_err(|e| format!("invalid JobsListArgs: {e}"))?;
        if let Some(ref st) = parsed.status_filter {
            match st.trim().to_lowercase().as_str() {
                "active" | "scheduled" | "completed" | "all" => {}
                other => {
                    return Err(format!(
                        "unsupported status_filter '{other}' (expected 'active', 'scheduled', 'completed', or 'all')"
                    ));
                }
            }
        }
        if let Some(limit) = parsed.limit {
            if !(1..=50).contains(&limit) {
                return Err("field 'limit' must be between 1 and 50".to_string());
            }
        }
        Ok(())
    }

    fn resolve_targets(&self, validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        let filter = validated_args
            .get("status_filter")
            .and_then(Value::as_str)
            .unwrap_or("all");
        Ok(vec![ResolvedTarget {
            kind: "local_jobs_queue".to_string(),
            identifier: format!("jobs:{filter}"),
            summary: format!("Список задач со статусом '{filter}'"),
        }])
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(ref scheduler) = self.scheduler else {
                return Err(CoreError::ResourceRejected(
                    "skill_unavailable: jobs.list registered as descriptor in stage 5A; execution is unavailable until stage 6"
                        .to_string(),
                ));
            };
            let parsed: JobsListArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            let status_filter = match parsed
                .status_filter
                .as_deref()
                .unwrap_or("all")
                .trim()
                .to_lowercase()
                .as_str()
            {
                "active" | "scheduled" => Some(JobStatus::Active),
                "completed" => Some(JobStatus::Completed),
                _ => None,
            };
            let limit = parsed.limit.unwrap_or(20).clamp(1, 50);
            let jobs = scheduler
                .list_jobs(Some(ctx.user_id), status_filter, limit)
                .await
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let jobs_json: Vec<Value> = jobs
                .iter()
                .filter_map(|j| serde_json::to_value(j).ok())
                .collect();
            let res_dto = JobsListResult {
                status: "ok".to_string(),
                jobs: jobs_json,
            };
            let structured = serde_json::to_value(&res_dto)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            Ok(SkillExecutionOutput {
                content: serde_json::to_string(&structured).unwrap_or_default(),
                contains_external_claims: false,
                structured_output: Some(structured),
                outcome: OperationOutcome::Succeeded,
                provider_reference: Some("local_jobs_db".to_string()),
                observed_effect: ObservedEffect::ReadItems {
                    count: res_dto.jobs.len(),
                },
                safe_summary: format!("jobs.list: возвращено {} задач", res_dto.jobs.len()),
                retryability: Retryability::Retryable,
                evidence: Vec::new(),
            })
        })
    }
}

// ============================================================================
// 6. Дескриптор `telegram.notify_owner`
//    (внешняя отправка требует approval; до 5B и этапа 6 блокируется, п. 2 `5.md`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelegramNotifyOwnerArgs {
    /// Текст уведомления владельцу в Telegram (не пустой, до 2000 символов).
    pub message: String,
    /// Уровень важности: `info`, `warning`, `urgent`.
    #[serde(default)]
    pub urgency: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TelegramNotifyOwnerResult {
    pub delivered: bool,
    pub message_id: Option<String>,
}

pub struct TelegramNotifyOwnerPlaceholderSkill {
    descriptor: SkillDescriptor,
    dispatcher: Option<Arc<TelegramUpdateDispatcher>>,
}

impl Default for TelegramNotifyOwnerPlaceholderSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl TelegramNotifyOwnerPlaceholderSkill {
    pub fn new() -> Self {
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::NotifyExternal);

        let descriptor = SkillDescriptor {
            name: "telegram.notify_owner".to_string(),
            description: "Отправка внешнего уведомления владельцу в Telegram (требует явного подтверждения владельца)".to_string(),
            required_capability: Capability::NotifyExternal,
            risk_class: SkillRiskClass::MutatingRequiresApproval,
            read_only: false,
            parameters_json_schema: generate_clean_schema::<TelegramNotifyOwnerArgs>(),
            id: "telegram.notify_owner".to_string(),
            version: "1.0.0".to_string(),
            semantic_description: "Отправляет сообщение исключительно аутентифицированному владельцу в Telegram. Единственная внешняя отправка в v1; всегда требует явного подтверждения.".to_string(),
            aliases: vec![
                "notify_owner".to_string(),
                "telegram_send".to_string(),
                "уведомить_владельца".to_string(),
            ],
            intent_examples: vec![
                "отправь мне уведомление в телеграм".to_string(),
                "напиши владельцу в telegram о завершении задачи".to_string(),
            ],
            result_json_schema: generate_clean_schema::<TelegramNotifyOwnerResult>(),
            capabilities,
            side_effect_class: SideEffectClass::ExternalCommunication,
            timeout_ms: 8_000,
            retry_policy: SkillRetryPolicy::no_retry(),
            idempotency: IdempotencyCapabilities::non_idempotent_external(),
            approval_requirement: ApprovalRequirement::AlwaysHighImpact,
            result_limits: SkillResultLimits {
                max_output_bytes: 4096,
                max_items: 1,
            },
            test_cases: vec![
                SkillSmokeTestCase {
                    name: "valid_owner_notification".to_string(),
                    args_json: json!({
                        "message": "Резервное копирование завершено",
                        "urgency": "info"
                    }),
                    expect_schema_valid: true,
                    expect_semantic_valid: true,
                },
                SkillSmokeTestCase {
                    name: "empty_message_rejected".to_string(),
                    args_json: json!({ "message": "   " }),
                    expect_schema_valid: true,
                    expect_semantic_valid: false,
                },
            ],
        };

        Self {
            descriptor,
            dispatcher: None,
        }
    }

    pub fn with_dispatcher(dispatcher: Arc<TelegramUpdateDispatcher>) -> Self {
        let mut s = Self::new();
        s.dispatcher = Some(dispatcher);
        s
    }
}

impl Skill for TelegramNotifyOwnerPlaceholderSkill {
    fn descriptor(&self) -> &SkillDescriptor {
        &self.descriptor
    }

    fn check_semantic_constraints(&self, validated_args: &Value) -> Result<(), String> {
        let parsed: TelegramNotifyOwnerArgs = serde_json::from_value(validated_args.clone())
            .map_err(|e| format!("invalid TelegramNotifyOwnerArgs: {e}"))?;
        let msg = parsed.message.trim();
        if msg.is_empty() {
            return Err("field 'message' cannot be empty".to_string());
        }
        if msg.chars().count() > 2000 {
            return Err("field 'message' exceeds maximum length of 2000 characters".to_string());
        }
        if let Some(reason) = contains_forbidden_control_or_traversal(msg, false) {
            return Err(reason.to_string());
        }
        if let Some(ref u) = parsed.urgency {
            match u.trim().to_lowercase().as_str() {
                "info" | "warning" | "urgent" => {}
                other => {
                    return Err(format!(
                        "unsupported urgency '{other}' (expected 'info', 'warning', or 'urgent')"
                    ));
                }
            }
        }
        Ok(())
    }

    fn resolve_targets(&self, _validated_args: &Value) -> Result<Vec<ResolvedTarget>, String> {
        Ok(vec![ResolvedTarget {
            kind: "telegram_owner_chat".to_string(),
            identifier: "owner_primary".to_string(),
            summary: "Личный чат владельца в Telegram".to_string(),
        }])
    }

    fn build_approval_preview(
        &self,
        validated_args: &Value,
        _resolved_targets: &[ResolvedTarget],
    ) -> crate::security::approvals::ApprovalPreview {
        let msg = validated_args
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let urgency = validated_args
            .get("urgency")
            .and_then(Value::as_str)
            .unwrap_or("info");
        crate::security::approvals::ApprovalPreview {
            recipient: Some("owner_primary".to_string()),
            target_path: None,
            diff_preview: Some(msg.to_string()),
            scheduled_time: None,
            timezone: None,
            effect_summary: format!("Telegram notify_owner (urgency={urgency}): {msg}"),
        }
    }

    fn content_attachment_hashes(
        &self,
        validated_args: &Value,
    ) -> std::collections::BTreeMap<String, String> {
        let mut map = std::collections::BTreeMap::new();
        if let Some(msg) = validated_args.get("message").and_then(Value::as_str) {
            map.insert(
                "message".to_string(),
                crate::security::approvals::sha256_hex(msg.trim().as_bytes()),
            );
        }
        if let Some(urg) = validated_args.get("urgency").and_then(Value::as_str) {
            map.insert(
                "urgency".to_string(),
                crate::security::approvals::sha256_hex(urg.trim().as_bytes()),
            );
        }
        map
    }

    fn execute<'a>(
        &'a self,
        validated_args: Value,
        _ctx: SkillContext,
    ) -> Pin<Box<dyn Future<Output = Result<SkillExecutionOutput, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(ref dispatcher) = self.dispatcher else {
                return Err(CoreError::ApprovalsUnavailable);
            };
            let parsed: TelegramNotifyOwnerArgs = serde_json::from_value(validated_args)
                .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
            match dispatcher
                .send_proactive_owner_message(parsed.message.trim())
                .await
            {
                Ok(sent) => {
                    let msg_ref = format!("tg:{}:{}", sent.chat_id, sent.message_id);
                    let res_dto = TelegramNotifyOwnerResult {
                        delivered: true,
                        message_id: Some(msg_ref.clone()),
                    };
                    let structured = serde_json::to_value(&res_dto)
                        .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
                    Ok(SkillExecutionOutput {
                        content: serde_json::to_string(&structured).unwrap_or_default(),
                        contains_external_claims: false,
                        structured_output: Some(structured),
                        outcome: OperationOutcome::Succeeded,
                        provider_reference: Some(msg_ref.clone()),
                        observed_effect: ObservedEffect::ExternalAction {
                            summary: format!("Доставлено владельцу в Telegram ({msg_ref})"),
                        },
                        safe_summary: "telegram.notify_owner: сообщение доставлено владельцу"
                            .to_string(),
                        retryability: Retryability::NonRetryable,
                        evidence: Vec::new(),
                    })
                }
                Err(err) => {
                    let err_text = err.to_string();
                    let lower = err_text.to_ascii_lowercase();
                    // П. 6 `11.md` (N3, N11): если произошёл таймаут или обрыв после возможного принятия сервером —
                    // сохраняем UnknownOutcome и запрещаем blind retry без сверки.
                    if lower.contains("timeout")
                        || lower.contains("timed out")
                        || lower.contains("unknown_outcome")
                    {
                        let res_dto = TelegramNotifyOwnerResult {
                            delivered: false,
                            message_id: None,
                        };
                        let structured = serde_json::to_value(&res_dto)
                            .map_err(|e| CoreError::ResourceRejected(e.to_string()))?;
                        return Ok(SkillExecutionOutput {
                            content: serde_json::to_string(&structured).unwrap_or_default(),
                            contains_external_claims: false,
                            structured_output: Some(structured),
                            outcome: OperationOutcome::UnknownOutcome,
                            provider_reference: None,
                            observed_effect: ObservedEffect::ExternalAction {
                                summary: format!(
                                    "Исход отправки в Telegram неопределён (таймаут после отправки): {err_text}; требуется сверка перед повтором"
                                ),
                            },
                            safe_summary: format!(
                                "telegram.notify_owner: UnknownOutcome ({err_text}) — blind retry запрещён"
                            ),
                            retryability: Retryability::UnsafeUnknownOutcome,
                            evidence: Vec::new(),
                        });
                    }
                    Err(CoreError::ResourceRejected(format!(
                        "telegram.notify_owner failed: {err_text}"
                    )))
                }
            }
        })
    }
}