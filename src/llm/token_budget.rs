// src/llm/token_budget.rs
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::core::request::Channel;
use crate::error::LlmError;
use crate::llm::client::LlamaHttpClient;

/// Источник подсчёта токенов (`3.md` п. 6:
/// «Используй tokenizer выбранной модели/backend. При оценочном подсчёте — safety margin и явная маркировка»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenEstimateSource {
    /// Точный ответ `POST /tokenize` от `llama-server`.
    ExactBackendTokenize,
    /// Точное значение из локального кэша по SHA-256 текста (полученное ранее от `/tokenize`).
    CachedBackendTokenize,
    /// Детерминированная эвристика с прибавленным запасом `safety_margin_pct`.
    HeuristicWithSafetyMargin,
}

/// Результат подсчёта токенов для фрагмента или сообщения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCountResult {
    pub tokens: u32,
    pub source: TokenEstimateSource,
}

/// Конфигурация бюджетов токенов операции (Уточнения окружения Этапа 3 и §8 Ядра).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationBudgetConfig {
    /// Общий пул токенов операции (по умолчанию 8192).
    pub total_pool_tokens: u32,
    /// Снижение бюджета, если `doctor` / мониторинг обнаружил внешний активный клиент на сервере.
    pub external_client_penalty_tokens: u32,
    /// Резерв `output` по умолчанию для обычного ответа (по спецификации Этапа 3 — 1024).
    pub default_text_output_reserve: u32,
    /// Резерв `output` для короткого голосового ответа (по спецификации Этапа 3 — 256).
    pub voice_short_output_reserve: u32,
    /// Резерв на `reasoning` для текстовых запросов, когда `thinking` включён.
    pub default_reasoning_reserve: u32,
    /// Запас токенов на обвязку chat template (`<|im_start|>`, роли, EOS).
    pub chat_template_overhead_tokens: u32,
    /// Надбавка безопасности (в процентах) при оценочном подсчёте без `/tokenize` (например, 20%).
    pub heuristic_safety_margin_pct: u32,
    /// Ёмкость кэша подсчёта токенов по SHA-256 фрагмента.
    pub cache_max_entries: usize,
    /// Тайм-аут запроса `POST /tokenize` (мс).
    pub tokenize_timeout_ms: u64,
}

impl Default for OperationBudgetConfig {
    fn default() -> Self {
        Self {
            total_pool_tokens: 8192,
            external_client_penalty_tokens: 2048,
            default_text_output_reserve: 1024,
            voice_short_output_reserve: 256,
            default_reasoning_reserve: 512,
            chat_template_overhead_tokens: 64,
            heuristic_safety_margin_pct: 20,
            cache_max_entries: 2048,
            tokenize_timeout_ms: 1500,
        }
    }
}

/// Рассчитанный бюджет конкретной LLM-операции до добавления памяти (`3.md` п. 6:
/// «Резервируй output до добавления памяти»).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedOperationBudget {
    pub effective_total_limit: u32,
    pub reserved_output_tokens: u32,
    pub reserved_reasoning_tokens: u32,
    pub chat_template_overhead_tokens: u32,
    pub tool_schemas_tokens: u32,
    pub enable_thinking: bool,
    /// Точное число токенов, доступное для всех входных сообщений (system + state + memory + history + evidence + query).
    pub available_input_tokens: u32,
}

struct TokenCacheState {
    order: VecDeque<[u8; 32]>,
    map: HashMap<[u8; 32], u32>,
}

/// Менеджер подсчёта токенов и бюджетов с кэшем по SHA-256 фрагмента.
#[derive(Clone)]
pub struct TokenBudgetManager {
    config: OperationBudgetConfig,
    client: Option<LlamaHttpClient>,
    cache: Arc<Mutex<TokenCacheState>>,
}

impl TokenBudgetManager {
    pub fn new(config: OperationBudgetConfig, client: Option<LlamaHttpClient>) -> Self {
        let cap = config.cache_max_entries.max(16);
        Self {
            config,
            client,
            cache: Arc::new(Mutex::new(TokenCacheState {
                order: VecDeque::with_capacity(cap),
                map: HashMap::with_capacity(cap),
            })),
        }
    }

    pub fn config(&self) -> &OperationBudgetConfig {
        &self.config
    }

    /// Рассчитывает бюджет операции с учётом канала (`Voice` vs остальные),
    /// наличия внешнего клиента и размера схем инструментов (`tool_schemas_tokens`).
    /// Для `Channel::Voice` по умолчанию резервирует 256 токенов на output и выключает `thinking` (`enable_thinking = false`).
    pub fn resolve_budget(
        &self,
        channel: Channel,
        external_client_active: bool,
        tool_schemas_tokens: u32,
        override_enable_thinking: Option<bool>,
    ) -> ResolvedOperationBudget {
        let penalty = if external_client_active {
            self.config.external_client_penalty_tokens
        } else {
            0
        };
        let effective_total = self.config.total_pool_tokens.saturating_sub(penalty).max(1024);

        let is_voice = matches!(channel, Channel::Voice);
        let enable_thinking = override_enable_thinking.unwrap_or(!is_voice);

        let reserved_output = if is_voice {
            self.config.voice_short_output_reserve
        } else {
            self.config.default_text_output_reserve
        };

        let reserved_reasoning = if enable_thinking {
            self.config.default_reasoning_reserve
        } else {
            0
        };

        let fixed_deductions = reserved_output
            .saturating_add(reserved_reasoning)
            .saturating_add(self.config.chat_template_overhead_tokens)
            .saturating_add(tool_schemas_tokens);

        let available_input = effective_total.saturating_sub(fixed_deductions);

        ResolvedOperationBudget {
            effective_total_limit: effective_total,
            reserved_output_tokens: reserved_output,
            reserved_reasoning_tokens: reserved_reasoning,
            chat_template_overhead_tokens: self.config.chat_template_overhead_tokens,
            tool_schemas_tokens,
            enable_thinking,
            available_input_tokens: available_input,
        }
    }

    /// Подсчитывает токены текста через `POST /tokenize` у `llama-server` с кэшированием по SHA-256.
    /// Если `client` не задан или сервер вернул ошибку/тайм-аут, прозрачно переключается на
    /// оценочный подсчёт с safety margin и явной маркировкой `HeuristicWithSafetyMargin`.
    pub async fn count_tokens_or_heuristic(&self, text: &str) -> TokenCountResult {
        if text.is_empty() {
            return TokenCountResult {
                tokens: 0,
                source: TokenEstimateSource::ExactBackendTokenize,
            };
        }

        let digest = sha256_digest(text);
        if let Some(cached) = self.get_cached(&digest) {
            return TokenCountResult {
                tokens: cached,
                source: TokenEstimateSource::CachedBackendTokenize,
            };
        }

        if let Some(client) = &self.client {
            if let Ok(exact_count) = self.call_backend_tokenize(client, text).await {
                self.insert_cached(digest, exact_count);
                return TokenCountResult {
                    tokens: exact_count,
                    source: TokenEstimateSource::ExactBackendTokenize,
                };
            }
        }

        self.estimate_tokens_heuristic(text)
    }

    /// Строгий вызов `POST /tokenize` у `llama-server` (возвращает ошибку при недоступности).
    pub async fn count_tokens_strict(&self, text: &str) -> Result<TokenCountResult, LlmError> {
        if text.is_empty() {
            return Ok(TokenCountResult {
                tokens: 0,
                source: TokenEstimateSource::ExactBackendTokenize,
            });
        }

        let digest = sha256_digest(text);
        if let Some(cached) = self.get_cached(&digest) {
            return Ok(TokenCountResult {
                tokens: cached,
                source: TokenEstimateSource::CachedBackendTokenize,
            });
        }

        let client = self.client.as_ref().ok_or_else(|| {
            LlmError::BackendUnavailable("no LlamaHttpClient configured for /tokenize".to_string())
        })?;

        let exact = self.call_backend_tokenize(client, text).await?;
        self.insert_cached(digest, exact);
        Ok(TokenCountResult {
            tokens: exact,
            source: TokenEstimateSource::ExactBackendTokenize,
        })
    }

    /// Детерминированный оценочный подсчёт токенов для смешанного русско-английского текста и JSON
    /// с применением `heuristic_safety_margin_pct` и явной маркировкой `HeuristicWithSafetyMargin`.
    pub fn estimate_tokens_heuristic(&self, text: &str) -> TokenCountResult {
        if text.is_empty() {
            return TokenCountResult {
                tokens: 0,
                source: TokenEstimateSource::HeuristicWithSafetyMargin,
            };
        }

        // Для BPE-токенизатора Qwen3.5:
        // - кириллица в среднем ~1.8–2.2 символа на токен;
        // - ASCII/код/JSON в среднем ~3.2–3.8 символа на токен;
        // - пунктуация и скобки JSON часто выделяются в отдельные токены.
        let mut cyrillic_chars = 0u32;
        let mut ascii_alnum = 0u32;
        let mut punct_and_other = 0u32;

        for ch in text.chars() {
            if ('\u{0400}'..='\u{04FF}').contains(&ch) {
                cyrillic_chars += 1;
            } else if ch.is_ascii_alphanumeric() {
                ascii_alnum += 1;
            } else if !ch.is_whitespace() {
                punct_and_other += 1;
            }
        }

        let base_estimate = (cyrillic_chars.saturating_add(1) / 2)
            .saturating_add(ascii_alnum.saturating_add(2) / 3)
            .saturating_add(punct_and_other.saturating_add(1) / 2)
            .max(1);

        let margin_pct = self.config.heuristic_safety_margin_pct;
        let with_margin = base_estimate
            .saturating_mul(100 + margin_pct)
            .saturating_add(99)
            / 100;

        TokenCountResult {
            tokens: with_margin.max(1),
            source: TokenEstimateSource::HeuristicWithSafetyMargin,
        }
    }

    pub fn cache_len(&self) -> usize {
        self.cache.lock().map(|g| g.map.len()).unwrap_or(0)
    }

    async fn call_backend_tokenize(
        &self,
        client: &LlamaHttpClient,
        text: &str,
    ) -> Result<u32, LlmError> {
        let url = client.endpoint_url("/tokenize");
        let payload = json!({
            "content": text,
            "add_special": false,
            "with_pieces": false
        });

        let resp = client
            .http()
            .post(&url)
            .timeout(Duration::from_millis(self.config.tokenize_timeout_ms))
            .json(&payload)
            .send()
            .await
            .map_err(|e| LlmError::Transport(format!("/tokenize request failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(LlmError::Protocol(format!(
                "/tokenize returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let val: Value = resp
            .json()
            .await
            .map_err(|e| LlmError::Protocol(format!("invalid JSON from /tokenize: {e}")))?;

        if let Some(arr) = val.get("tokens").and_then(Value::as_array) {
            return Ok(arr.len() as u32);
        }
        if let Some(count) = val.get("count").and_then(Value::as_u64) {
            return Ok(count as u32);
        }

        Err(LlmError::Protocol(
            "/tokenize response did not contain 'tokens' array".to_string(),
        ))
    }

    fn get_cached(&self, digest: &[u8; 32]) -> Option<u32> {
        let guard = self.cache.lock().ok()?;
        guard.map.get(digest).copied()
    }

    fn insert_cached(&self, digest: [u8; 32], tokens: u32) {
        let max_entries = self.config.cache_max_entries.max(16);
        if let Ok(mut guard) = self.cache.lock() {
            if guard.map.contains_key(&digest) {
                guard.map.insert(digest, tokens);
                return;
            }
            while guard.map.len() >= max_entries {
                if let Some(oldest) = guard.order.pop_front() {
                    guard.map.remove(&oldest);
                } else {
                    break;
                }
            }
            guard.order.push_back(digest);
            guard.map.insert(digest, tokens);
        }
    }
}

fn sha256_digest(text: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_channel_reserves_256_output_and_disables_thinking_by_default() {
        let mgr = TokenBudgetManager::new(OperationBudgetConfig::default(), None);
        let voice_budget = mgr.resolve_budget(Channel::Voice, false, 100, None);
        assert_eq!(voice_budget.effective_total_limit, 8192);
        assert_eq!(voice_budget.reserved_output_tokens, 256);
        assert_eq!(voice_budget.reserved_reasoning_tokens, 0);
        assert!(!voice_budget.enable_thinking);

        let text_budget = mgr.resolve_budget(Channel::Cli, false, 100, None);
        assert_eq!(text_budget.reserved_output_tokens, 1024);
        assert!(text_budget.enable_thinking);
        assert!(text_budget.reserved_reasoning_tokens > 0);
    }

    #[test]
    fn external_client_reduces_budget_and_heuristic_marks_source() {
        let mgr = TokenBudgetManager::new(OperationBudgetConfig::default(), None);
        let normal = mgr.resolve_budget(Channel::Cli, false, 0, Some(false));
        let with_ext = mgr.resolve_budget(Channel::Cli, true, 0, Some(false));
        assert!(with_ext.available_input_tokens < normal.available_input_tokens);

        let est = mgr.estimate_tokens_heuristic("Проверка оценочного подсчёта токенов с запасом");
        assert_eq!(est.source, TokenEstimateSource::HeuristicWithSafetyMargin);
        assert!(est.tokens > 5);
    }
}