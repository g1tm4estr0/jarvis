// src/skills/catalog.rs
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use strsim::jaro_winkler;

use crate::skills::types::{
    validate_value_against_schema, ApprovalRequirement, SideEffectClass, Skill, SkillDescriptor,
    SkillError,
};

/// Опциональный семантический адаптер для поиска по каталогу навыков (п. 2 `5.md`).
pub trait SkillSemanticSearchAdapter: Send + Sync {
    /// Возвращает пары `(skill_id, similarity_score_0_to_1)` для переданных кандидатов.
    fn rank_skills(&self, query: &str, candidate_ids: &[String]) -> Vec<(String, f32)>;
}

/// Запрос на поиск навыков в каталоге (`skills.search`, п. 2 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillCatalogSearchRequest {
    pub query: String,
    pub limit: usize,
    pub include_mutating: bool,
}

impl Default for SkillCatalogSearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            limit: 6,
            include_mutating: true,
        }
    }
}

/// Компактная карточка навыка в результатах поиска (п. 2 `5.md`).
/// Полные JSON-схемы аргументов и результата намеренно НЕ входят в карточку поиска
/// и подгружаются только после отбора через `load_selected_schemas`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillCatalogSearchHit {
    pub id: String,
    pub version: String,
    pub summary: String,
    pub semantic_description: String,
    pub aliases: Vec<String>,
    pub intent_examples: Vec<String>,
    pub side_effect_class: SideEffectClass,
    pub approval_requirement: ApprovalRequirement,
    pub read_only: bool,
    pub score: u32,
}

/// Полные JSON-схемы навыка, подгружаемые только после отбора (п. 2 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectedSkillSchema {
    pub id: String,
    pub version: String,
    pub parameters_json_schema: Value,
    pub result_json_schema: Value,
}

/// Статический реестр навыков Jarvis (п. 1 и п. 2 `5.md`).
/// Не загружает динамические библиотеки (`dlopen`) и не расширяет глобальные права при регистрации.
#[derive(Clone, Default)]
pub struct SkillCatalog {
    skills: Arc<RwLock<BTreeMap<String, Arc<dyn Skill>>>>,
    semantic_adapter: Option<Arc<dyn SkillSemanticSearchAdapter>>,
}

impl SkillCatalog {
    pub fn new() -> Self {
        Self {
            skills: Arc::new(RwLock::new(BTreeMap::new())),
            semantic_adapter: None,
        }
    }

    pub fn with_semantic_adapter(mut self, adapter: Arc<dyn SkillSemanticSearchAdapter>) -> Self {
        self.semantic_adapter = Some(adapter);
        self
    }

    /// Регистрирует навык после проверки его `SkillDescriptor` и встроенного набора `test_cases`.
    pub fn register(&self, skill: Arc<dyn Skill>) -> Result<(), SkillError> {
        let desc = skill.descriptor();
        desc.validate_contract()?;
        Self::verify_descriptor_smoke_tests(skill.as_ref())?;

        let mut map = self
            .skills
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(desc.id.clone(), skill);
        Ok(())
    }

    /// Регистрирует навык без остановки при дубликатах (для обратной совместимости с `Orchestrator::register_skill`).
    pub fn register_unchecked(&self, skill: Arc<dyn Skill>) {
        let id = if skill.descriptor().id.trim().is_empty() {
            skill.descriptor().name.clone()
        } else {
            skill.descriptor().id.clone()
        };
        let mut map = self
            .skills
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(id, skill);
    }

    /// Прогоняет декларативные `test_cases` из паспорта навыка против его JSON Schema и `check_semantic_constraints`.
    pub fn verify_descriptor_smoke_tests(skill: &dyn Skill) -> Result<(), SkillError> {
        let desc = skill.descriptor();
        for tc in &desc.test_cases {
            let schema_ok =
                validate_value_against_schema(&desc.parameters_json_schema, &tc.args_json).is_ok();
            if schema_ok != tc.expect_schema_valid {
                return Err(SkillError::InvalidDescriptor {
                    tool_id: desc.id.clone(),
                    reason: format!(
                        "smoke test '{}' schema expectation failed: expected {}, got {}",
                        tc.name, tc.expect_schema_valid, schema_ok
                    ),
                });
            }

            if schema_ok {
                let semantic_ok = skill.check_semantic_constraints(&tc.args_json).is_ok();
                if semantic_ok != tc.expect_semantic_valid {
                    return Err(SkillError::InvalidDescriptor {
                        tool_id: desc.id.clone(),
                        reason: format!(
                            "smoke test '{}' semantic expectation failed: expected {}, got {}",
                            tc.name, tc.expect_semantic_valid, semantic_ok
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.is_empty()
    }

    pub fn len(&self) -> usize {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.len()
    }

    /// Ищет навык по точному `id` или по зарегистрированному `alias`.
    pub fn get(&self, id_or_alias: &str) -> Option<Arc<dyn Skill>> {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(found) = map.get(id_or_alias) {
            return Some(found.clone());
        }
        let needle = id_or_alias.trim().to_lowercase();
        for skill in map.values() {
            if skill
                .descriptor()
                .aliases
                .iter()
                .any(|a| a.trim().to_lowercase() == needle)
            {
                return Some(skill.clone());
            }
        }
        None
    }

    /// Проверяет существование навыка и соответствие запрошенной версии (п. 3 `5.md`).
    pub fn get_version(
        &self,
        id_or_alias: &str,
        requested_version: Option<&str>,
    ) -> Result<Arc<dyn Skill>, SkillError> {
        let Some(skill) = self.get(id_or_alias) else {
            return Err(SkillError::UnknownTool {
                tool_id: id_or_alias.to_string(),
            });
        };

        if let Some(req_ver) = requested_version {
            let trimmed = req_ver.trim();
            if !trimmed.is_empty() && trimmed != skill.descriptor().version {
                return Err(SkillError::VersionMismatch {
                    tool_id: skill.descriptor().id.clone(),
                    requested: trimmed.to_string(),
                    registered: skill.descriptor().version.clone(),
                });
            }
        }

        Ok(skill)
    }

    pub fn list_descriptors(&self) -> Vec<SkillDescriptor> {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.values().map(|s| s.descriptor().clone()).collect()
    }

    /// Выполняет поиск навыков по описаниям, алиасам и примерам намерений (+ опциональный semantic adapter).
    /// Полные схемы аргументов и результатов НЕ включаются в выдачу.
    pub fn search(&self, req: &SkillCatalogSearchRequest) -> Vec<SkillCatalogSearchHit> {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let query_folded = fold_russian_text(&req.query);
        let query_tokens: Vec<String> = query_folded
            .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '_')
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();

        let candidate_ids: Vec<String> = map
            .values()
            .filter(|s| req.include_mutating || s.descriptor().read_only)
            .map(|s| s.descriptor().id.clone())
            .collect();

        let semantic_scores: HashMap<String, u32> = if let Some(adapter) = &self.semantic_adapter {
            if !query_folded.is_empty() {
                adapter
                    .rank_skills(&req.query, &candidate_ids)
                    .into_iter()
                    .map(|(id, score)| (id, (score.clamp(0.0, 1.0) * 300.0) as u32))
                    .collect()
            } else {
                HashMap::new()
            }
        } else {
            HashMap::new()
        };

        let mut hits: Vec<SkillCatalogSearchHit> = Vec::new();

        for skill in map.values() {
            let d = skill.descriptor();
            if !req.include_mutating && !d.read_only {
                continue;
            }

            let lexical_score = score_descriptor_against_query(d, &query_folded, &query_tokens);
            let sem_bonus = semantic_scores.get(&d.id).copied().unwrap_or(0);
            let total_score = lexical_score.saturating_add(sem_bonus);

            if query_folded.is_empty() || total_score > 0 {
                hits.push(SkillCatalogSearchHit {
                    id: d.id.clone(),
                    version: d.version.clone(),
                    summary: d.description.clone(),
                    semantic_description: d.semantic_description.clone(),
                    aliases: d.aliases.clone(),
                    intent_examples: d.intent_examples.clone(),
                    side_effect_class: d.side_effect_class,
                    approval_requirement: d.approval_requirement,
                    read_only: d.read_only,
                    score: if query_folded.is_empty() { 100 } else { total_score },
                });
            }
        }

        hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        let limit = req.limit.max(1);
        hits.truncate(limit);
        hits
    }

    /// Подгружает полные JSON-схемы аргументов и результатов ТОЛЬКО для отобранных `skill_id` (п. 2 `5.md`).
    pub fn load_selected_schemas(&self, selected_ids: &[String]) -> Vec<SelectedSkillSchema> {
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();

        for raw_id in selected_ids {
            if let Some(skill) = self.get(raw_id) {
                let d = skill.descriptor();
                if seen.insert(d.id.clone()) {
                    out.push(SelectedSkillSchema {
                        id: d.id.clone(),
                        version: d.version.clone(),
                        parameters_json_schema: d.parameters_json_schema.clone(),
                        result_json_schema: d.result_json_schema.clone(),
                    });
                }
            }
        }
        out
    }

    /// Строит массив `tools` в формате OpenAI `/v1/chat/completions` для выбранных навыков
    /// (или всех зарегистрированных навыков, если `selected_ids == None`).
    pub fn build_llm_tools_spec_for(&self, selected_ids: Option<&[String]>) -> Option<Vec<Value>> {
        let map = self
            .skills
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map.is_empty() {
            return None;
        }

        let specs: Vec<Value> = match selected_ids {
            Some(ids) => ids
                .iter()
                .filter_map(|id| self.get(id))
                .map(|s| descriptor_to_openai_tool_spec(s.descriptor()))
                .collect(),
            None => map
                .values()
                .map(|s| descriptor_to_openai_tool_spec(s.descriptor()))
                .collect(),
        };

        if specs.is_empty() {
            None
        } else {
            Some(specs)
        }
    }
}

fn descriptor_to_openai_tool_spec(d: &SkillDescriptor) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": d.name,
            "description": d.description,
            "parameters": d.parameters_json_schema,
        }
    })
}

fn fold_russian_text(input: &str) -> String {
    input.trim().to_lowercase().replace('ё', "е")
}

fn score_descriptor_against_query(
    d: &SkillDescriptor,
    query_folded: &str,
    query_tokens: &[String],
) -> u32 {
    if query_folded.is_empty() {
        return 0;
    }

    let id_folded = fold_russian_text(&d.id);
    let summary_folded = fold_russian_text(&d.description);
    let semantic_folded = fold_russian_text(&d.semantic_description);
    let aliases_folded: Vec<String> = d.aliases.iter().map(|a| fold_russian_text(a)).collect();
    let intents_folded: Vec<String> = d
        .intent_examples
        .iter()
        .map(|i| fold_russian_text(i))
        .collect();

    let mut score = 0u32;

    if id_folded == query_folded || aliases_folded.iter().any(|a| a == query_folded) {
        score = score.saturating_add(1_000);
    } else if query_folded.contains(&id_folded) || id_folded.contains(query_folded) {
        score = score.saturating_add(550);
    }

    for alias in &aliases_folded {
        if !alias.is_empty() && (query_folded.contains(alias) || alias.contains(query_folded)) {
            score = score.saturating_add(450);
        }
    }

    for intent in &intents_folded {
        if !intent.is_empty() && (query_folded.contains(intent) || intent.contains(query_folded)) {
            score = score.saturating_add(400);
        }
    }

    for tok in query_tokens {
        if tok.chars().count() < 2 {
            continue;
        }
        let stem_prefix: String = tok.chars().take(5).collect();

        if id_folded.contains(tok) {
            score = score.saturating_add(220);
        }
        if aliases_folded
            .iter()
            .any(|a| a.contains(tok) || (stem_prefix.chars().count() >= 4 && a.contains(&stem_prefix)))
        {
            score = score.saturating_add(180);
        }
        if intents_folded
            .iter()
            .any(|i| i.contains(tok) || (stem_prefix.chars().count() >= 4 && i.contains(&stem_prefix)))
        {
            score = score.saturating_add(140);
        }
        if summary_folded.contains(tok)
            || (stem_prefix.chars().count() >= 4 && summary_folded.contains(&stem_prefix))
        {
            score = score.saturating_add(100);
        }
        if semantic_folded.contains(tok)
            || (stem_prefix.chars().count() >= 4 && semantic_folded.contains(&stem_prefix))
        {
            score = score.saturating_add(90);
        }

        if tok.chars().count() >= 4 {
            for candidate in std::iter::once(&id_folded).chain(aliases_folded.iter()) {
                let sim = jaro_winkler(candidate, tok);
                if sim >= 0.87 {
                    score = score.saturating_add((sim * 120.0) as u32);
                }
            }
        }
    }

    score
}