// src/web/cache.rs
use std::collections::HashMap;
use std::sync::RwLock;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::web::extractor::ExtractedWebPage;
use crate::web::fetcher::{ConditionalValidators, FetchedWebDocument};
use crate::web::provider::RawSearchHit;
use crate::web::types::{EvidenceItem, FreshnessRequirement, WebCacheConfig};

pub const SEARCH_CACHE_PARSER_VERSION: u32 = 1;
pub const HTTP_DOC_CACHE_VERSION: u32 = 1;
pub const EXTRACTOR_PARSER_VERSION: u32 = 1;
pub const EVIDENCE_SELECTOR_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheFreshnessClass {
    Volatile,
    Standard,
    ImmutableOrReference,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLookupState<T> {
    Fresh(T),
    Stale {
        value: T,
        validators: ConditionalValidators,
        fetched_at: Timestamp,
    },
    Miss,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SearchCacheKey {
    normalized_query: String,
    language: String,
    freshness: String,
    parser_version: u32,
}

#[derive(Debug, Clone)]
struct SearchCacheEntry {
    hits: Vec<RawSearchHit>,
    fetched_at: Timestamp,
    ttl_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct HttpDocCacheKey {
    canonical_url: String,
    cache_version: u32,
}

#[derive(Debug, Clone)]
struct HttpDocCacheEntry {
    document: FetchedWebDocument,
    fetched_at: Timestamp,
    ttl_secs: u64,
    freshness_class: CacheFreshnessClass,
    validators: ConditionalValidators,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExtractedCacheKey {
    content_hash: String,
    parser_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SelectedEvidenceCacheKey {
    content_hash: String,
    normalized_aspect: String,
    parser_version: u32,
    selector_version: u32,
}

pub struct WebCacheStore {
    config: WebCacheConfig,
    search_cache: RwLock<HashMap<SearchCacheKey, SearchCacheEntry>>,
    http_doc_cache: RwLock<HashMap<HttpDocCacheKey, HttpDocCacheEntry>>,
    extracted_cache: RwLock<HashMap<ExtractedCacheKey, ExtractedWebPage>>,
    selected_evidence_cache: RwLock<HashMap<SelectedEvidenceCacheKey, Vec<EvidenceItem>>>,
}

impl WebCacheStore {
    pub fn new(config: WebCacheConfig) -> Self {
        Self {
            config,
            search_cache: RwLock::new(HashMap::new()),
            http_doc_cache: RwLock::new(HashMap::new()),
            extracted_cache: RwLock::new(HashMap::new()),
            selected_evidence_cache: RwLock::new(HashMap::new()),
        }
    }

    pub fn config(&self) -> &WebCacheConfig {
        &self.config
    }

    pub fn get_search_hits(
        &self,
        query: &str,
        language: &str,
        freshness: FreshnessRequirement,
        now: Timestamp,
    ) -> Option<Vec<RawSearchHit>> {
        if !self.config.enabled {
            return None;
        }
        let key = SearchCacheKey {
            normalized_query: normalize_query_key(query),
            language: language.trim().to_ascii_lowercase(),
            freshness: format!("{freshness:?}"),
            parser_version: SEARCH_CACHE_PARSER_VERSION,
        };

        let map = self.search_cache.read().ok()?;
        let entry = map.get(&key)?;
        let effective_ttl = max_allowed_age_secs(freshness, entry.ttl_secs);
        if is_timestamp_fresh(entry.fetched_at, now, effective_ttl) {
            Some(entry.hits.clone())
        } else {
            None
        }
    }

    pub fn put_search_hits(
        &self,
        query: &str,
        language: &str,
        freshness: FreshnessRequirement,
        hits: Vec<RawSearchHit>,
        now: Timestamp,
    ) {
        if !self.config.enabled || self.config.max_search_entries == 0 {
            return;
        }
        let key = SearchCacheKey {
            normalized_query: normalize_query_key(query),
            language: language.trim().to_ascii_lowercase(),
            freshness: format!("{freshness:?}"),
            parser_version: SEARCH_CACHE_PARSER_VERSION,
        };

        if let Ok(mut map) = self.search_cache.write() {
            if map.len() >= self.config.max_search_entries && !map.contains_key(&key) {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, v)| v.fetched_at)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
            }
            map.insert(
                key,
                SearchCacheEntry {
                    hits,
                    fetched_at: now,
                    ttl_secs: self.config.default_search_ttl_secs,
                },
            );
        }
    }

    pub fn get_http_document(
        &self,
        raw_url: &str,
        freshness_req: FreshnessRequirement,
        now: Timestamp,
    ) -> CacheLookupState<FetchedWebDocument> {
        if !self.config.enabled {
            return CacheLookupState::Miss;
        }
        let key = HttpDocCacheKey {
            canonical_url: canonicalize_cache_url(raw_url),
            cache_version: HTTP_DOC_CACHE_VERSION,
        };

        let Ok(map) = self.http_doc_cache.read() else {
            return CacheLookupState::Miss;
        };
        let Some(entry) = map.get(&key) else {
            return CacheLookupState::Miss;
        };

        // Если сервер прислал Cache-Control: no-store / max-age=0 — запись сразу считается Stale
        if entry.ttl_secs == 0 {
            return CacheLookupState::Stale {
                value: entry.document.clone(),
                validators: entry.validators.clone(),
                fetched_at: entry.fetched_at,
            };
        }

        let class_cap_ttl = match entry.freshness_class {
            CacheFreshnessClass::Volatile => entry.ttl_secs.min(120),
            CacheFreshnessClass::Standard => entry.ttl_secs,
            CacheFreshnessClass::ImmutableOrReference => entry.ttl_secs.max(1_800),
        };
        let effective_ttl = max_allowed_age_secs(freshness_req, class_cap_ttl);

        if is_timestamp_fresh(entry.fetched_at, now, effective_ttl) {
            CacheLookupState::Fresh(entry.document.clone())
        } else {
            CacheLookupState::Stale {
                value: entry.document.clone(),
                validators: entry.validators.clone(),
                fetched_at: entry.fetched_at,
            }
        }
    }

    pub fn put_http_document(
        &self,
        doc: FetchedWebDocument,
        freshness_class: CacheFreshnessClass,
        now: Timestamp,
    ) {
        if !self.config.enabled || self.config.max_http_documents == 0 {
            return;
        }
        let ttl_secs = doc
            .cache_control_max_age_secs
            .unwrap_or(self.config.default_document_ttl_secs);
        let validators = ConditionalValidators {
            etag: doc.etag.clone(),
            last_modified: doc.last_modified.clone(),
        };

        let requested_key = HttpDocCacheKey {
            canonical_url: canonicalize_cache_url(&doc.requested_url),
            cache_version: HTTP_DOC_CACHE_VERSION,
        };
        let final_key = HttpDocCacheKey {
            canonical_url: canonicalize_cache_url(&doc.final_url),
            cache_version: HTTP_DOC_CACHE_VERSION,
        };

        let entry = HttpDocCacheEntry {
            document: doc,
            fetched_at: now,
            ttl_secs,
            freshness_class,
            validators,
        };

        if let Ok(mut map) = self.http_doc_cache.write() {
            if map.len() >= self.config.max_http_documents && !map.contains_key(&final_key) {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, v)| v.fetched_at)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
            }
            if requested_key != final_key {
                map.insert(requested_key, entry.clone());
            }
            map.insert(final_key, entry);
        }
    }

    pub fn refresh_http_document_timestamp(
        &self,
        raw_url: &str,
        refreshed_at: Timestamp,
        new_max_age_secs: Option<u64>,
    ) -> Option<FetchedWebDocument> {
        if !self.config.enabled {
            return None;
        }
        let key = HttpDocCacheKey {
            canonical_url: canonicalize_cache_url(raw_url),
            cache_version: HTTP_DOC_CACHE_VERSION,
        };
        let mut map = self.http_doc_cache.write().ok()?;
        let entry = map.get_mut(&key)?;
        entry.fetched_at = refreshed_at;
        entry.document.fetched_at = refreshed_at;
        if let Some(max_age) = new_max_age_secs {
            entry.ttl_secs = max_age;
            entry.document.cache_control_max_age_secs = Some(max_age);
        }
        Some(entry.document.clone())
    }

    pub fn get_extracted_page(&self, content_hash: &str) -> Option<ExtractedWebPage> {
        if !self.config.enabled {
            return None;
        }
        let key = ExtractedCacheKey {
            content_hash: content_hash.to_string(),
            parser_version: EXTRACTOR_PARSER_VERSION,
        };
        let map = self.extracted_cache.read().ok()?;
        map.get(&key).cloned()
    }

    pub fn put_extracted_page(&self, page: ExtractedWebPage) {
        if !self.config.enabled || self.config.max_extracted_documents == 0 {
            return;
        }
        let key = ExtractedCacheKey {
            content_hash: page.content_hash.clone(),
            parser_version: EXTRACTOR_PARSER_VERSION,
        };
        if let Ok(mut map) = self.extracted_cache.write() {
            if map.len() >= self.config.max_extracted_documents && !map.contains_key(&key) {
                if let Some(any_key) = map.keys().next().cloned() {
                    map.remove(&any_key);
                }
            }
            map.insert(key, page);
        }
    }

    pub fn get_selected_evidence(
        &self,
        content_hash: &str,
        aspect: &str,
    ) -> Option<Vec<EvidenceItem>> {
        if !self.config.enabled {
            return None;
        }
        let key = SelectedEvidenceCacheKey {
            content_hash: content_hash.to_string(),
            normalized_aspect: normalize_query_key(aspect),
            parser_version: EXTRACTOR_PARSER_VERSION,
            selector_version: EVIDENCE_SELECTOR_VERSION,
        };
        let map = self.selected_evidence_cache.read().ok()?;
        map.get(&key).cloned()
    }

    pub fn put_selected_evidence(
        &self,
        content_hash: &str,
        aspect: &str,
        items: Vec<EvidenceItem>,
    ) {
        if !self.config.enabled || self.config.max_evidence_entries == 0 {
            return;
        }
        let key = SelectedEvidenceCacheKey {
            content_hash: content_hash.to_string(),
            normalized_aspect: normalize_query_key(aspect),
            parser_version: EXTRACTOR_PARSER_VERSION,
            selector_version: EVIDENCE_SELECTOR_VERSION,
        };
        if let Ok(mut map) = self.selected_evidence_cache.write() {
            if map.len() >= self.config.max_evidence_entries && !map.contains_key(&key) {
                if let Some(any_key) = map.keys().next().cloned() {
                    map.remove(&any_key);
                }
            }
            map.insert(key, items);
        }
    }
}

pub fn canonicalize_cache_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        parsed.set_fragment(None);
        parsed.as_str().trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    }
}

fn normalize_query_key(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn max_allowed_age_secs(freshness: FreshnessRequirement, base_ttl_secs: u64) -> u64 {
    match freshness {
        FreshnessRequirement::Any => base_ttl_secs,
        // Для явно актуальных запросов не выдаём устаревший кэш дольше жёсткого порога
        FreshnessRequirement::PastDay => base_ttl_secs.min(180),
        FreshnessRequirement::PastWeek => base_ttl_secs.min(600),
        FreshnessRequirement::PastMonth => base_ttl_secs.min(1_800),
        FreshnessRequirement::PastYear => base_ttl_secs.min(3_600),
    }
}

fn is_timestamp_fresh(fetched_at: Timestamp, now: Timestamp, ttl_secs: u64) -> bool {
    if ttl_secs == 0 {
        return false;
    }
    let elapsed_secs = now.as_second().saturating_sub(fetched_at.as_second());
    elapsed_secs >= 0 && (elapsed_secs as u64) < ttl_secs
}