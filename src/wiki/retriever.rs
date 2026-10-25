// src/wiki/retriever.rs
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use jiff::Timestamp;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use strsim::jaro_winkler;

use crate::error::StorageError;
use crate::skills::types::VerificationState;
use crate::wiki::models::{
    Claim, ClaimId, FragmentId, FreshnessStatus, Page, PageId, PageRevision, RelationEndpointKind,
    RelationType, RevisionId, SourceId,
};
use crate::wiki::repository::{get_page, get_page_revision, list_active_pages, list_claims_for_page};
use crate::wiki::semantic::{QueryEmbeddingCache, QueryEmbeddingCacheKey, SemanticIndex};
use crate::wiki::stemmer::{NormalizedTextOutput, RussianNormalizer, NORMALIZER_VERSION};

/// Документированные веса колонок BM25 для виртуальной таблицы `wiki_sections_fts`:
/// Колонки FTS5: `(section_id UNINDEXED, page_id UNINDEXED, revision_id UNINDEXED,
/// title, aliases, section_heading, section_metadata, original_text, normalized_text)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FtsColumnWeights {
    pub title: f64,
    pub aliases: f64,
    pub section_heading: f64,
    pub section_metadata: f64,
    pub original_text: f64,
    pub normalized_text: f64,
}

impl Default for FtsColumnWeights {
    fn default() -> Self {
        Self {
            title: 10.0,
            aliases: 8.5,
            section_heading: 6.0,
            section_metadata: 3.0,
            original_text: 2.5,
            normalized_text: 1.5,
        }
    }
}

/// Конфигурация ретривера памяти Wiki (Этап 3, п. 1 и п. 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrievalConfig {
    pub fts_weights: FtsColumnWeights,
    /// Порог Jaro-Winkler для опечаток в алиасах/названиях сущностей (по умолчанию 0.88).
    pub alias_fuzzy_threshold: f64,
    /// Максимум кандидатов из FTS5 до графового расширения и дедупликации.
    pub max_fts_candidates: usize,
    /// Число переходов по графу по умолчанию (по спецификации п. 3 — 1).
    pub max_graph_hops_default: u8,
    /// Разрешать ли 2-й переход по графу только при явно обнаруженном пробеле (`DependsOn`/`SupportedBy`).
    pub allow_second_hop_on_gap: bool,
    /// Лимит посещённых узлов графа.
    pub max_graph_nodes: usize,
    /// Лимит пройденных рёбер графа.
    pub max_graph_edges: usize,
    /// Лимит времени на графовое расширение (мс).
    pub max_graph_time_ms: u64,
    /// Бюджет токенов памяти по умолчанию (если не переопределён на вызов).
    pub max_memory_tokens: u32,
    /// Исключать `Superseded` утверждения/разделы, если пользователь явно не спрашивает про историю/замены.
    pub exclude_superseded_by_default: bool,
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            fts_weights: FtsColumnWeights::default(),
            alias_fuzzy_threshold: 0.88,
            max_fts_candidates: 24,
            max_graph_hops_default: 1,
            allow_second_hop_on_gap: true,
            max_graph_nodes: 16,
            max_graph_edges: 32,
            max_graph_time_ms: 40,
            max_memory_tokens: 2048,
            exclude_superseded_by_default: true,
        }
    }
}

/// Причина включения раздела в контекст (`reason_selected` в `ContextItem`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionReason {
    ExactTitleOrSlugMatch,
    ExactAliasMatch {
        matched_alias: String,
    },
    FuzzyAliasMatch {
        matched_alias: String,
        score_milli: u32,
    },
    FtsSectionMatch {
        bm25_rank_milli: i64,
    },
    GraphExpansionHop1 {
        via_page: PageId,
        relation: RelationType,
    },
    GraphExpansionHop2Gap {
        via_page: PageId,
        relation: RelationType,
        gap_reason: String,
    },
    SemanticHybridMatch {
        cosine_milli: u32,
    },
}

/// Происхождение и статус верификации выбранного раздела (`provenance` в `ContextItem`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextProvenance {
    pub page_slug: String,
    pub page_title: String,
    pub section_id: String,
    pub section_heading: String,
    pub claim_ids: Vec<ClaimId>,
    pub source_ids: Vec<SourceId>,
    pub fragment_ids: Vec<FragmentId>,
    pub verification_state: VerificationState,
    pub is_superseded: bool,
    pub superseded_by: Option<ClaimId>,
    pub is_stale_summary: bool,
}

/// Каноническая структура элемента извлечённой памяти (`3.md` п. 3):
/// `page_id, revision, fragment, provenance, freshness, reason_selected, token_cost`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub page_id: PageId,
    pub revision: RevisionId,
    pub fragment: String,
    pub provenance: ContextProvenance,
    pub freshness: FreshnessStatus,
    pub reason_selected: SelectionReason,
    pub token_cost: u32,
}

/// Состояние синхронизации локального индекса FTS5 с принятыми ревизиями (`indexed_revision_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexLagStatus {
    UpToDate,
    CaughtUpSynchronously { reindexed_pages: usize },
    LaggingPages { lagging_page_ids: Vec<PageId> },
}

/// Результат поиска кандидатов контекста (используется как в полном `retrieve`,
/// так и в read-only поиске по partial-транскрипту голоса на Этапе 8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCandidates {
    pub normalized_query: String,
    pub index_lag: IndexLagStatus,
    pub items: Vec<ContextItem>,
    pub total_token_cost: u32,
    pub graph_nodes_visited: usize,
    pub graph_edges_traversed: usize,
    pub elapsed_ms: u64,
}

/// Один разобранный раздел Markdown-страницы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMarkdownSection {
    pub section_ordinal: usize,
    pub section_heading: String,
    pub section_metadata: String,
    pub original_text: String,
}

/// Разбивает тело Markdown на логические разделы по заголовкам `# .. ####`.
/// Если в документе нет заголовков, вся страница становится одним разделом с заголовком `page_title`.
pub fn split_markdown_into_sections(
    page_title: &str,
    page_slug: &str,
    markdown_body: &str,
) -> Vec<ParsedMarkdownSection> {
    let mut sections = Vec::new();
    let mut current_heading = page_title.trim().to_string();
    let mut current_lines: Vec<&str> = Vec::new();
    let mut ordinal = 0usize;

    for line in markdown_body.lines() {
        let trimmed = line.trim();
        if let Some(heading_text) = parse_markdown_heading(trimmed) {
            let body_joined = current_lines.join("\n").trim().to_string();
            if !body_joined.is_empty() {
                sections.push(ParsedMarkdownSection {
                    section_ordinal: ordinal,
                    section_heading: current_heading.clone(),
                    section_metadata: format!("slug:{page_slug} heading:{current_heading}"),
                    original_text: body_joined,
                });
                ordinal += 1;
            }
            current_heading = heading_text.to_string();
            current_lines.clear();
        } else {
            current_lines.push(line);
        }
    }

    let tail_joined = current_lines.join("\n").trim().to_string();
    if !tail_joined.is_empty() || sections.is_empty() {
        sections.push(ParsedMarkdownSection {
            section_ordinal: ordinal,
            section_heading: current_heading.clone(),
            section_metadata: format!("slug:{page_slug} heading:{current_heading}"),
            original_text: if tail_joined.is_empty() {
                page_title.to_string()
            } else {
                tail_joined
            },
        });
    }

    sections
}

fn parse_markdown_heading(trimmed_line: &str) -> Option<&str> {
    let hashes = trimmed_line.bytes().take_while(|&b| b == b'#').count();
    if (1..=4).contains(&hashes) {
        let rest = trimmed_line[hashes..].trim();
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    None
}

/// Приблизительная быстрая оценка стоимости фрагмента в токенах при индексации
/// (точный бюджет на этапе сборки проверяется в `llm::token_budget`).
pub fn estimate_section_tokens_fast(text: &str) -> u32 {
    let char_count = text.chars().count() as u32;
    (char_count / 3).max(4) + 6
}

/// Синхронно обновляет FTS5-индекс разделов страницы для её текущей принятой ревизии
/// внутри транзакции SQLite (`wiki_indexed_sections`, `wiki_sections_fts`, `wiki_fts_index_state`).
pub fn sync_page_fts_index_tx(
    tx: &Transaction<'_>,
    page_id: PageId,
    normalizer: &RussianNormalizer,
) -> Result<usize, StorageError> {
    let Some(page) = get_page(tx, page_id)? else {
        remove_page_from_fts_tx(tx, page_id)?;
        return Ok(0);
    };

    if page.is_deleted {
        remove_page_from_fts_tx(tx, page_id)?;
        return Ok(0);
    }

    let Some(rev_id) = page.current_revision_id else {
        remove_page_from_fts_tx(tx, page_id)?;
        return Ok(0);
    };

    let Some(revision) = get_page_revision(tx, rev_id)? else {
        remove_page_from_fts_tx(tx, page_id)?;
        return Ok(0);
    };

    if !revision.accepted {
        return Ok(0);
    }

    remove_page_from_fts_tx(tx, page_id)?;

    let claims = list_claims_for_page(tx, page_id)?;
    let sections = split_markdown_into_sections(&revision.title, &page.slug, &revision.markdown_body);

    let norm_title = normalizer.normalize(&revision.title);
    let joined_aliases = page.aliases.join(" ");
    let norm_aliases = normalizer.normalize(&joined_aliases);

    let title_fts_field = format!("{} {}", norm_title.folded_original, norm_title.normalized_text);
    let aliases_fts_field = format!(
        "{} {} {}",
        page.slug.to_lowercase(),
        norm_aliases.folded_original,
        norm_aliases.normalized_text
    );

    for sec in &sections {
        let section_id = format!("{}:{}:{}", page.page_id, revision.revision_id, sec.section_ordinal);
        let norm_heading = normalizer.normalize(&sec.section_heading);
        let norm_body = normalizer.normalize(&sec.original_text);

        // Обогащаем метаданные раздела предметами (subject/scope) утверждений страницы
        let mut meta_parts = vec![sec.section_metadata.clone()];
        for c in &claims {
            if sec
                .original_text
                .to_lowercase()
                .contains(&c.subject.to_lowercase())
                || sections.len() == 1
            {
                meta_parts.push(format!("{} {}", c.subject, c.scope));
            }
        }
        let combined_meta = meta_parts.join(" ");
        let norm_meta = normalizer.normalize(&combined_meta);

        let heading_fts = format!(
            "{} {}",
            norm_heading.folded_original, norm_heading.normalized_text
        );
        let meta_fts = format!("{} {}", norm_meta.folded_original, norm_meta.normalized_text);
        let tok_est = estimate_section_tokens_fast(&sec.original_text);

        tx.execute(
            "INSERT INTO wiki_indexed_sections (
                section_id, page_id, revision_id, section_ordinal,
                section_heading, section_metadata, original_text, normalized_text, token_estimate
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                section_id,
                page.page_id.to_string(),
                revision.revision_id.to_string(),
                sec.section_ordinal as i64,
                sec.section_heading,
                combined_meta,
                sec.original_text,
                norm_body.normalized_text,
                tok_est as i64,
            ],
        )?;

        tx.execute(
            "INSERT INTO wiki_sections_fts (
                section_id, page_id, revision_id,
                title, aliases, section_heading, section_metadata,
                original_text, normalized_text
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                section_id,
                page.page_id.to_string(),
                revision.revision_id.to_string(),
                title_fts_field,
                aliases_fts_field,
                heading_fts,
                meta_fts,
                norm_body.folded_original,
                norm_body.normalized_text,
            ],
        )?;
    }

    let now_str = Timestamp::now().to_string();
    tx.execute(
        "INSERT INTO wiki_fts_index_state (
            page_id, indexed_revision_id, normalizer_version, section_count, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(page_id) DO UPDATE SET
            indexed_revision_id = excluded.indexed_revision_id,
            normalizer_version = excluded.normalizer_version,
            section_count = excluded.section_count,
            updated_at = excluded.updated_at",
        params![
            page.page_id.to_string(),
            revision.revision_id.to_string(),
            normalizer.version(),
            sections.len() as i64,
            now_str,
        ],
    )?;

    Ok(sections.len())
}

fn remove_page_from_fts_tx(tx: &Transaction<'_>, page_id: PageId) -> Result<(), StorageError> {
    let pid_str = page_id.to_string();
    tx.execute(
        "DELETE FROM wiki_sections_fts WHERE page_id = ?1",
        [&pid_str],
    )?;
    tx.execute(
        "DELETE FROM wiki_indexed_sections WHERE page_id = ?1",
        [&pid_str],
    )?;
    tx.execute(
        "DELETE FROM wiki_fts_index_state WHERE page_id = ?1",
        [&pid_str],
    )?;
    Ok(())
}

/// Проверяет, какие активные страницы с принятыми ревизиями отстают в `wiki_fts_index_state`
/// (либо проиндексированы старой версией `normalizer_version`).
pub fn find_lagging_fts_pages(
    conn: &Connection,
    expected_normalizer_version: &str,
) -> Result<Vec<PageId>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT p.page_id
         FROM wiki_pages p
         LEFT JOIN wiki_fts_index_state s ON p.page_id = s.page_id
         WHERE p.is_deleted = 0
           AND p.current_revision_id IS NOT NULL
           AND (
               s.indexed_revision_id IS NULL
               OR s.indexed_revision_id != p.current_revision_id
               OR s.normalizer_version != ?1
           )
         ORDER BY p.updated_at ASC",
    )?;
    let rows = stmt.query_map([expected_normalizer_version], |r| r.get::<_, String>(0))?;
    let mut lagging = Vec::new();
    for r in rows {
        let s = r?;
        if let Ok(pid) = PageId::parse_str(&s) {
            lagging.push(pid);
        }
    }
    Ok(lagging)
}

/// Доиндексирует все отстающие страницы в рамках открытой транзакции записи SQLite.
pub fn catch_up_fts_index_tx(
    tx: &mut Transaction<'_>,
    normalizer: &RussianNormalizer,
) -> Result<IndexLagStatus, StorageError> {
    let lagging = find_lagging_fts_pages(tx, normalizer.version())?;
    if lagging.is_empty() {
        return Ok(IndexLagStatus::UpToDate);
    }

    for &pid in &lagging {
        let _ = sync_page_fts_index_tx(tx, pid, normalizer)?;
    }

    Ok(IndexLagStatus::CaughtUpSynchronously {
        reindexed_pages: lagging.len(),
    })
}
/// Выполняет полный цикл поиска по памяти Wiki на открытом read-соединении SQLite:
/// 1. Проверяет `wiki_fts_index_state` (если есть отстающие страницы в read-only режиме,
///    помечает `IndexLagStatus::LaggingPages` и прозрачно дочитывает их актуальные ревизии).
/// 2. Точное и нечёткое (`strsim`) разрешение сущностей и алиасов.
/// 3. Ранжированный поиск по разделам в `wiki_sections_fts` через `bm25(...)`.
/// 4. Опциональное семантическое слияние (`SemanticIndex`), если подключён адаптер.
/// 5. Расширение по графу (`wiki_relations`): 1 переход по умолчанию, 2-й переход только при пробеле.
/// 6. Дедупликация, фильтрация `Superseded` (если вопрос не про историю замен) и упаковка в `token_budget`.
pub fn retrieve_from_conn(
    conn: &Connection,
    query: &str,
    config: &RetrievalConfig,
    normalizer: &RussianNormalizer,
    semantic: Option<&dyn SemanticIndex>,
    query_cache: Option<&QueryEmbeddingCache>,
    token_budget_override: Option<u32>,
    max_items_override: Option<usize>,
) -> Result<ContextCandidates, StorageError> {
    let started = Instant::now();
    let norm_query = normalizer.normalize(query);
    let lagging = find_lagging_fts_pages(conn, normalizer.version())?;
    let index_lag = if lagging.is_empty() {
        IndexLagStatus::UpToDate
    } else {
        IndexLagStatus::LaggingPages {
            lagging_page_ids: lagging.clone(),
        }
    };

    if norm_query.tokens.is_empty() && norm_query.protected_literals.is_empty() {
        return Ok(ContextCandidates {
            normalized_query: norm_query.normalized_text,
            index_lag,
            items: Vec::new(),
            total_token_cost: 0,
            graph_nodes_visited: 0,
            graph_edges_traversed: 0,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }

    let asks_for_superseded = query_asks_for_history_or_superseded(&norm_query);
    let active_pages = list_active_pages(conn)?;
    let pages_by_id: HashMap<PageId, Page> =
        active_pages.into_iter().map(|p| (p.page_id, p)).collect();

    // 1. Разрешение сущностей по точному совпадению title/slug/alias и нечёткому Jaro-Winkler
    let entity_matches = resolve_entities_and_aliases(&pages_by_id, &norm_query, config.alias_fuzzy_threshold);

    // 2. Поиск разделов в FTS5 (сначала строгий AND, затем более широкий OR, если мало кандидатов)
    let fts_hits = query_fts5_sections(conn, &norm_query, normalizer, config)?;

    // 3. Собираем упорядоченных кандидатов разделов: (section_id -> (PageId, RevisionId, SelectionReason, priority_score))
    // Меньший priority_score = выше приоритет при ранжировании
    let mut section_candidates: BTreeMap<String, (PageId, RevisionId, SelectionReason, i64)> =
        BTreeMap::new();
    let mut seed_pages: Vec<PageId> = Vec::new();

    for (pid, reason, rank_score) in entity_matches {
        if !seed_pages.contains(&pid) {
            seed_pages.push(pid);
        }
        if let Some(page) = pages_by_id.get(&pid) {
            if let Some(rev_id) = page.current_revision_id {
                let sec_ids = list_best_sections_for_page(conn, page, rev_id, &norm_query, normalizer)?;
                for (ord, sec_id) in sec_ids.into_iter().enumerate() {
                    let score = rank_score + (ord as i64) * 50;
                    section_candidates
                        .entry(sec_id)
                        .and_modify(|existing| {
                            if score < existing.3 {
                                *existing = (pid, rev_id, reason.clone(), score);
                            }
                        })
                        .or_insert((pid, rev_id, reason.clone(), score));
                }
            }
        }
    }

    for hit in fts_hits {
        if !pages_by_id.contains_key(&hit.page_id) {
            continue;
        }
        if !seed_pages.contains(&hit.page_id) {
            seed_pages.push(hit.page_id);
        }
        let score = 10_000 + hit.bm25_rank_milli;
        let reason = SelectionReason::FtsSectionMatch {
            bm25_rank_milli: hit.bm25_rank_milli,
        };
        section_candidates
            .entry(hit.section_id)
            .and_modify(|existing| {
                if score < existing.3 {
                    *existing = (hit.page_id, hit.revision_id, reason.clone(), score);
                }
            })
            .or_insert((hit.page_id, hit.revision_id, reason, score));
    }

    // Если есть отстающие страницы (ещё не попавшие в FTS5), проверяем их напрямую в памяти
    for &lag_pid in &lagging {
        if let Some(page) = pages_by_id.get(&lag_pid) {
            if let Some(rev_id) = page.current_revision_id {
                let fallback_secs =
                    list_best_sections_for_page(conn, page, rev_id, &norm_query, normalizer)?;
                for sec_id in fallback_secs {
                    if !seed_pages.contains(&lag_pid) {
                        seed_pages.push(lag_pid);
                    }
                    let reason = SelectionReason::FtsSectionMatch { bm25_rank_milli: 0 };
                    section_candidates
                        .entry(sec_id)
                        .or_insert((lag_pid, rev_id, reason, 12_000));
                }
            }
        }
    }

    // 4. Опциональный семантический адаптер (гибридный поиск)
    if let Some(sem) = semantic {
        let ver = sem.index_version();
        let cache_key = QueryEmbeddingCacheKey {
            model_name: ver.model_name.clone(),
            model_version: ver.model_version.clone(),
            normalized_query: norm_query.normalized_text.clone(),
        };
        let q_vec = if let Some( cached) = query_cache.and_then(|c| c.get(&cache_key)) {
            cached
        } else {
            let computed = sem.embed_query(&norm_query.normalized_text)?;
            if let Some(c) = query_cache {
                c.insert(cache_key, computed.clone());
            }
            computed
        };

        let sem_hits = sem.search(&q_vec, config.max_fts_candidates)?;
        for s_hit in sem_hits {
            if !pages_by_id.contains_key(&s_hit.page_id) {
                continue;
            }
            let cosine_milli = (s_hit.cosine_score.max(0.0) * 1000.0) as u32;
            let score = 20_000 - (cosine_milli as i64) * 10;
            let reason = SelectionReason::SemanticHybridMatch { cosine_milli };
            section_candidates
                .entry(s_hit.section_id)
                .and_modify(|existing| {
                    if score < existing.3 {
                        *existing = (s_hit.page_id, s_hit.revision_id, reason.clone(), score);
                    }
                })
                .or_insert((s_hit.page_id, s_hit.revision_id, reason, score));
        }
    }

    // 5. Расширение по допустимым типам графа (по умолчанию 1 переход; 2-й переход только при пробеле)
    let (graph_Expanded, graph_nodes_visited, graph_edges_traversed) = expand_graph_bounded(
        conn,
        &pages_by_id,
        &seed_pages,
        &norm_query,
        normalizer,
        config,
    )?;

    for (sec_id, pid, rev_id, reason, score) in graph_Expanded {
        section_candidates
            .entry(sec_id)
            .or_insert((pid, rev_id, reason, score));
    }

    // 6. Сортировка кандидатов, сборка ContextItem, проверка отрицаний/проектного скоупа и фильтрация Superseded
    let mut ordered_candidates: Vec<(String, PageId, RevisionId, SelectionReason, i64)> =
        section_candidates
            .into_iter()
            .map(|(sec_id, (pid, rid, reason, score))| (sec_id, pid, rid, reason, score))
            .collect();

    ordered_candidates.sort_by(|a, b| a.4.cmp(&b.4).then_with(|| a.0.cmp(&b.0)));

    let effective_budget = token_budget_override.unwrap_or(config.max_memory_tokens);
    let max_items = max_items_override.unwrap_or(config.max_fts_candidates);

    let mut items = Vec::new();
    let mut seen_fragments = BTreeSet::new();
    let mut total_token_cost = 0u32;

    for (sec_id, page_id, revision_id, reason, _base_score) in ordered_candidates {
        if items.len() >= max_items {
            break;
        }
        let Some(page) = pages_by_id.get(&page_id) else {
            continue;
        };

        let Some(built) = build_context_item_for_section(
            conn,
            page,
            revision_id,
            &sec_id,
            reason,
            &norm_query,
            config.exclude_superseded_by_default && !asks_for_superseded,
        )?
        else {
            continue;
        };

        // Дедупликация по нормализованному тексту фрагмента в рамках одной страницы
        let dedup_key = format!("{}:{}", built.page_id, built.fragment.trim());
        if !seen_fragments.insert(dedup_key) {
            continue;
        }

        if total_token_cost.saturating_add(built.token_cost) > effective_budget && !items.is_empty() {
            continue;
        }

        total_token_cost = total_token_cost.saturating_add(built.token_cost);
        items.push(built);
    }

    Ok(ContextCandidates {
        normalized_query: norm_query.normalized_text,
        index_lag,
        items,
        total_token_cost,
        graph_nodes_visited,
        graph_edges_traversed,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Debug, Clone)]
struct FtsSectionHit {
    section_id: String,
    page_id: PageId,
    revision_id: RevisionId,
    bm25_rank_milli: i64,
}

fn query_fts5_sections(
    conn: &Connection,
    norm_query: &NormalizedTextOutput,
    normalizer: &RussianNormalizer,
    config: &RetrievalConfig,
) -> Result<Vec<FtsSectionHit>, StorageError> {
    let mut hits = Vec::new();
    let mut seen_sections = BTreeSet::new();

    // Сначала пробуем точный AND-запрос, затем OR-запрос
    let match_queries = [
        normalizer.build_safe_fts5_match_from_normalized(norm_query, true),
        normalizer.build_safe_fts5_match_from_normalized(norm_query, false),
    ];

    let w = &config.fts_weights;
    let sql = "SELECT f.section_id, f.page_id, f.revision_id,
                      bm25(wiki_sections_fts, ?2, ?3, ?4, ?5, ?6, ?7) AS rank_val
               FROM wiki_sections_fts f
               JOIN wiki_pages p ON p.page_id = f.page_id
               WHERE wiki_sections_fts MATCH ?1
                 AND p.is_deleted = 0
                 AND p.current_revision_id = f.revision_id
               ORDER BY rank_val ASC
               LIMIT ?8";

    for (pass_idx, match_expr_opt) in match_queries.into_iter().enumerate() {
        let Some(match_expr) = match_expr_opt else {
            continue;
        };

        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(
            params![
                match_expr,
                w.title,
                w.aliases,
                w.section_heading,
                w.section_metadata,
                w.original_text,
                w.normalized_text,
                config.max_fts_candidates as i64
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            },
        )?;

        for row in rows {
            let (sec_id, pid_str, rid_str, rank_val) = row?;
            if !seen_sections.insert(sec_id.clone()) {
                continue;
            }
            if let (Ok(page_id), Ok(revision_id)) =
                (PageId::parse_str(&pid_str), RevisionId::parse_str(&rid_str))
            {
                // В SQLite FTS5 bm25() возвращает отрицательные числа (чем меньше, тем лучше совпадение)
                let penalty = (pass_idx as i64) * 1500;
                let bm25_milli = (rank_val * 1000.0) as i64 + penalty;
                hits.push(FtsSectionHit {
                    section_id: sec_id,
                    page_id,
                    revision_id,
                    bm25_rank_milli: bm25_milli,
                });
            }
        }

        if hits.len() >= config.max_fts_candidates {
            break;
        }
    }

    Ok(hits)
}

fn resolve_entities_and_aliases(
    pages_by_id: &HashMap<PageId, Page>,
    norm_query: &NormalizedTextOutput,
    fuzzy_threshold: f64,
) -> Vec<(PageId, SelectionReason, i64)> {
    let mut matches: Vec<(PageId, SelectionReason, i64)> = Vec::new();
    let q_folded = norm_query.folded_original.trim();
    if q_folded.is_empty() {
        return matches;
    }

    let query_words: Vec<&str> = norm_query
        .tokens
        .iter()
        .map(|t| t.original.as_str())
        .collect();

    for (&pid, page) in pages_by_id {
        let slug_low = page.slug.to_lowercase();
        let title_low = page.title.to_lowercase().replace('ё', "е");

        // 1. Точное вхождение slug или полного title
        if (!slug_low.is_empty() && q_folded.contains(&slug_low))
            || (!title_low.is_empty() && q_folded.contains(&title_low))
        {
            matches.push((pid, SelectionReason::ExactTitleOrSlugMatch, 100));
            continue;
        }

        // 2. Точное совпадение с алиасом или сокращением
        let mut matched_exact_alias = None;
        for alias in &page.aliases {
            let alias_low = alias.trim().to_lowercase().replace('ё', "е");
            if !alias_low.is_empty()
                && (q_folded.contains(&alias_low)
                    || norm_query
                        .tokens
                        .iter()
                        .any(|t| t.original.to_lowercase().replace('ё', "е") == alias_low))
            {
                matched_exact_alias = Some(alias.clone());
                break;
            }
        }
        if let Some(alias) = matched_exact_alias {
            matches.push((
                pid,
                SelectionReason::ExactAliasMatch {
                    matched_alias: alias,
                },
                250,
            ));
            continue;
        }

        // 3. Нечёткое сопоставление (`strsim::jaro_winkler`) для опечаток в алиасах/сущностях (>= 4 символов)
        let mut best_fuzzy: Option<(String, f64)> = None;
        for candidate in page
            .aliases
            .iter()
            .map(|a| a.as_str())
            .chain(std::iter::once(page.title.as_str()))
        {
            let cand_low = candidate.trim().to_lowercase().replace('ё', "е");
            if cand_low.chars().count() < 4 {
                continue;
            }
            for &qw in &query_words {
                let qw_low = qw.to_lowercase().replace('ё', "е");
                if qw_low.chars().count() < 4 {
                    continue;
                }
                let sim = jaro_winkler(&cand_low, &qw_low);
                if sim >= fuzzy_threshold {
                    if best_fuzzy.as_ref().map_or(true, |(_, best)| sim > *best) {
                        best_fuzzy = Some((candidate.to_string(), sim));
                    }
                }
            }
        }

        if let Some((alias, sim)) = best_fuzzy {
            let score_milli = (sim * 1000.0) as u32;
            matches.push((
                pid,
                SelectionReason::FuzzyAliasMatch {
                    matched_alias: alias,
                    score_milli,
                },
                1500 - (score_milli as i64),
            ));
        }
    }

    matches.sort_by(|a, b| a.2.cmp(&b.2));
    matches
}

fn list_best_sections_for_page(
    conn: &Connection,
    page: &Page,
    revision_id: RevisionId,
    norm_query: &NormalizedTextOutput,
    normalizer: &RussianNormalizer,
) -> Result<Vec<String>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT section_id, section_heading, original_text, normalized_text
         FROM wiki_indexed_sections
         WHERE page_id = ?1 AND revision_id = ?2
         ORDER BY section_ordinal ASC",
    )?;
    let rows = stmt.query_map(
        params![page.page_id.to_string(), revision_id.to_string()],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    )?;

    let mut scored: Vec<(i64, String)> = Vec::new();
    for r in rows {
        let (sec_id, heading, orig, norm_txt) = r?;
        let overlap = score_section_against_query(
            &page.title,
            &page.slug,
            &page.aliases,
            &heading,
            &orig,
            &norm_txt,
            norm_query,
        );
        if overlap > 0 {
            scored.push((-overlap, sec_id));
        }
    }
    drop(stmt);

    // Если страница ещё не была в `wiki_indexed_sections` (отстающий индекс), разбираем ревизию на лету
    if scored.is_empty() {
        if let Some(rev) = get_page_revision(conn, revision_id)? {
            let parsed = split_markdown_into_sections(&rev.title, &page.slug, &rev.markdown_body);
            for sec in parsed {
                let sec_norm = normalizer.normalize(&sec.original_text);
                let overlap = score_section_against_query(
                    &page.title,
                    &page.slug,
                    &page.aliases,
                    &sec.section_heading,
                    &sec.original_text,
                    &sec_norm.normalized_text,
                    norm_query,
                );
                if overlap > 0 {
                    let sec_id = format!("{}:{}:{}", page.page_id, revision_id, sec.section_ordinal);
                    scored.push((-overlap, sec_id));
                }
            }
        }
    }

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(scored.into_iter().take(2).map(|(_, id)| id).collect())
}

fn score_section_against_query(
    page_title: &str,
    page_slug: &str,
    aliases: &[String],
    heading: &str,
    orig_text: &str,
    norm_text: &str,
    norm_query: &NormalizedTextOutput,
) -> i64 {
    let orig_low = orig_text.to_lowercase().replace('ё', "е");
    let head_low = heading.to_lowercase().replace('ё', "е");
    let title_low = page_title.to_lowercase().replace('ё', "е");
    let slug_low = page_slug.to_lowercase();
    let aliases_low = aliases.join(" ").to_lowercase().replace('ё', "е");

    let mut score = 0i64;

    // 1. Защищённые сегменты (пути Windows, версии, команды) должны совпадать точно
    for lit in &norm_query.protected_literals {
        if orig_low.contains(lit) || head_low.contains(lit) || title_low.contains(lit) {
            score += 50;
        }
    }

    // 2. Обычные токены и стеммы
    for tok in &norm_query.tokens {
        if tok.normalized.chars().count() < 2 && tok.protected.is_none() {
            continue;
        }
        if head_low.contains(&tok.normalized) {
            score += 20;
        }
        if norm_text.contains(&tok.normalized) || orig_low.contains(&tok.normalized) {
            score += 12;
        } else if title_low.contains(&tok.normalized)
            || slug_low.contains(&tok.normalized)
            || aliases_low.contains(&tok.normalized)
        {
            score += 6;
        }
    }

    score
}

fn expand_graph_bounded(
    conn: &Connection,
    pages_by_id: &HashMap<PageId, Page>,
    seed_pages: &[PageId],
    norm_query: &NormalizedTextOutput,
    normalizer: &RussianNormalizer,
    config: &RetrievalConfig,
) -> Result<
    (
        Vec<(String, PageId, RevisionId, SelectionReason, i64)>,
        usize,
        usize,
    ),
    StorageError,
> {
    if seed_pages.is_empty() || config.max_graph_hops_default == 0 {
        return Ok((Vec::new(), 0, 0));
    }

    let graph_start = Instant::now();
    let mut visited_pages: BTreeSet<PageId> = seed_pages.iter().copied().collect();
    let mut queue: VecDeque<(PageId, u8, Option<String>)> = seed_pages
        .iter()
        .copied()
        .map(|pid| (pid, 0u8, None))
        .collect();

    let mut expanded = Vec::new();
    let mut edges_traversed = 0usize;

    while let Some((current_pid, hop, _gap_ctx)) = queue.pop_front() {
        if graph_start.elapsed().as_millis() as u64 >= config.max_graph_time_ms {
            break;
        }
        if visited_pages.len() >= config.max_graph_nodes
            || edges_traversed >= config.max_graph_edges
        {
            break;
        }

        let neighbors = list_allowed_page_neighbors(conn, current_pid)?;
        for (neighbor_pid, rel_type) in neighbors {
            if edges_traversed >= config.max_graph_edges {
                break;
            }
            edges_traversed += 1;

            if visited_pages.contains(&neighbor_pid) {
                continue;
            }
            let Some(neighbor_page) = pages_by_id.get(&neighbor_pid) else {
                continue;
            };
            let Some(rev_id) = neighbor_page.current_revision_id else {
                continue;
            };

            let next_hop = hop + 1;
            let selection_reason = if next_hop == 1 {
                SelectionReason::GraphExpansionHop1 {
                    via_page: current_pid,
                    relation: rel_type,
                }
            } else if next_hop == 2 && config.allow_second_hop_on_gap {
                // Второй переход разрешён только для обозначенного пробела (например, цепочка DependsOn / SupportedBy)
                if !matches!(
                    rel_type,
                    RelationType::DependsOn
                        | RelationType::SupportedBy
                        | RelationType::DescribesProcedure
                ) {
                    continue;
                }
                SelectionReason::GraphExpansionHop2Gap {
                    via_page: current_pid,
                    relation: rel_type,
                    gap_reason: format!(
                        "unresolved transitive dependency ({:?}) from {}",
                        rel_type, current_pid
                    ),
                }
            } else {
                continue;
            };

            visited_pages.insert(neighbor_pid);

            let best_secs =
                list_best_sections_for_page(conn, neighbor_page, rev_id, norm_query, normalizer)?;
            let chosen_sec = if let Some(first) = best_secs.into_iter().next() {
                first
            } else {
                format!("{}:{}:0", neighbor_pid, rev_id)
            };

            let score = 25_000 + (next_hop as i64) * 2_000;
            expanded.push((chosen_sec, neighbor_pid, rev_id, selection_reason, score));

            // Если у найденного на 1-м переходе соседа связь DependsOn/SupportedBy, разрешаем проверить 2-й переход как пробел
            if next_hop == 1
                && config.allow_second_hop_on_gap
                && matches!(
                    rel_type,
                    RelationType::DependsOn | RelationType::SupportedBy
                )
            {
                queue.push_back((
                    neighbor_pid,
                    1,
                    Some(format!("dependency gap via {}", neighbor_pid)),
                ));
            }
        }
    }

    let nodes_visited = visited_pages.len();
    Ok((expanded, nodes_visited, edges_traversed))
}

fn list_allowed_page_neighbors(
    conn: &Connection,
    page_id: PageId,
) -> Result<Vec<(PageId, RelationType)>, StorageError> {
    let pid_str = page_id.to_string();
    let mut stmt = conn.prepare(
        "SELECT relation_type, source_kind, source_id, target_kind, target_id
         FROM wiki_relations
         WHERE (source_kind = 'page' AND source_id = ?1)
            OR (target_kind = 'page' AND target_id = ?1)
         ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map([&pid_str], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (rtype_str, sk, sid, tk, tid) = row?;
        if sk != "page" || tk != "page" {
            continue;
        }
        let Some(rel_type) = crate::wiki::provenance::relation_type_from_str(&rtype_str) else {
            continue;
        };
        let other_str = if sid == pid_str { tid } else { sid };
        if let Ok(other_pid) = PageId::parse_str(&other_str) {
            out.push((other_pid, rel_type));
        }
    }
    Ok(out)
}

fn build_context_item_for_section(
    conn: &Connection,
    page: &Page,
    revision_id: RevisionId,
    section_id: &str,
    reason_selected: SelectionReason,
    norm_query: &NormalizedTextOutput,
    exclude_superseded: bool,
) -> Result<Option<ContextItem>, StorageError> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT section_heading, original_text, token_estimate
             FROM wiki_indexed_sections
             WHERE section_id = ?1",
            [section_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let (section_heading, raw_section_text, token_estimate) = if let Some((h, t, tok)) = row {
        (h, t, tok.max(1) as u32)
    } else {
        // Fallback для отстающей страницы, ещё не записанной в `wiki_indexed_sections`
        let Some(rev) = get_page_revision(conn, revision_id)? else {
            return Ok(None);
        };
        let parsed = split_markdown_into_sections(&rev.title, &page.slug, &rev.markdown_body);
        let ordinal = section_id
            .rsplit(':')
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let Some(sec) = parsed.into_iter().find(|s| s.section_ordinal == ordinal) else {
            return Ok(None);
        };
        let est = estimate_section_tokens_fast(&sec.original_text);
        (sec.section_heading, sec.original_text, est)
    };

    let claims = list_claims_for_page(conn, page.page_id)?;
    let (matching_claims, active_claims, superseded_claims, newer_by_old) =
        partition_claims_for_section(&claims, &raw_section_text);

    // Если все утверждения страницы/раздела помечены Superseded, а пользователь не просил историю замен:
    // не включаем чисто устаревший раздел (либо оставляем только актуальные утверждения).
    if exclude_superseded && active_claims.is_empty() && !superseded_claims.is_empty() {
        return Ok(None);
    }

    // Если в запросе есть защищённые сегменты (например, конкретная версия или путь Windows),
    // отсекаем нерелевантные включения, у которых вообще нет лексического пересечения с запросом
    // (кроме явно добавленных по графу зависимостей).
    if !matches!(
        reason_selected,
        SelectionReason::GraphExpansionHop1 { .. } | SelectionReason::GraphExpansionHop2Gap { .. }
    ) && !has_meaningful_query_overlap(page, &section_heading, &raw_section_text, &active_claims, norm_query)
    {
        return Ok(None);
    }

    let mut claim_ids = Vec::new();
    let mut fragment_ids = BTreeSet::new();
    let mut source_ids = BTreeSet::new();
    let mut overall_verification = VerificationState::Supported;
    let mut overall_freshness = if page.is_stale_summary {
        FreshnessStatus::Stale
    } else {
        FreshnessStatus::Current
    };
    let mut is_superseded = false;
    let mut superseded_by = None;

    let relevant_claims = if !active_claims.is_empty() || !exclude_superseded {
        &matching_claims
    } else {
        &active_claims
    };

    if relevant_claims.is_empty() {
        overall_verification = VerificationState::Unverified;
    }

    for c in relevant_claims {
        if exclude_superseded && c.freshness_status == FreshnessStatus::Superseded {
            continue;
        }
        claim_ids.push(c.claim_id);

        if c.freshness_status == FreshnessStatus::Superseded {
            is_superseded = true;
            superseded_by = newer_by_old.get(&c.claim_id).copied();
            overall_freshness = FreshnessStatus::Superseded;
        } else if c.freshness_status == FreshnessStatus::Stale
            && overall_freshness == FreshnessStatus::Current
        {
            overall_freshness = FreshnessStatus::Stale;
        }

        overall_verification =
            combine_verification_state(overall_verification, c.verification_status);

        let (fids, sids) = load_claim_provenance_ids(conn, c.claim_id)?;
        fragment_ids.extend(fids);
        source_ids.extend(sids);
    }

    // Формируем текст фрагмента: если на странице были заменённые утверждения,
    // никогда не маскируем неактуальное решение под актуальное (критерий Этапа 3 п. 7).
    let mut final_fragment = format!("### {} — {}\n{}", page.title, section_heading, raw_section_text);
    if page.is_stale_summary {
        final_fragment = format!("[STALE SUMMARY / ТРЕБУЕТ ПЕРЕСБОРКИ]\n{final_fragment}");
    }
    if is_superseded {
        final_fragment = format!(
            "[SUPERSEDED / ЗАМЕНЁННОЕ РЕШЕНИЕ{}]\n{}",
            superseded_by
                .map(|id| format!(" -> {id}"))
                .unwrap_or_default(),
            final_fragment
        );
    } else if !superseded_claims.is_empty() && !active_claims.is_empty() {
        // Если в теле раздела упоминается старое заменённое утверждение, прикладываем явный список актуальных утверждений
        let active_summary = active_claims
            .iter()
            .map(|c| format!("- [CURRENT/{:?}] {}", c.verification_status, c.text))
            .collect::<Vec<_>>()
            .join("\n");
        final_fragment = format!("{final_fragment}\nАктуальные утверждения:\n{active_summary}");
    }

    let token_cost = estimate_section_tokens_fast(&final_fragment).max(token_estimate);

    Ok(Some(ContextItem {
        page_id: page.page_id,
        revision: revision_id,
        fragment: final_fragment,
        provenance: ContextProvenance {
            page_slug: page.slug.clone(),
            page_title: page.title.clone(),
            section_id: section_id.to_string(),
            section_heading,
            claim_ids,
            source_ids: source_ids.into_iter().collect(),
            fragment_ids: fragment_ids.into_iter().collect(),
            verification_state: overall_verification,
            is_superseded,
            superseded_by,
            is_stale_summary: page.is_stale_summary,
        },
        freshness: overall_freshness,
        reason_selected,
        token_cost,
    }))
}

fn partition_claims_for_section<'a>(
    claims: &'a [Claim],
    section_text: &str,
) -> (
    Vec<&'a Claim>,
    Vec<&'a Claim>,
    Vec<&'a Claim>,
    HashMap<ClaimId, ClaimId>,
) {
    let mut newer_by_old = HashMap::new();
    for c in claims {
        if let Some(old_id) = c.supersedes_claim_id {
            newer_by_old.insert(old_id, c.claim_id);
        }
    }

    let sec_low = section_text.to_lowercase().replace('ё', "е");
    let mut matching: Vec<&'a Claim> = claims
        .iter()
        .filter(|c| {
            let subj_low = c.subject.to_lowercase().replace('ё', "е");
            let text_low = c.text.to_lowercase().replace('ё', "е");
            sec_low.contains(&subj_low) || sec_low.contains(&text_low)
        })
        .collect();

    if matching.is_empty() {
        matching = claims.iter().collect();
    }

    let active = matching
        .iter()
        .copied()
        .filter(|c| c.freshness_status != FreshnessStatus::Superseded)
        .collect();
    let superseded = matching
        .iter()
        .copied()
        .filter(|c| c.freshness_status == FreshnessStatus::Superseded)
        .collect();

    (matching, active, superseded, newer_by_old)
}

fn has_meaningful_query_overlap(
    page: &Page,
    heading: &str,
    section_text: &str,
    active_claims: &[&Claim],
    norm_query: &NormalizedTextOutput,
) -> bool {
    let combined = format!(
        "{} {} {} {} {} {}",
        page.title,
        page.slug,
        page.aliases.join(" "),
        heading,
        section_text,
        active_claims
            .iter()
            .map(|c| format!("{} {} {}", c.subject, c.scope, c.text))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let norm_doc = RussianNormalizer::new().normalize(&combined);

    // Если в запросе есть защищённый литерал (версия, путь Windows, модель), требуем его совпадения
    // или хотя бы двух значимых смысловых токенов
    if !norm_query.protected_literals.is_empty() {
        let protected_matched = norm_query.protected_literals.iter().any(|lit| {
            norm_doc.folded_original.contains(lit) || norm_doc.protected_literals.contains(lit)
        });
        if protected_matched {
            return true;
        }
    }

    let significant_query_tokens: Vec<&str> = norm_query
        .tokens
        .iter()
        .filter(|t| !t.is_negation && t.normalized.chars().count() >= 3)
        .map(|t| t.normalized.as_str())
        .collect();

    if significant_query_tokens.is_empty() {
        return false;
    }

    let matched_count = significant_query_tokens
        .iter()
        .filter(|&&qt| {
            norm_doc.tokens.iter().any(|dt| dt.normalized == qt)
                || norm_doc.folded_original.contains(qt)
        })
        .count();

    matched_count > 0
}

fn combine_verification_state(a: VerificationState, b: VerificationState) -> VerificationState {
    use VerificationState::*;
    match (a, b) {
        (Disputed, _) | (_, Disputed) => Disputed,
        (Unverified, _) | (_, Unverified) => Unverified,
        (Assumption, _) | (_, Assumption) => Assumption,
        (Supported, Supported) => Supported,
    }
}

fn load_claim_provenance_ids(
    conn: &Connection,
    claim_id: ClaimId,
) -> Result<(Vec<FragmentId>, Vec<SourceId>), StorageError> {
    let mut stmt = conn.prepare(
        "SELECT e.fragment_id, s.source_id
         FROM wiki_claim_evidence e
         JOIN wiki_source_fragments f ON f.fragment_id = e.fragment_id
         JOIN wiki_source_snapshots s ON s.snapshot_id = f.snapshot_id
         WHERE e.claim_id = ?1",
    )?;
    let rows = stmt.query_map([claim_id.to_string()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;

    let mut fids = Vec::new();
    let mut sids = Vec::new();
    for r in rows {
        let (f_str, s_str) = r?;
        if let Ok(fid) = FragmentId::parse_str(&f_str) {
            fids.push(fid);
        }
        if let Ok(sid) = SourceId::parse_str(&s_str) {
            sids.push(sid);
        }
    }
    Ok((fids, sids))
}

fn query_asks_for_history_or_superseded(norm_query: &NormalizedTextOutput) -> bool {
    let q = &norm_query.folded_original;
    q.contains("раньше")
        || q.contains("истори")
        || q.contains("замен")
        || q.contains("устарев")
        || q.contains("предыдущ")
        || q.contains("прошл")
        || q.contains("superseded")
}

/// Высокоуровневый сервис извлечения памяти Wiki (`WikiRetriever`).
#[derive(Clone)]
pub struct WikiRetriever {
    storage: crate::storage::db::StorageDb,
    config: RetrievalConfig,
    normalizer: RussianNormalizer,
    semantic: Option<Arc<dyn SemanticIndex>>,
    query_cache: Arc<QueryEmbeddingCache>,
}

impl WikiRetriever {
    pub fn new(
        storage: crate::storage::db::StorageDb,
        config: RetrievalConfig,
        semantic: Option<Arc<dyn SemanticIndex>>,
    ) -> Self {
        Self {
            storage,
            config,
            normalizer: RussianNormalizer::new(),
            semantic,
            query_cache: Arc::new(QueryEmbeddingCache::new(256)),
        }
    }

    pub fn config(&self) -> &RetrievalConfig {
        &self.config
    }

    pub fn normalizer(&self) -> &RussianNormalizer {
        &self.normalizer
    }

    /// Синхронизирует FTS5-индекс разделов конкретной страницы.
    pub async fn sync_page_fts_index(&self, page_id: PageId) -> Result<usize, StorageError> {
        let normalizer = self.normalizer.clone();
        self.storage
            .execute_write(move |tx| sync_page_fts_index_tx(tx, page_id, &normalizer))
            .await
    }

    /// Проверяет и синхронно доиндексирует все принятые ревизии страниц, отстающие в `wiki_fts_index_state`.
    pub async fn ensure_all_accepted_pages_indexed(&self) -> Result<IndexLagStatus, StorageError> {
        let normalizer = self.normalizer.clone();
        self.storage
            .execute_write(move |tx| catch_up_fts_index_tx(tx, &normalizer))
            .await
    }

    /// Основной метод поиска памяти для сборки контекста (синхронизирует отставание индекса при необходимости,
    /// затем выполняет поиск на reader-пуле).
    pub async fn retrieve(
        &self,
        query: &str,
        token_budget: Option<u32>,
    ) -> Result<ContextCandidates, StorageError> {
        let lag_status = self.ensure_all_accepted_pages_indexed().await?;
        let query_owned = query.to_string();
        let config = self.config.clone();
        let normalizer = self.normalizer.clone();
        let semantic = self.semantic.clone();
        let query_cache = self.query_cache.clone();

        let mut res = self
            .storage
            .execute_read(move |conn| {
                retrieve_from_conn(
                    conn,
                    &query_owned,
                    &config,
                    &normalizer,
                    semantic.as_deref(),
                    Some(query_cache.as_ref()),
                    token_budget,
                    None,
                )
            })
            .await?;

        if matches!(lag_status, IndexLagStatus::CaughtUpSynchronously { .. }) {
            res.index_lag = lag_status;
        }
        Ok(res)
    }

    /// Чисто read-only поиск кандидатов памяти (для partial-транскрипта голоса на Этапе 8:
    /// никогда не захватывает writer SQLite и не вызывает LLM).
    pub async fn retrieve_candidates_readonly(
        &self,
        partial_query: &str,
        max_items: usize,
    ) -> Result<ContextCandidates, StorageError> {
        let query_owned = partial_query.to_string();
        let config = self.config.clone();
        let normalizer = self.normalizer.clone();
        let semantic = self.semantic.clone();
        let query_cache = self.query_cache.clone();

        self.storage
            .execute_read(move |conn| {
                retrieve_from_conn(
                    conn,
                    &query_owned,
                    &config,
                    &normalizer,
                    semantic.as_deref(),
                    Some(query_cache.as_ref()),
                    None,
                    Some(max_items),
                )
            })
            .await
    }
}