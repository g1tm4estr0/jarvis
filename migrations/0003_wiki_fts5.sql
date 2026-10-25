-- migrations/0003_wiki_fts5.sql
-- Этап 3: локальный индекс FTS5 по разделам принятых ревизий Wiki,
-- отслеживание indexed_revision_id (отставание индекса) и метаданные/векторы
-- опционального семантического поиска с контролем версии модели и размерности.

CREATE TABLE IF NOT EXISTS wiki_fts_index_state (
    page_id TEXT PRIMARY KEY REFERENCES wiki_pages(page_id) ON DELETE CASCADE,
    indexed_revision_id TEXT NOT NULL REFERENCES wiki_page_revisions(revision_id) ON DELETE CASCADE,
    normalizer_version TEXT NOT NULL,
    section_count INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_wiki_fts_index_state_revision
    ON wiki_fts_index_state(indexed_revision_id);

CREATE TABLE IF NOT EXISTS wiki_indexed_sections (
    section_id TEXT PRIMARY KEY,
    page_id TEXT NOT NULL REFERENCES wiki_pages(page_id) ON DELETE CASCADE,
    revision_id TEXT NOT NULL REFERENCES wiki_page_revisions(revision_id) ON DELETE CASCADE,
    section_ordinal INTEGER NOT NULL,
    section_heading TEXT NOT NULL,
    section_metadata TEXT NOT NULL,
    original_text TEXT NOT NULL,
    normalized_text TEXT NOT NULL,
    token_estimate INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_wiki_indexed_sections_page_rev
    ON wiki_indexed_sections(page_id, revision_id, section_ordinal);

-- Внимание: порядок индексируемых колонок в wiki_sections_fts фиксирован и используется
-- в функции bm25(wiki_sections_fts, w_title, w_aliases, w_heading, w_meta, w_orig, w_norm):
--   0: section_id (UNINDEXED)
--   1: page_id (UNINDEXED)
--   2: revision_id (UNINDEXED)
--   3: title
--   4: aliases
--   5: section_heading
--   6: section_metadata
--   7: original_text
--   8: normalized_text
CREATE VIRTUAL TABLE IF NOT EXISTS wiki_sections_fts USING fts5(
    section_id UNINDEXED,
    page_id UNINDEXED,
    revision_id UNINDEXED,
    title,
    aliases,
    section_heading,
    section_metadata,
    original_text,
    normalized_text,
    tokenize = 'unicode61 remove_diacritics 0'
);

CREATE TABLE IF NOT EXISTS wiki_semantic_index_meta (
    index_id INTEGER PRIMARY KEY CHECK (index_id = 1),
    model_name TEXT NOT NULL,
    model_version TEXT NOT NULL,
    dimensions INTEGER NOT NULL CHECK (dimensions > 0),
    normalizer_version TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS wiki_semantic_vectors (
    section_id TEXT PRIMARY KEY REFERENCES wiki_indexed_sections(section_id) ON DELETE CASCADE,
    page_id TEXT NOT NULL REFERENCES wiki_pages(page_id) ON DELETE CASCADE,
    revision_id TEXT NOT NULL REFERENCES wiki_page_revisions(revision_id) ON DELETE CASCADE,
    model_name TEXT NOT NULL,
    model_version TEXT NOT NULL,
    dimensions INTEGER NOT NULL CHECK (dimensions > 0),
    vector_f32_le BLOB NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_wiki_semantic_vectors_page_rev
    ON wiki_semantic_vectors(page_id, revision_id);