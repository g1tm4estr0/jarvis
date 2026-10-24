// src/core/entity_lock.rs
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex as StdMutex};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;

use crate::error::{CoreError, StorageError};
use crate::storage::db::StorageDb;

/// Уникальный ключ сериализуемой сущности (namespace + стабильный идентификатор).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EntityKey {
    pub namespace: String,
    pub entity_id: String,
}

impl EntityKey {
    pub fn new(namespace: impl Into<String>, entity_id: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            entity_id: entity_id.into(),
        }
    }
}

struct EntitySlot {
    gate: Arc<AsyncMutex<u64>>,
}

/// Guard одиночной внутрипроцессной блокировки сущности.
///
/// Инвариант п. 8 `1.md`: НЕ удерживать `EntityLockGuard` во время ожидания подтверждения
/// пользователя (`AwaitingApproval`). Для подготовки запроса подтверждения используйте
/// `snapshot_for_approval(self)`, который возвращает ожидаемую версию и немедленно освобождает lock.
pub struct EntityLockGuard {
    key: EntityKey,
    guard: OwnedMutexGuard<u64>,
}

impl EntityLockGuard {
    pub fn key(&self) -> &EntityKey {
        &self.key
    }

    pub fn current_revision(&self) -> u64 {
        *self.guard
    }

    /// Проверяет, что текущая внутрипроцессная ревизия совпадает с `expected`.
    pub fn verify_expected(&self, expected: u64) -> Result<(), CoreError> {
        let actual = *self.guard;
        if actual != expected {
            return Err(CoreError::Storage(format!(
                "entity version conflict for {}:{}: expected revision {}, actual {}",
                self.key.namespace, self.key.entity_id, expected, actual
            )));
        }
        Ok(())
    }

    /// Синхронизирует внутрипроцессную ревизию с фактической версией из БД и проверяет `expected_revision`.
    pub fn sync_and_verify_db_revision(
        &mut self,
        db_revision: u64,
        expected_revision: Option<u64>,
    ) -> Result<u64, CoreError> {
        if *self.guard < db_revision {
            *self.guard = db_revision;
        }
        let effective = *self.guard;
        if let Some(exp) = expected_revision {
            if effective != exp || db_revision != exp {
                return Err(CoreError::Storage(format!(
                    "entity DB version conflict for {}:{}: expected revision {}, in-memory {}, db {}",
                    self.key.namespace, self.key.entity_id, exp, effective, db_revision
                )));
            }
        }
        Ok(effective)
    }

    /// Увеличивает внутрипроцессную ревизию строго после успешного COMMIT в БД.
    pub fn advance_revision(&mut self) -> u64 {
        *self.guard = self.guard.saturating_add(1);
        *self.guard
    }

    /// Явно устанавливает ревизию из подтверждённого состояния БД.
    pub fn set_revision(&mut self, new_revision: u64) {
        *self.guard = new_revision;
    }

    /// Освобождает внутрипроцессный lock перед переходом в ожидание подтверждения пользователя (п. 8 `1.md`),
    /// возвращая снимок `(EntityKey, expected_revision)` для повторной проверки после ответа владельца.
    pub fn release_before_approval(self) -> (EntityKey, u64) {
        let rev = *self.guard;
        let key = self.key;
        drop(self.guard);
        (key, rev)
    }
}

/// Guard одновременной блокировки нескольких сущностей в строго каноническом порядке `EntityKey`.
pub struct MultiEntityLockGuard {
    guards: BTreeMap<EntityKey, EntityLockGuard>,
}

impl MultiEntityLockGuard {
    pub fn get(&self, key: &EntityKey) -> Option<&EntityLockGuard> {
        self.guards.get(key)
    }

    pub fn get_mut(&mut self, key: &EntityKey) -> Option<&mut EntityLockGuard> {
        self.guards.get_mut(key)
    }

    pub fn keys_in_lock_order(&self) -> Vec<EntityKey> {
        self.guards.keys().cloned().collect()
    }

    pub fn advance_all(&mut self) {
        for g in self.guards.values_mut() {
            g.advance_revision();
        }
    }
}

/// Менеджер внутрипроцессной сериализации сущностей по ключу и версии (п. 8 `1.md`).
#[derive(Clone, Default)]
pub struct EntityLockManager {
    slots: Arc<StdMutex<HashMap<EntityKey, EntitySlot>>>,
}

impl EntityLockManager {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    fn get_or_create_mutex(&self, key: &EntityKey) -> Arc<AsyncMutex<u64>> {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(key.clone())
            .or_insert_with(|| EntitySlot {
                gate: Arc::new(AsyncMutex::new(0)),
            })
            .gate
            .clone()
    }

    /// Захватывает блокировку одной сущности с учётом `CancellationToken` и опциональной проверкой `expected_revision`.
    pub async fn lock_one(
        &self,
        key: EntityKey,
        expected_revision: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<EntityLockGuard, CoreError> {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let mutex = self.get_or_create_mutex(&key);
        let guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            g = mutex.lock_owned() => g,
        };

        let lock_guard = EntityLockGuard { key, guard };
        if let Some(expected) = expected_revision {
            lock_guard.verify_expected(expected)?;
        }
        Ok(lock_guard)
    }

    /// Захватывает блокировки нескольких сущностей в строго отсортированном порядке `EntityKey` (защита от deadlock).
    /// Дубликаты ключей схлопываются (если переданы конфликтующие `expected_revision` для одного ключа — возвращается ошибка).
    pub async fn lock_many(
        &self,
        keys_and_expected: Vec<(EntityKey, Option<u64>)>,
        cancel: &CancellationToken,
    ) -> Result<MultiEntityLockGuard, CoreError> {
        let mut canonical: BTreeMap<EntityKey, Option<u64>> = BTreeMap::new();
        for (key, expected) in keys_and_expected {
            if let Some(prev_expected) = canonical.get(&key) {
                if let (Some(a), Some(b)) = (*prev_expected, expected) {
                    if a != b {
                        return Err(CoreError::Storage(format!(
                            "conflicting expected revisions ({a} vs {b}) for duplicate key {}:{}",
                            key.namespace, key.entity_id
                        )));
                    }
                }
                let merged = prev_expected.or(expected);
                canonical.insert(key, merged);
            } else {
                canonical.insert(key, expected);
            }
        }

        let mut acquired = BTreeMap::new();
        for (key, expected) in canonical {
            let g = self.lock_one(key.clone(), expected, cancel).await?;
            acquired.insert(key, g);
        }

        Ok(MultiEntityLockGuard { guards: acquired })
    }

    /// Выполняет атомарное обновление сущности с внутрипроцессной сериализацией и проверкой ожидаемой версии в SQLite.
    ///
    /// Порядок (инвариант N8 и п. 8 `1.md`):
    /// 1. Захват внутрипроцессного lock'а по `EntityKey`.
    /// 2. Короткая транзакция в `StorageDb::execute_write`, внутри которой проверяется версия в БД (`db_check_and_mutate`),
    ///    возвращающая новую ревизию `u64` после `COMMIT`.
    /// 3. Обновление внутрипроцессной ревизии до подтверждённой ревизии БД.
    pub async fn execute_versioned_db_mutation<F, T>(
        &self,
        db: &StorageDb,
        key: EntityKey,
        expected_revision: u64,
        cancel: &CancellationToken,
        db_check_and_mutate: F,
    ) -> Result<(u64, T), CoreError>
    where
        F: FnOnce(&rusqlite::Transaction<'_>, u64) -> Result<(u64, T), StorageError>
            + Send
            + 'static,
        T: Send + 'static,
    {
        let mut guard = self
            .lock_one(key.clone(), Some(expected_revision), cancel)
            .await?;

        let (new_rev, out) = db
            .execute_write(move |tx| db_check_and_mutate(tx, expected_revision))
            .await
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        guard.set_revision(new_rev);
        Ok((new_rev, out))
    }
}