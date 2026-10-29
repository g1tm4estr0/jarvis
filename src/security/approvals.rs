// src/security/approvals.rs
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::core::request::{OperationId, UserId, VoiceSessionId};
use crate::error::CoreError;
use crate::security::identity::IdentityContext;
use crate::security::policy::{Capability, PolicyDecision, SecurityPolicy};
use crate::skills::types::{ApprovalRequirement, ResolvedTarget, SideEffectClass};

/// Решение владельца по запросу подтверждения (Ядро §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ApprovalVote {
    Approve,
    Reject,
}

/// Каноническая структура подтверждения из Ядра §6 (полная подсистема подтверждений — этап 5B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    pub operation: OperationId,
    pub user: UserId,
    pub vote: ApprovalVote,
    pub nonce: Uuid,
    #[serde(with = "crate::core::request::jiff_timestamp_serde")]
    pub decided_at: jiff::Timestamp,
}

impl ApprovalDecision {
    pub fn new(
        operation: OperationId,
        user: UserId,
        vote: ApprovalVote,
        nonce: Uuid,
        decided_at: jiff::Timestamp,
    ) -> Self {
        Self {
            operation,
            user,
            vote,
            nonce,
            decided_at,
        }
    }
}

/// Источник поступления решения о подтверждении (Уточнения окружения `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalChannelSource {
    /// Кнопка подтверждения в Web UI или Overlay.
    WebOrOverlayButton,
    /// Inline-кнопка (callback) в Telegram от владельца.
    TelegramCallback,
    /// Голосовое подтверждение («Джарвис, подтверждаю») в рамках активной голосовой сессии.
    VoiceConfirmation { voice_session: VoiceSessionId },
}

/// Реальные параметры операции, которые видит владелец в карточке подтверждения (п. 5 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)]
pub struct ApprovalPreview {
    pub recipient: Option<String>,
    pub target_path: Option<String>,
    pub diff_preview: Option<String>,
    pub scheduled_time: Option<String>,
    pub timezone: Option<String>,
    pub effect_summary: String,
}

impl ApprovalPreview {
    pub fn format_human_summary(&self, tool_id: &str, tool_version: &str) -> String {
        let mut parts = vec![format!("tool={tool_id}@{tool_version}")];
        if let Some(r) = &self.recipient {
            parts.push(format!("recipient={r}"));
        }
        if let Some(p) = &self.target_path {
            parts.push(format!("path={p}"));
        }
        if let Some(d) = &self.diff_preview {
            parts.push(format!("diff={d}"));
        }
        if let Some(t) = &self.scheduled_time {
            parts.push(format!("time={t}"));
        }
        if let Some(tz) = &self.timezone {
            parts.push(format!("tz={tz}"));
        }
        parts.push(format!("effect={}", self.effect_summary));
        parts.join(" | ")
    }
}

/// Полный неизменяемый слепок операции, привязанный к одноразовому `nonce` и `exact_operation_hash` (п. 5 `5.md`, N10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPayload {
    pub user_id: UserId,
    pub operation_id: OperationId,
    pub tool_id: String,
    pub tool_version: String,
    pub capability: Capability,
    pub side_effect_class: SideEffectClass,
    pub approval_requirement: ApprovalRequirement,
    pub is_reversible_low_risk: bool,
    pub resolved_targets: Vec<ResolvedTarget>,
    pub canonical_args_json: String,
    pub canonical_args_hash: String,
    pub expected_resource_revision: Option<String>,
    pub content_attachment_hashes: BTreeMap<String, String>,
    pub preview: ApprovalPreview,
    pub originating_voice_session: Option<VoiceSessionId>,
    #[serde(with = "crate::core::request::jiff_timestamp_serde")]
    pub expires_at: jiff::Timestamp,
    pub nonce: Uuid,
    pub exact_operation_hash: String,
}

impl ApprovalPayload {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        user_id: UserId,
        operation_id: OperationId,
        tool_id: String,
        tool_version: String,
        capability: Capability,
        side_effect_class: SideEffectClass,
        approval_requirement: ApprovalRequirement,
        is_reversible_low_risk: bool,
        resolved_targets: Vec<ResolvedTarget>,
        raw_or_validated_args: &Value,
        expected_resource_revision: Option<String>,
        content_attachment_hashes: BTreeMap<String, String>,
        preview: ApprovalPreview,
        originating_voice_session: Option<VoiceSessionId>,
        expires_at: jiff::Timestamp,
        nonce: Uuid,
    ) -> Self {
        let canonical_args_json = canonicalize_json_value(raw_or_validated_args);
        let canonical_args_hash = sha256_hex(canonical_args_json.as_bytes());
        let mut payload = Self {
            user_id,
            operation_id,
            tool_id,
            tool_version,
            capability,
            side_effect_class,
            approval_requirement,
            is_reversible_low_risk,
            resolved_targets,
            canonical_args_json,
            canonical_args_hash,
            expected_resource_revision,
            content_attachment_hashes,
            preview,
            originating_voice_session,
            expires_at,
            nonce,
            exact_operation_hash: String::new(),
        };
        payload.exact_operation_hash = payload.compute_exact_operation_hash();
        payload
    }

    /// Проверяет, допустимо ли голосовое подтверждение для данной операции (Уточнения окружения `5.md`):
    /// Удаление (`DeleteWiki`), исполнение (`ExecuteMutatingSkill`), внешняя отправка (`NotifyExternal` /
    /// `ExternalCommunication`) и любые `AlwaysHighImpact` операции подтверждаются ТОЛЬКО кнопкой или callback.
    pub fn allows_voice_confirmation(&self) -> bool {
        if !self.is_reversible_low_risk {
            return false;
        }
        if matches!(
            self.approval_requirement,
            ApprovalRequirement::AlwaysHighImpact
        ) {
            return false;
        }
        if matches!(
            self.capability,
            Capability::DeleteWiki
                | Capability::ExecuteMutatingSkill
                | Capability::NotifyExternal
        ) {
            return false;
        }
        if matches!(
            self.side_effect_class,
            SideEffectClass::ExternalCommunication
        ) {
            return false;
        }
        self.originating_voice_session.is_some()
    }

    /// Детерминированный SHA-256 от всех значимых полей операции (п. 5 `5.md`, инвариант N10).
    pub fn compute_exact_operation_hash(&self) -> String {
        let canonical_envelope = serde_json::json!({
            "user_id": self.user_id.to_string(),
            "operation_id": self.operation_id.to_string(),
            "tool_id": self.tool_id,
            "tool_version": self.tool_version,
            "capability": format!("{:?}", self.capability),
            "resolved_targets": self.resolved_targets,
            "canonical_args_hash": self.canonical_args_hash,
            "expected_resource_revision": self.expected_resource_revision,
            "content_attachment_hashes": self.content_attachment_hashes,
            "recipient": self.preview.recipient,
            "target_path": self.preview.target_path,
            "diff_preview": self.preview.diff_preview,
            "scheduled_time": self.preview.scheduled_time,
            "timezone": self.preview.timezone,
            "effect_summary": self.preview.effect_summary,
        });
        let canonical_str = canonicalize_json_value(&canonical_envelope);
        sha256_hex(canonical_str.as_bytes())
    }
}

/// Актуальное состояние ресурса и аргументов непосредственно перед запуском после получения `Approve` (п. 5 `5.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostApprovalCheckInput {
    pub current_targets: Vec<ResolvedTarget>,
    pub current_validated_args: Value,
    pub current_resource_revision: Option<String>,
    pub current_content_hashes: BTreeMap<String, String>,
    pub current_preview: ApprovalPreview,
}

struct PendingApprovalSlot {
    payload: ApprovalPayload,
    tx: Option<oneshot::Sender<ApprovalDecision>>,
}

struct ApprovalManagerInner {
    pending_by_op: HashMap<OperationId, PendingApprovalSlot>,
    consumed_nonces: HashSet<Uuid>,
    decided_operations: HashSet<OperationId>,
}

/// Менеджер точных одноразовых подтверждений владельца (п. 5 `5.md`, инвариант N10).
#[derive(Clone)]
pub struct ApprovalManager {
    inner: Arc<StdMutex<ApprovalManagerInner>>,
    default_ttl: Duration,
    voice_ttl: Duration,
}

impl Default for ApprovalManager {
    fn default() -> Self {
        Self::new(Duration::from_secs(300), Duration::from_secs(45))
    }
}

impl ApprovalManager {
    pub fn new(default_ttl: Duration, voice_ttl: Duration) -> Self {
        Self {
            inner: Arc::new(StdMutex::new(ApprovalManagerInner {
                pending_by_op: HashMap::new(),
                consumed_nonces: HashSet::new(),
                decided_operations: HashSet::new(),
            })),
            default_ttl,
            voice_ttl,
        }
    }

    pub fn default_ttl(&self) -> Duration {
        self.default_ttl
    }

    pub fn voice_ttl(&self) -> Duration {
        self.voice_ttl
    }

    /// Регистрирует ожидающее подтверждение и возвращает канал ожидания решения владельца.
    pub fn register_pending(
        &self,
        payload: ApprovalPayload,
    ) -> oneshot::Receiver<ApprovalDecision> {
        let (tx, rx) = oneshot::channel();
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pending_by_op.insert(
            payload.operation_id,
            PendingApprovalSlot {
                payload,
                tx: Some(tx),
            },
        );
        rx
    }

    pub fn get_pending_payload(&self, operation_id: OperationId) -> Option<ApprovalPayload> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .pending_by_op
            .get(&operation_id)
            .map(|s| s.payload.clone())
    }

    pub fn remove_pending(&self, operation_id: OperationId) -> Option<ApprovalPayload> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pending_by_op.remove(&operation_id).map(|s| s.payload)
    }

    /// Принимает решение владельца с проверкой одноразового `nonce`, `user_id`, `expires_at`
    /// и допустимости канала подтверждения (голос vs кнопка/callback).
    pub fn decide_with_source(
        &self,
        decision: ApprovalDecision,
        source: ApprovalChannelSource,
    ) -> Result<ApprovalPayload, CoreError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if guard.consumed_nonces.contains(&decision.nonce)
            || guard.decided_operations.contains(&decision.operation)
        {
            return Err(CoreError::ResourceRejected(format!(
                "approval replay rejected: operation {} or nonce {} was already used",
                decision.operation, decision.nonce
            )));
        }

        let slot = guard.pending_by_op.get(&decision.operation).ok_or_else(|| {
            CoreError::ResourceRejected(format!(
                "pending approval not found for operation {}",
                decision.operation
            ))
        })?;

        if slot.payload.user_id != decision.user {
            return Err(CoreError::ResourceRejected(format!(
                "approval user mismatch for operation {}: expected {}, got {}",
                decision.operation, slot.payload.user_id, decision.user
            )));
        }

        if slot.payload.nonce != decision.nonce {
            return Err(CoreError::ResourceRejected(format!(
                "approval nonce mismatch for operation {}",
                decision.operation
            )));
        }

        if decision.decided_at > slot.payload.expires_at {
            let expired_payload = guard
                .pending_by_op
                .remove(&decision.operation)
                .expect("checked above")
                .payload;
            guard.consumed_nonces.insert(decision.nonce);
            guard.decided_operations.insert(decision.operation);
            return Err(CoreError::ResourceRejected(format!(
                "approval expired for operation {} (expired_at={})",
                expired_payload.operation_id, expired_payload.expires_at
            )));
        }

        // Проверка канала подтверждения (Уточнения окружения `5.md`):
        // голосовое подтверждение запрещено для high-impact / удаления / внешних отправок / чужой голосовой сессии.
        if let ApprovalChannelSource::VoiceConfirmation { voice_session } = &source {
            if !slot.payload.allows_voice_confirmation() {
                return Err(CoreError::ResourceRejected(format!(
                    "voice confirmation is forbidden for high-impact or non-reversible skill '{}'; use Web/Overlay button or Telegram callback",
                    slot.payload.tool_id
                )));
            }
            if slot.payload.originating_voice_session != Some(*voice_session) {
                return Err(CoreError::ResourceRejected(
                    "voice confirmation must come from the exact same VoiceSessionId where the operation was announced".to_string(),
                ));
            }
        }

        let mut removed = guard
            .pending_by_op
            .remove(&decision.operation)
            .expect("checked above");
        guard.consumed_nonces.insert(decision.nonce);
        guard.decided_operations.insert(decision.operation);

        let payload = removed.payload.clone();
        if let Some(tx) = removed.tx.take() {
            let _ = tx.send(decision);
        }
        Ok(payload)
    }

    /// Канонический вход для `CoreHandle::decide_approval` (по умолчанию считает источник доверенной кнопкой/callback).
    pub fn decide(&self, decision: ApprovalDecision) -> Result<ApprovalPayload, CoreError> {
        self.decide_with_source(decision, ApprovalChannelSource::WebOrOverlayButton)
    }

    /// Повторная проверка допустимости, точных целей, аргументов, хешей контента/diff,
    /// ревизии ресурса и текущей `SecurityPolicy` ПОСЛЕ получения `Approve` (п. 5 `5.md`, инвариант N10).
    pub fn verify_post_approval_integrity(
        &self,
        approved: &ApprovalPayload,
        current: &PostApprovalCheckInput,
        identity: &IdentityContext,
        policy: &SecurityPolicy,
    ) -> Result<(), CoreError> {
        let now = jiff::Timestamp::now();
        if now > approved.expires_at {
            return Err(CoreError::ResourceRejected(format!(
                "approved operation {} expired before execution could start",
                approved.operation_id
            )));
        }

        // Подтверждение разрешает попытку, но НЕ отменяет текущую security policy (п. 5 `5.md`).
        let current_canonical_args = canonicalize_json_value(&current.current_validated_args);
        let current_args_hash = sha256_hex(current_canonical_args.as_bytes());
        let policy_decision = policy.evaluate(
            identity,
            approved.capability,
            &approved.preview.effect_summary,
            &current_canonical_args,
            &approved.preview.effect_summary,
        );
        if let PolicyDecision::Denied(denied) = policy_decision {
            return Err(CoreError::ResourceRejected(format!(
                "security policy denied operation {} after approval: {}",
                approved.operation_id, denied.reason
            )));
        }

        if approved.resolved_targets != current.current_targets {
            return Err(CoreError::ResourceRejected(format!(
                "post-approval integrity failed for {}: resolved targets changed (requires new approval)",
                approved.operation_id
            )));
        }

        if approved.canonical_args_hash != current_args_hash
            || approved.canonical_args_json != current_canonical_args
        {
            return Err(CoreError::ResourceRejected(format!(
                "post-approval integrity failed for {}: canonical arguments changed (requires new approval)",
                approved.operation_id
            )));
        }

        if approved.expected_resource_revision != current.current_resource_revision {
            return Err(CoreError::ResourceRejected(format!(
                "post-approval integrity failed for {}: resource revision changed from {:?} to {:?} (requires new approval)",
                approved.operation_id,
                approved.expected_resource_revision,
                current.current_resource_revision
            )));
        }

        if approved.content_attachment_hashes != current.current_content_hashes {
            return Err(CoreError::ResourceRejected(format!(
                "post-approval integrity failed for {}: content or attachment hashes changed (requires new approval)",
                approved.operation_id
            )));
        }

        if approved.preview != current.current_preview {
            return Err(CoreError::ResourceRejected(format!(
                "post-approval integrity failed for {}: user-visible preview/diff/recipient changed (requires new approval)",
                approved.operation_id
            )));
        }

        Ok(())
    }
}

/// Приводит `serde_json::Value` к детерминированной канонической JSON-строке
/// с рекурсивной лексикографической сортировкой ключей объектов.
pub fn canonicalize_json_value(value: &Value) -> String {
    let sorted = sort_json_keys(value);
    serde_json::to_string(&sorted).unwrap_or_else(|_| "null".to_string())
}

/// Приводит сырую JSON-строку к каноническому виду; если строка не является валидным JSON,
/// возвращает обрезанную по краям исходную строку.
pub fn canonicalize_json_str(raw_json: &str) -> String {
    match serde_json::from_str::<Value>(raw_json) {
        Ok(val) => canonicalize_json_value(&val),
        Err(_) => raw_json.trim().to_string(),
    }
}

fn sort_json_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut btree: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                btree.insert(k.clone(), sort_json_keys(v));
            }
            let mut out = Map::with_capacity(btree.len());
            for (k, v) in btree {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_json_keys).collect()),
        other => other.clone(),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}