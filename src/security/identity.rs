// src/security/identity.rs
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::core::request::{Channel, SessionId, UserId};
use crate::security::policy::{Capability, PolicyError};

/// Источник происхождения контекста безопасности (Ядро §8, инварианты N1/N2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustSource {
    /// Запрос напрямую от аутентифицированного владельца через доверенный адаптер.
    OwnerAuthenticated,
    /// Локальная внутренняя задача планировщика (с ограниченным профилем прав).
    LocalProcess,
    /// Недоверенный внешний контент (веб-страница, документ, сниппет).
    UntrustedExternalContent,
    /// Текстовая инструкция навыка или вывод LLM (инвариант N1: LLM не является источником прав).
    SkillInstruction,
}

impl TrustSource {
    pub fn is_trusted_principal(self) -> bool {
        matches!(
            self,
            TrustSource::OwnerAuthenticated | TrustSource::LocalProcess
        )
    }
}

/// Идентификационный контекст выполнения запроса и проверки прав (п. 9 `1.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityContext {
    pub user: UserId,
    pub channel: Channel,
    pub session: Option<SessionId>,
    pub trust_source: TrustSource,
    pub granted_capabilities: BTreeSet<Capability>,
}

impl IdentityContext {
    /// Контекст по умолчанию для этапа 1: только чтение локального состояния и Wiki (deny-by-default для мутаций и сети).
    pub fn owner_read_only(user: UserId, channel: Channel, session: Option<SessionId>) -> Self {
        let mut granted = BTreeSet::new();
        granted.insert(Capability::ReadLocalState);
        granted.insert(Capability::ReadWiki);
        Self {
            user,
            channel,
            session,
            trust_source: TrustSource::OwnerAuthenticated,
            granted_capabilities: granted,
        }
    }

    /// Контекст без каких-либо разрешений (полный deny-by-default).
    pub fn empty(
        user: UserId,
        channel: Channel,
        session: Option<SessionId>,
        trust_source: TrustSource,
    ) -> Self {
        Self {
            user,
            channel,
            session,
            trust_source,
            granted_capabilities: BTreeSet::new(),
        }
    }

    /// Явное создание контекста с набором прав. Если `trust_source` недоверенный — права принудительно очищаются (N1/N2).
    pub fn with_capabilities(
        user: UserId,
        channel: Channel,
        session: Option<SessionId>,
        trust_source: TrustSource,
        granted: impl IntoIterator<Item = Capability>,
    ) -> Self {
        let granted_capabilities = if trust_source.is_trusted_principal() {
            granted.into_iter().collect()
        } else {
            BTreeSet::new()
        };
        Self {
            user,
            channel,
            session,
            trust_source,
            granted_capabilities,
        }
    }

    pub fn has_capability(&self, cap: &Capability) -> bool {
        self.trust_source.is_trusted_principal() && self.granted_capabilities.contains(cap)
    }

    /// Попытка изменить набор capabilities из внешнего/недоверенного источника всегда отклоняется (п. 9 `1.md`, N1/N2).
    pub fn try_grant_from_source(
        &mut self,
        caller_source: TrustSource,
        cap: Capability,
    ) -> Result<(), PolicyError> {
        if !caller_source.is_trusted_principal() {
            return Err(PolicyError::UntrustedPolicyModification {
                trust_source: caller_source,
            });
        }
        if !self.trust_source.is_trusted_principal() {
            return Err(PolicyError::UntrustedPolicyModification {
                trust_source: self.trust_source,
            });
        }
        self.granted_capabilities.insert(cap);
        Ok(())
    }
}