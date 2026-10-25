// src/wiki/semantic.rs
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use jiff::Timestamp;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::error::StorageError;
use crate::wiki::models::{PageId, RevisionId};

/// Паспорт версии семантического индекса (`3.md` п. 4:
/// «При несовпадении модели/размерности: не используй старый индекс как совместимый»).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SemanticIndexVersion {
    pub model_name: String,
    pub model_version: String,
    pub dimensions: usize,
    pub normalizer_version: String,
}

impl SemanticIndexVersion {
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        self.model_name == other.model_name
            && self.model_version == other.model_version
            && self.dimensions == other.dimensions
            && self.normalizer_version == other.normalizer_version
    }
}

/// Входной документ (раздел страницы) для фоновой векторизации (`embed_documents`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticDocumentInput {
    pub section_id: String,
    pub page_id: PageId,
    pub revision_id: RevisionId,
    pub normalized_text: String,
}

/// Результат семантического поиска по векторам разделов.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticHit {
    pub section_id: String,
    pub page_id: PageId,
    pub revision_id: RevisionId,
    pub cosine_score: f32,
}

/// Канонический трейт из §6 Ядра:
/// `wiki::SemanticIndex — embed_documents / embed_query / search / index_version`.
pub trait SemanticIndex: Send + Sync {
    /// Пакетное вычисление эмбеддингов разделов документа (в фоне при обновлении ревизии).
    fn embed_documents(&self, docs: &[SemanticDocumentInput]) -> Result<Vec<Vec<f32>>, StorageError>;

    /// Вычисление эмбеддинга поискового запроса (при интерактивном запросе, с учётом кэша).
    fn embed_query(&self, normalized_query: &str) -> Result<Vec<f32>, StorageError>;

    /// Поиск ближайших разделов по вектору запроса (bounded exact cosine search).
    fn search(&self, query_vector: &[f32], top_k: usize) -> Result<Vec<SemanticHit>, StorageError>;

    /// Текущая версия модели, размерности и нормализатора.
    fn index_version(&self) -> &SemanticIndexVersion;
}

/// Ключ кэша query-эмбеддингов (`3.md` п. 4: `model/version/normalized query`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct QueryEmbeddingCacheKey {
    pub model_name: String,
    pub model_version: String,
    pub normalized_query: String,
}

/// Ограниченный по ёмкости потокобезопасный кэш query-эмбеддингов (инвариант N6).
pub struct QueryEmbeddingCache {
    max_entries: usize,
    inner: Mutex<CacheState>,
}

struct CacheState {
    order: VecDeque<QueryEmbeddingCacheKey>,
    map: HashMap<QueryEmbeddingCacheKey, Vec<f32>>,
}

impl QueryEmbeddingCache {
    pub fn new(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            max_entries: cap,
            inner: Mutex::new(CacheState {
                order: VecDeque::with_capacity(cap),
                map: HashMap::with_capacity(cap),
            }),
        }
    }

    pub fn get(&self, key: &QueryEmbeddingCacheKey) -> Option<Vec<f32>> {
        let guard = self.inner.lock().ok()?;
        guard.map.get(key).cloned()
    }

    pub fn insert(&self, key: QueryEmbeddingCacheKey, vector: Vec<f32>) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.map.contains_key(&key) {
                guard.map.insert(key, vector);
                return;
            }
            while guard.map.len() >= self.max_entries {
                if let Some(oldest) = guard.order.pop_front() {
                    guard.map.remove(&oldest);
                } else {
                    break;
                }
            }
            guard.order.push_back(key.clone());
            guard.map.insert(key, vector);
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.map.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Кодирует срез `f32` в little-endian байты для хранения в SQLite BLOB.
pub fn encode_f32_vector_le(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Декодирует little-endian BLOB обратно в `Vec<f32>` с проверкой ожидаемой размерности.
pub fn decode_f32_vector_le(blob: &[u8], expected_dims: usize) -> Result<Vec<f32>, StorageError> {
    if blob.len() != expected_dims * 4 {
        return Err(StorageError::Conflict(format!(
            "semantic vector BLOB byte length {} does not match expected dimensions {} ({} bytes)",
            blob.len(),
            expected_dims,
            expected_dims * 4
        )));
    }
    let mut out = Vec::with_capacity(expected_dims);
    for chunk in blob.chunks_exact(4) {
        let arr: [u8; 4] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        out.push(f32::from_le_bytes(arr));
    }
    Ok(out)
}

/// Вычисляет косинусную близость двух векторов одинаковой размерности.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Result<f32, StorageError> {
    if a.len() != b.len() || a.is_empty() {
        return Err(StorageError::Conflict(format!(
            "semantic vector dimension mismatch: {} vs {}",
            a.len(),
            b.len()
        )));
    }
    let mut dot = 0.0_f32;
    let mut norm_a = 0.0_f32;
    let mut norm_b = 0.0_f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f32::EPSILON {
        return Ok(0.0);
    }
    Ok((dot / denom).clamp(-1.0, 1.0))
}

/// Проверяет метаданные `wiki_semantic_index_meta` в SQLite.
/// Если индекс создан другой моделью, версией, размерностью или версией нормализатора —
/// возвращает `Err(StorageError::Conflict(...))`, запрещая использовать старый индекс как совместимый.
pub fn verify_stored_semantic_index_version(
    conn: &Connection,
    expected: &SemanticIndexVersion,
) -> Result<bool, StorageError> {
    let row: Option<(String, String, i64, String)> = conn
        .query_row(
            "SELECT model_name, model_version, dimensions, normalizer_version
             FROM wiki_semantic_index_meta
             WHERE index_id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let Some((model_name, model_version, dims, norm_ver)) = row else {
        return Ok(false);
    };

    let stored = SemanticIndexVersion {
        model_name,
        model_version,
        dimensions: dims.max(0) as usize,
        normalizer_version: norm_ver,
    };

    if !stored.is_compatible_with(expected) {
        return Err(StorageError::Conflict(format!(
            "semantic index incompatibility: stored=({}/{}/dim={}/norm={}), expected=({}/{}/dim={}/norm={})",
            stored.model_name,
            stored.model_version,
            stored.dimensions,
            stored.normalizer_version,
            expected.model_name,
            expected.model_version,
            expected.dimensions,
            expected.normalizer_version
        )));
    }

    Ok(true)
}

/// Записывает или обновляет векторы разделов в `wiki_semantic_vectors`
/// и синхронизирует `wiki_semantic_index_meta`.
pub fn upsert_section_vectors_tx(
    tx: &mut Transaction<'_>,
    version: &SemanticIndexVersion,
    items: &[(SemanticDocumentInput, Vec<f32>)],
) -> Result<(), StorageError> {
    if version.dimensions == 0 {
        return Err(StorageError::Conflict(
            "semantic index dimensions must be > 0".to_string(),
        ));
    }

    // Если в БД уже лежит индекс от другой модели/размерности — запрещаем смешивать без явного сброса.
    let _ = verify_stored_semantic_index_version(tx, version)?;

    let now_str = Timestamp::now().to_string();
    tx.execute(
        "INSERT INTO wiki_semantic_index_meta (
            index_id, model_name, model_version, dimensions, normalizer_version, updated_at
        ) VALUES (1, ?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(index_id) DO UPDATE SET
            updated_at = excluded.updated_at",
        params![
            version.model_name,
            version.model_version,
            version.dimensions as i64,
            version.normalizer_version,
            now_str
        ],
    )?;

    for (doc, vec) in items {
        if vec.len() != version.dimensions {
            return Err(StorageError::Conflict(format!(
                "document vector for section {} has length {}, expected {}",
                doc.section_id,
                vec.len(),
                version.dimensions
            )));
        }
        let blob = encode_f32_vector_le(vec);
        tx.execute(
            "INSERT INTO wiki_semantic_vectors (
                section_id, page_id, revision_id, model_name, model_version,
                dimensions, vector_f32_le, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(section_id) DO UPDATE SET
                page_id = excluded.page_id,
                revision_id = excluded.revision_id,
                model_name = excluded.model_name,
                model_version = excluded.model_version,
                dimensions = excluded.dimensions,
                vector_f32_le = excluded.vector_f32_le,
                updated_at = excluded.updated_at",
            params![
                doc.section_id,
                doc.page_id.to_string(),
                doc.revision_id.to_string(),
                version.model_name,
                version.model_version,
                version.dimensions as i64,
                blob,
                now_str
            ],
        )?;
    }

    Ok(())
}

/// Выполняет bounded exact vector search по сохранённым в SQLite BLOB векторам
/// актуальных принятых ревизий страниц (`max_scan_rows` ограничивает объём сканирования).
pub fn search_exact_vectors_in_sqlite(
    conn: &Connection,
    expected_version: &SemanticIndexVersion,
    query_vector: &[f32],
    top_k: usize,
    max_scan_rows: usize,
) -> Result<Vec<SemanticHit>, StorageError> {
    if query_vector.len() != expected_version.dimensions {
        return Err(StorageError::Conflict(format!(
            "query vector dimension {} does not match index dimension {}",
            query_vector.len(),
            expected_version.dimensions
        )));
    }

    let initialized = verify_stored_semantic_index_version(conn, expected_version)?;
    if !initialized || top_k == 0 {
        return Ok(Vec::new());
    }

    let mut stmt = conn.prepare(
        "SELECT v.section_id, v.page_id, v.revision_id, v.model_name, v.model_version,
                v.dimensions, v.vector_f32_le
         FROM wiki_semantic_vectors v
         JOIN wiki_pages p ON p.page_id = v.page_id
         WHERE p.is_deleted = 0
           AND p.current_revision_id = v.revision_id
         LIMIT ?1",
    )?;

    let rows = stmt.query_map([max_scan_rows.max(1) as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Vec<u8>>(6)?,
        ))
    })?;

    let mut hits = Vec::new();
    for row in rows {
        let (sec_id, pid_str, rid_str, m_name, m_ver, dims, blob) = row?;
        if m_name != expected_version.model_name
            || m_ver != expected_version.model_version
            || (dims as usize) != expected_version.dimensions
        {
            return Err(StorageError::Conflict(format!(
                "vector row {} has incompatible model/dim ({}/{}/{})",
                sec_id, m_name, m_ver, dims
            )));
        }
        let doc_vec = decode_f32_vector_le(&blob, expected_version.dimensions)?;
        let score = cosine_similarity(query_vector, &doc_vec)?;
        if let (Ok(page_id), Ok(revision_id)) =
            (PageId::parse_str(&pid_str), RevisionId::parse_str(&rid_str))
        {
            hits.push(SemanticHit {
                section_id: sec_id,
                page_id,
                revision_id,
                cosine_score: score,
            });
        }
    }

    hits.sort_by(|a, b| {
        b.cosine_score
            .partial_cmp(&a.cosine_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.section_id.cmp(&b.section_id))
    });
    hits.truncate(top_k);
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_embedding_cache_keys_by_model_version_and_normalized_query() {
        let cache = QueryEmbeddingCache::new(2);
        let k1 = QueryEmbeddingCacheKey {
            model_name: "model-a".to_string(),
            model_version: "1.0".to_string(),
            normalized_query: "настройк слот".to_string(),
        };
        let k2 = QueryEmbeddingCacheKey {
            model_name: "model-b".to_string(),
            model_version: "1.0".to_string(),
            normalized_query: "настройк слот".to_string(),
        };

        cache.insert(k1.clone(), vec![1.0, 0.0]);
        assert_eq!(cache.get(&k1), Some(vec![1.0, 0.0]));
        assert_eq!(cache.get(&k2), None);
    }

    #[test]
    fn cosine_and_blob_roundtrip_work_and_detect_dimension_mismatch() {
        let v = vec![0.6_f32, 0.8_f32, 0.0_f32];
        let bytes = encode_f32_vector_le(&v);
        let decoded = decode_f32_vector_le(&bytes, 3).unwrap();
        assert_eq!(v, decoded);

        // Ошибка при неверной размерности
        assert!(decode_f32_vector_le(&bytes, 4).is_err());

        let sim = cosine_similarity(&v, &decoded).unwrap();
        assert!((sim - 1.0).abs() < 1e-5);
    }
}