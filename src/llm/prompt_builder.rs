// src/llm/prompt_builder.rs
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::request::Channel;
use crate::error::LlmError;
use crate::llm::protocol::{LlmMessage, MessageRole};
use crate::llm::token_budget::{
    ResolvedOperationBudget, TokenBudgetManager, TokenEstimateSource,
};
use crate::wiki::retriever::ContextItem;

/// Элемент внешних или локальных доказательств (`Evidence` в `3.md` п. 5;
/// на Этапе 4 сюда поступают элементы `EvidencePacket`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceBlock {
    pub evidence_id: String,
    pub source_title: String,
    pub url_or_origin: String,
    pub snippet: String,
    /// Первичные (`is_primary = true`) доказательства сохраняются дольше второстепенных (`false`).
    pub is_primary: bool,
    pub token_cost: u32,
}

/// Запись истории диалога с сохранением ролей и неделимых пар вызова инструмента (`3.md` п. 5 и п. 6:
/// «Сохраняй роли сообщений и пары tool call/result. Не превращай всю историю в одну строку system prompt.
/// Не обрезай JSON и tool-call пары посередине»).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryEntry {
    UserMessage {
        content: String,
        token_cost: u32,
    },
    AssistantMessage {
        content: String,
        token_cost: u32,
    },
    /// Неделимый шаг вызова инструмента: сообщение ассистента с JSON-вызовом и ответ `MessageRole::Tool`.
    /// Либо входит в промпт целиком (оба сообщения), либо целиком вытесняется при нехватке бюджета.
    AtomicToolTurn {
        assistant_tool_call_json: String,
        tool_name: String,
        tool_call_id: String,
        tool_result_json: String,
        combined_token_cost: u32,
    },
}

impl HistoryEntry {
    pub fn token_cost(&self) -> u32 {
        match self {
            Self::UserMessage { token_cost, .. } => *token_cost,
            Self::AssistantMessage { token_cost, .. } => *token_cost,
            Self::AtomicToolTurn {
                combined_token_cost,
                ..
            } => *combined_token_cost,
        }
    }
}

/// Структурированный вход сборщика контекста (`3.md` п. 5:
/// неизменные system rules, доступные tool schemas, динамическое состояние,
/// извлечённая память, история, evidence, текущий запрос + аргументы одобренного действия).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptBuildInput {
    /// Неизменные системные правила и запреты (НЕПРИКОСНОВЕННО — никогда не обрезаются).
    pub system_rules: String,
    /// Доступные JSON-схемы инструментов (учитываются в бюджете до добавления памяти).
    pub tool_schemas: Vec<Value>,
    /// Динамическое состояние окружения/сессии (текущее время, канал, режим).
    pub dynamic_state: Option<String>,
    /// Извлечённая память Wiki, упорядоченная по убыванию релевантности (хвост — наименее релевантные).
    pub retrieved_memory: Vec<ContextItem>,
    /// История сообщений от старых к новым.
    pub history: Vec<HistoryEntry>,
    /// Доказательства (`EvidenceBlock`), первичные и второстепенные.
    pub evidence: Vec<EvidenceBlock>,
    /// Точные JSON-аргументы одобренного действия (НЕПРИКОСНОВЕННО — никогда не обрезаются).
    pub approved_action_args_json: Option<String>,
    /// Точный исходный запрос пользователя (НЕПРИКОСНОВЕННО — никогда не обрезается).
    pub current_user_query: String,
}

/// Отчёт о проверке бюджета и выполненных сокращениях при сборке контекста.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTrimReport {
    pub dropped_memory_items: usize,
    pub dropped_history_entries: usize,
    pub dropped_secondary_evidence: usize,
    pub dropped_primary_evidence: usize,
    pub estimate_source: TokenEstimateSource,
    pub used_input_tokens: u32,
    pub available_input_tokens: u32,
    pub reserved_output_tokens: u32,
}

/// Готовый собранный промпт для передачи в `LlmRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssembledPrompt {
    pub messages: Vec<LlmMessage>,
    pub tools: Option<Vec<Value>>,
    pub max_tokens: u32,
    pub enable_thinking: bool,
    pub trim_report: PromptTrimReport,
}

pub struct PromptBuilder;

impl PromptBuilder {
    /// Асинхронно подсчитывает стоимости всех блоков через `TokenBudgetManager` (`/tokenize` с кэшем
    /// или эвристику с safety margin) и собирает контекст в пределах бюджета.
    pub async fn build_with_budget_manager(
        mut input: PromptBuildInput,
        channel: Channel,
        external_client_active: bool,
        override_enable_thinking: Option<bool>,
        budget_mgr: &TokenBudgetManager,
    ) -> Result<AssembledPrompt, LlmError> {
        let mut worst_source = TokenEstimateSource::ExactBackendTokenize;

        // 1. Подсчёт стоимости схем инструментов
        let mut tool_schemas_tokens = 0u32;
        for schema in &input.tool_schemas {
            let s = schema.to_string();
            let c = budget_mgr.count_tokens_or_heuristic(&s).await;
            tool_schemas_tokens = tool_schemas_tokens.saturating_add(c.tokens.saturating_add(8));
            worst_source = merge_estimate_source(worst_source, c.source);
        }

        // 2. Резервируем output до добавления памяти
        let resolved_budget = budget_mgr.resolve_budget(
            channel,
            external_client_active,
            tool_schemas_tokens,
            override_enable_thinking,
        );

        // 3. Уточняем стоимости элементов памяти, истории и evidence через токенизатор
        for item in &mut input.retrieved_memory {
            let formatted = format_memory_item(item);
            let c = budget_mgr.count_tokens_or_heuristic(&formatted).await;
            item.token_cost = c.tokens.max(1);
            worst_source = merge_estimate_source(worst_source, c.source);
        }

        for entry in &mut input.history {
            match entry {
                HistoryEntry::UserMessage { content, token_cost }
                | HistoryEntry::AssistantMessage { content, token_cost } => {
                    let c = budget_mgr.count_tokens_or_heuristic(content).await;
                    *token_cost = c.tokens.saturating_add(4);
                    worst_source = merge_estimate_source(worst_source, c.source);
                }
                HistoryEntry::AtomicToolTurn {
                    assistant_tool_call_json,
                    tool_result_json,
                    combined_token_cost,
                    ..
                } => {
                    let c1 = budget_mgr
                        .count_tokens_or_heuristic(assistant_tool_call_json)
                        .await;
                    let c2 = budget_mgr.count_tokens_or_heuristic(tool_result_json).await;
                    *combined_token_cost = c1.tokens.saturating_add(c2.tokens).saturating_add(10);
                    worst_source = merge_estimate_source(worst_source, c1.source);
                    worst_source = merge_estimate_source(worst_source, c2.source);
                }
            }
        }

        for ev in &mut input.evidence {
            let formatted = format_evidence_block(ev);
            let c = budget_mgr.count_tokens_or_heuristic(&formatted).await;
            ev.token_cost = c.tokens.max(1);
            worst_source = merge_estimate_source(worst_source, c.source);
        }

        let sys_c = budget_mgr.count_tokens_or_heuristic(&input.system_rules).await;
        worst_source = merge_estimate_source(worst_source, sys_c.source);

        let dyn_tokens = if let Some(dyn_state) = &input.dynamic_state {
            let c = budget_mgr.count_tokens_or_heuristic(dyn_state).await;
            worst_source = merge_estimate_source(worst_source, c.source);
            c.tokens.saturating_add(6)
        } else {
            0
        };

        let approved_tokens = if let Some(app_json) = &input.approved_action_args_json {
            let c = budget_mgr.count_tokens_or_heuristic(app_json).await;
            worst_source = merge_estimate_source(worst_source, c.source);
            c.tokens.saturating_add(8)
        } else {
            0
        };

        let query_c = budget_mgr
            .count_tokens_or_heuristic(&input.current_user_query)
            .await;
        worst_source = merge_estimate_source(worst_source, query_c.source);

        Self::assemble_with_precomputed_costs(
            input,
            &resolved_budget,
            sys_c.tokens.saturating_add(6),
            dyn_tokens,
            approved_tokens,
            query_c.tokens.saturating_add(6),
            worst_source,
        )
    }

    /// Детерминированная сборка контекста по уже вычисленным стоимостям токенов.
    /// Гарантирует соблюдение всех инвариантов п. 5 и п. 6 Этапа 3:
    /// - Не обрезает `system_rules`, `current_user_query`, `approved_action_args_json`.
    /// - Проверяет целостность JSON в `approved_action_args_json` и `AtomicToolTurn`.
    /// - При переполнении сокращает строго в порядке:
    ///   1) низкорелевантные фрагменты памяти (`retrieved_memory` с хвоста);
    ///   2) старую историю (`history` с головы, сохраняя неделимость `AtomicToolTurn`);
    ///   3) второстепенные `evidence` (`is_primary == false`, с хвоста), и лишь в крайнем случае первичные `evidence`.
    pub fn assemble_with_precomputed_costs(
        mut input: PromptBuildInput,
        budget: &ResolvedOperationBudget,
        system_rules_tokens: u32,
        dynamic_state_tokens: u32,
        approved_action_tokens: u32,
        current_query_tokens: u32,
        estimate_source: TokenEstimateSource,
    ) -> Result<AssembledPrompt, LlmError> {
        if input.system_rules.trim().is_empty() {
            return Err(LlmError::Protocol(
                "system_rules cannot be empty in PromptBuilder".to_string(),
            ));
        }
        if input.current_user_query.trim().is_empty() {
            return Err(LlmError::Protocol(
                "current_user_query cannot be empty in PromptBuilder".to_string(),
            ));
        }

        // Проверяем валидность JSON в аргументах одобренного действия и парах инструментов
        if let Some(approved_json) = &input.approved_action_args_json {
            serde_json::from_str::<Value>(approved_json).map_err(|e| {
                LlmError::Protocol(format!(
                    "approved_action_args_json is not valid complete JSON: {e}"
                ))
            })?;
        }

        for entry in &input.history {
            if let HistoryEntry::AtomicToolTurn {
                assistant_tool_call_json,
                tool_result_json,
                tool_name,
                ..
            } = entry
            {
                serde_json::from_str::<Value>(assistant_tool_call_json).map_err(|e| {
                    LlmError::Protocol(format!(
                        "AtomicToolTurn assistant_tool_call_json for '{tool_name}' is invalid JSON: {e}"
                    ))
                })?;
                serde_json::from_str::<Value>(tool_result_json).map_err(|e| {
                    LlmError::Protocol(format!(
                        "AtomicToolTurn tool_result_json for '{tool_name}' is invalid JSON: {e}"
                    ))
                })?;
            }
        }

        // Неприкосновенное ядро (system_rules + approved_action_args + current_user_query + dynamic_state)
        let mandatory_tokens = system_rules_tokens
            .saturating_add(dynamic_state_tokens)
            .saturating_add(approved_action_tokens)
            .saturating_add(current_query_tokens);

        if mandatory_tokens > budget.available_input_tokens {
            return Err(LlmError::ContextOverflow {
                requested_tokens: Some(mandatory_tokens),
                limit_tokens: Some(budget.available_input_tokens),
                details: "mandatory non-trimmable blocks (system_rules + query + approved_action) exceed available_input_tokens".to_string(),
            });
        }

        let mut memory_tokens: u32 = input
            .retrieved_memory
            .iter()
            .map(|m| m.token_cost)
            .fold(0u32, u32::saturating_add);
        let mut history_tokens: u32 = input
            .history
            .iter()
            .map(HistoryEntry::token_cost)
            .fold(0u32, u32::saturating_add);
        let mut evidence_tokens: u32 = input
            .evidence
            .iter()
            .map(|e| e.token_cost)
            .fold(0u32, u32::saturating_add);

        let mut dropped_memory_items = 0usize;
        let mut dropped_history_entries = 0usize;
        let mut dropped_secondary_evidence = 0usize;
        let mut dropped_primary_evidence = 0usize;

        let total_used = |mem: u32, hist: u32, ev: u32| -> u32 {
            mandatory_tokens
                .saturating_add(mem)
                .saturating_add(hist)
                .saturating_add(ev)
        };

        // Шаг вытеснения 1: убираем низкорелевантные фрагменты памяти (с конца списка)
        while total_used(memory_tokens, history_tokens, evidence_tokens)
            > budget.available_input_tokens
            && !input.retrieved_memory.is_empty()
        {
            if let Some(removed) = input.retrieved_memory.pop() {
                memory_tokens = memory_tokens.saturating_sub(removed.token_cost);
                dropped_memory_items += 1;
            }
        }

        // Шаг вытеснения 2: убираем самую старую историю (с начала списка, сохраняя неделимость AtomicToolTurn)
        while total_used(memory_tokens, history_tokens, evidence_tokens)
            > budget.available_input_tokens
            && !input.history.is_empty()
        {
            let removed = input.history.remove(0);
            history_tokens = history_tokens.saturating_sub(removed.token_cost());
            dropped_history_entries += 1;
        }

        // Шаг вытеснения 3a: убираем второстепенные evidence (is_primary == false, с конца)
        while total_used(memory_tokens, history_tokens, evidence_tokens)
            > budget.available_input_tokens
        {
            if let Some(pos) = input.evidence.iter().rposition(|e| !e.is_primary) {
                let removed = input.evidence.remove(pos);
                evidence_tokens = evidence_tokens.saturating_sub(removed.token_cost);
                dropped_secondary_evidence += 1;
            } else {
                break;
            }
        }

        // Шаг вытеснения 3b: если всё ещё переполнение — убираем оставшиеся первичные evidence с конца
        while total_used(memory_tokens, history_tokens, evidence_tokens)
            > budget.available_input_tokens
            && !input.evidence.is_empty()
        {
            if let Some(removed) = input.evidence.pop() {
                evidence_tokens = evidence_tokens.saturating_sub(removed.token_cost);
                dropped_primary_evidence += 1;
            }
        }

        let final_used_tokens = total_used(memory_tokens, history_tokens, evidence_tokens);

        // Сборка массива сообщений LlmMessage:
        // 1. Стабильный префикс: неизменные system_rules в первом System-сообщении
        let mut messages = Vec::new();
        messages.push(LlmMessage::system(input.system_rules));

        // 2. Динамический контекст (состояние + извлечённая память Wiki + собранные evidence)
        // в отдельном системном контекстном блоке, чтобы не смешивать неизменный префикс и историю диалога
        let mut context_sections = Vec::new();
        if let Some(dyn_state) = input.dynamic_state {
            if !dyn_state.trim().is_empty() {
                context_sections.push(format!("[ДИНАМИЧЕСКОЕ СОСТОЯНИЕ]\n{}", dyn_state.trim()));
            }
        }
        if !input.retrieved_memory.is_empty() {
            let mem_block = input
                .retrieved_memory
                .iter()
                .map(format_memory_item)
                .collect::<Vec<_>>()
                .join("\n\n");
            context_sections.push(format!("[ИЗВЛЕЧЁННАЯ ПАМЯТЬ WIKI]\n{mem_block}"));
        }
        if !input.evidence.is_empty() {
            let ev_block = input
                .evidence
                .iter()
                .map(format_evidence_block)
                .collect::<Vec<_>>()
                .join("\n\n");
            context_sections.push(format!("[ПРОВЕРЕННЫЕ ИСТОЧНИКИ (EVIDENCE)]\n{ev_block}"));
        }
        if let Some(approved_json) = input.approved_action_args_json {
            context_sections.push(format!(
                "[АРГУМЕНТЫ ОДОБРЕННОГО ДЕЙСТВИЯ (НЕИЗМЕНЯЕМО)]\n{approved_json}"
            ));
        }

        if !context_sections.is_empty() {
            messages.push(LlmMessage::system(context_sections.join("\n\n")));
        }

        // 3. История сообщений с сохранением ролей User / Assistant / Tool
        for entry in input.history {
            match entry {
                HistoryEntry::UserMessage { content, .. } => {
                    messages.push(LlmMessage::user(content));
                }
                HistoryEntry::AssistantMessage { content, .. } => {
                    messages.push(LlmMessage::assistant(content));
                }
                HistoryEntry::AtomicToolTurn {
                    assistant_tool_call_json,
                    tool_name,
                    tool_call_id,
                    tool_result_json,
                    ..
                } => {
                    messages.push(LlmMessage {
                        role: MessageRole::Assistant,
                        content: assistant_tool_call_json,
                        name: Some(tool_name.clone()),
                        tool_call_id: Some(tool_call_id.clone()),
                    });
                    messages.push(LlmMessage {
                        role: MessageRole::Tool,
                        content: tool_result_json,
                        name: Some(tool_name),
                        tool_call_id: Some(tool_call_id),
                    });
                }
            }
        }

        // 4. Точный исходный запрос пользователя
        messages.push(LlmMessage::user(input.current_user_query));

        let tools = if input.tool_schemas.is_empty() {
            None
        } else {
            Some(input.tool_schemas)
        };

        Ok(AssembledPrompt {
            messages,
            tools,
            max_tokens: budget.reserved_output_tokens,
            enable_thinking: budget.enable_thinking,
            trim_report: PromptTrimReport {
                dropped_memory_items,
                dropped_history_entries,
                dropped_secondary_evidence,
                dropped_primary_evidence,
                estimate_source,
                used_input_tokens: final_used_tokens,
                available_input_tokens: budget.available_input_tokens,
                reserved_output_tokens: budget.reserved_output_tokens,
            },
        })
    }
}

fn format_memory_item(item: &ContextItem) -> String {
    format!(
        "<memory page_id=\"{}\" revision=\"{}\" verification=\"{:?}\" freshness=\"{:?}\" reason=\"{:?}\">\n{}\n</memory>",
        item.page_id,
        item.revision,
        item.provenance.verification_state,
        item.freshness,
        item.reason_selected,
        item.fragment
    )
}

fn format_evidence_block(ev: &EvidenceBlock) -> String {
    let tier = if ev.is_primary { "primary" } else { "secondary" };
    format!(
        "<evidence id=\"{}\" tier=\"{}\" source=\"{}\" origin=\"{}\">\n{}\n</evidence>",
        ev.evidence_id, tier, ev.source_title, ev.url_or_origin, ev.snippet
    )
}

fn merge_estimate_source(
    a: TokenEstimateSource,
    b: TokenEstimateSource,
) -> TokenEstimateSource {
    use TokenEstimateSource::*;
    match (a, b) {
        (HeuristicWithSafetyMargin, _) | (_, HeuristicWithSafetyMargin) => {
            HeuristicWithSafetyMargin
        }
        (CachedBackendTokenize, _) | (_, CachedBackendTokenize) => CachedBackendTokenize,
        _ => ExactBackendTokenize,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::types::VerificationState;
    use crate::wiki::models::{FreshnessStatus, PageId, RevisionId};
    use crate::wiki::retriever::{ContextProvenance, SelectionReason};

    fn dummy_memory_item(text: &str, cost: u32) -> ContextItem {
        ContextItem {
            page_id: PageId::new_v7(),
            revision: RevisionId::new_v7(),
            fragment: text.to_string(),
            provenance: ContextProvenance {
                page_slug: "test".to_string(),
                page_title: "Test".to_string(),
                section_id: "sec1".to_string(),
                section_heading: "Heading".to_string(),
                claim_ids: vec![],
                source_ids: vec![],
                fragment_ids: vec![],
                verification_state: VerificationState::Supported,
                is_superseded: false,
                superseded_by: None,
                is_stale_summary: false,
            },
            freshness: FreshnessStatus::Current,
            reason_selected: SelectionReason::ExactTitleOrSlugMatch,
            token_cost: cost,
        }
    }

    #[test]
    fn trimming_follows_strict_order_and_preserves_invariants() {
        let budget = ResolvedOperationBudget {
            effective_total_limit: 500,
            reserved_output_tokens: 100,
            reserved_reasoning_tokens: 0,
            chat_template_overhead_tokens: 20,
            tool_schemas_tokens: 0,
            enable_thinking: false,
            available_input_tokens: 300,
        };

        let input = PromptBuildInput {
            system_rules: "СТРОГИЙ ЗАПРЕТ: не удалять файлы без подтверждения.".to_string(),
            tool_schemas: vec![],
            dynamic_state: Some("Канал: CLI".to_string()),
            retrieved_memory: vec![
                dummy_memory_item("Высокорелевантный фрагмент 1", 80),
                dummy_memory_item("Низкорелевантный фрагмент 2", 120),
            ],
            history: vec![
                HistoryEntry::UserMessage {
                    content: "Старый вопрос 1".to_string(),
                    token_cost: 90,
                },
                HistoryEntry::AtomicToolTurn {
                    assistant_tool_call_json: r#"{"tool":"echo","args":{"x":1}}"#.to_string(),
                    tool_name: "echo".to_string(),
                    tool_call_id: "call_1".to_string(),
                    tool_result_json: r#"{"ok":true}"#.to_string(),
                    combined_token_cost: 60,
                },
            ],
            evidence: vec![
                EvidenceBlock {
                    evidence_id: "ev1".to_string(),
                    source_title: "Primary Doc".to_string(),
                    url_or_origin: "local://doc1".to_string(),
                    snippet: "Первичное доказательство".to_string(),
                    is_primary: true,
                    token_cost: 50,
                },
                EvidenceBlock {
                    evidence_id: "ev2".to_string(),
                    source_title: "Secondary Doc".to_string(),
                    url_or_origin: "local://doc2".to_string(),
                    snippet: "Второстепенное доказательство".to_string(),
                    is_primary: false,
                    token_cost: 70,
                },
            ],
            approved_action_args_json: Some(r#"{"operation_id":"op-123","target":"safe"}"#.to_string()),
            current_user_query: "Точный вопрос пользователя: какие настройки?".to_string(),
        };

        // Неприкосновенные: system(30) + dyn(10) + approved(20) + query(20) = 80 токенов.
        // Доступно для mem+hist+ev = 220 токенов.
        // Изначально mem(200) + hist(150) + ev(120) = 470 токенов (переполнение).
        let assembled = PromptBuilder::assemble_with_precomputed_costs(
            input,
            &budget,
            30,
            10,
            20,
            20,
            TokenEstimateSource::HeuristicWithSafetyMargin,
        )
        .expect("prompt should assemble within budget");

        assert!(assembled.trim_report.used_input_tokens <= 300);
        // Память сокращалась первой, затем старый шаг истории, но AtomicToolTurn остался целым (2 сообщения: Assistant + Tool)
        assert_eq!(assembled.trim_report.dropped_memory_items, 2);
        assert_eq!(assembled.trim_report.dropped_history_entries, 1);

        // Проверяем, что системные запреты, точный запрос, одобренные аргументы и неделимая пара Tool остались нетронутыми
        assert_eq!(
            assembled.messages.first().unwrap().content,
            "СТРОГИЙ ЗАПРЕТ: не удалять файлы без подтверждения."
        );
        assert_eq!(
            assembled.messages.last().unwrap().content,
            "Точный вопрос пользователя: какие настройки?"
        );
        assert!(assembled
            .messages
            .iter()
            .any(|m| m.content.contains(r#"{"operation_id":"op-123","target":"safe"}"#)));

        let tool_msgs: Vec<_> = assembled
            .messages
            .iter()
            .filter(|m| m.tool_call_id.as_deref() == Some("call_1"))
            .collect();
        assert_eq!(tool_msgs.len(), 2, "AtomicToolTurn must never be split in the middle");
    }
}