-- migrations/0002_wiki_core.sql
-- Каноническая схема компилируемой Wiki (Этап 2A: 13 сущностей, происхождение, утверждения, связи, конвейер).

-- 1. Source (логический источник)
CREATE TABLE IF NOT EXISTS wiki_sources (
    source_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    origin_uri TEXT NOT NULL UNIQUE,
    title TEXT,
    privacy TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_wiki_sources_kind_privacy
    ON wiki_sources (kind, privacy);

-- 2. SourceSnapshot (неизменяемый слепок сырья с SHA-256)
CREATE TABLE IF NOT EXISTS wiki_source_snapshots (
    snapshot_id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    origin_uri TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    published_at TEXT,
    updated_at TEXT,
    content_hash TEXT NOT NULL,
    raw_content TEXT NOT NULL,
    parser_version TEXT NOT NULL,
    access_scope TEXT NOT NULL,
    privacy TEXT NOT NULL,
    contains_prompt_injection_signals INTEGER NOT NULL DEFAULT 0,
    is_redacted INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (source_id) REFERENCES wiki_sources (source_id) ON DELETE CASCADE
) STRICT;

-- Дедупликация снимков одного источника по content_hash и версии парсера
CREATE UNIQUE INDEX IF NOT EXISTS idx_wiki_snapshots_dedup
    ON wiki_source_snapshots (source_id, content_hash, parser_version);

-- 3. SourceFragment (точный фрагмент внутри снимка)
CREATE TABLE IF NOT EXISTS wiki_source_fragments (
    fragment_id TEXT PRIMARY KEY NOT NULL,
    snapshot_id TEXT NOT NULL,
    exact_text TEXT NOT NULL,
    byte_start INTEGER NOT NULL,
    byte_end INTEGER NOT NULL,
    section_anchor TEXT,
    fragment_hash TEXT NOT NULL,
    FOREIGN KEY (snapshot_id) REFERENCES wiki_source_snapshots (snapshot_id) ON DELETE CASCADE
) STRICT;

-- Дедупликация фрагментов внутри одного снимка
CREATE UNIQUE INDEX IF NOT EXISTS idx_wiki_fragments_dedup
    ON wiki_source_fragments (snapshot_id, byte_start, byte_end, fragment_hash);

-- 4. Page (логическая страница со стабильным page_id)
CREATE TABLE IF NOT EXISTS wiki_pages (
    page_id TEXT PRIMARY KEY NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    aliases_json TEXT NOT NULL DEFAULT '[]',
    is_summary_page INTEGER NOT NULL DEFAULT 0,
    is_stale_summary INTEGER NOT NULL DEFAULT 0,
    current_revision_id TEXT,
    current_revision_number INTEGER NOT NULL DEFAULT 0,
    markdown_rel_path TEXT NOT NULL UNIQUE,
    last_exported_hash TEXT,
    privacy TEXT NOT NULL,
    is_deleted INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

-- Таблица точных алиасов для быстрого детерминированного поиска затронутых страниц (Стадия 3)
CREATE TABLE IF NOT EXISTS wiki_page_aliases (
    alias_lower TEXT PRIMARY KEY NOT NULL,
    page_id TEXT NOT NULL,
    original_alias TEXT NOT NULL,
    FOREIGN KEY (page_id) REFERENCES wiki_pages (page_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS idx_wiki_page_aliases_page
    ON wiki_page_aliases (page_id);

-- 5. PageRevision (принятые и кандидатные ревизии страницы)
CREATE TABLE IF NOT EXISTS wiki_page_revisions (
    revision_id TEXT PRIMARY KEY NOT NULL,
    page_id TEXT NOT NULL,
    revision_number INTEGER NOT NULL,
    base_revision_number INTEGER,
    title TEXT NOT NULL,
    markdown_body TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    accepted INTEGER NOT NULL DEFAULT 1,
    created_by_job_id TEXT,
    created_at TEXT NOT NULL,
    FOREIGN KEY (page_id) REFERENCES wiki_pages (page_id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_wiki_page_revisions_unique_num
    ON wiki_page_revisions (page_id, revision_number)
    WHERE accepted = 1;

-- 6. Claim (утверждения с двумя раздельными осями: verification_status и freshness_status)
CREATE TABLE IF NOT EXISTS wiki_claims (
    claim_id TEXT PRIMARY KEY NOT NULL,
    page_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    text TEXT NOT NULL,
    subject TEXT NOT NULL,
    scope TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    valid_from TEXT,
    valid_to TEXT,
    provenance_summary TEXT NOT NULL,
    supersedes_claim_id TEXT,
    verification_status TEXT NOT NULL,
    verification_basis_json TEXT NOT NULL,
    freshness_status TEXT NOT NULL,
    produced_by_llm INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (page_id) REFERENCES wiki_pages (page_id) ON DELETE CASCADE,
    FOREIGN KEY (revision_id) REFERENCES wiki_page_revisions (revision_id) ON DELETE CASCADE,
    FOREIGN KEY (supersedes_claim_id) REFERENCES wiki_claims (claim_id) ON DELETE SET NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_wiki_claims_page_freshness
    ON wiki_claims (page_id, freshness_status, verification_status);

-- 7. ClaimEvidence (связь Claim <-> SourceFragment)
CREATE TABLE IF NOT EXISTS wiki_claim_evidence (
    evidence_id TEXT PRIMARY KEY NOT NULL,
    claim_id TEXT NOT NULL,
    fragment_id TEXT NOT NULL,
    role TEXT NOT NULL,
    method TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (claim_id) REFERENCES wiki_claims (claim_id) ON DELETE CASCADE,
    FOREIGN KEY (fragment_id) REFERENCES wiki_source_fragments (fragment_id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_wiki_claim_evidence_unique
    ON wiki_claim_evidence (claim_id, fragment_id, role);

-- 8. Relation (связи между страницами или утверждениями без неконтролируемых дублей)
CREATE TABLE IF NOT EXISTS wiki_relations (
    relation_id TEXT PRIMARY KEY NOT NULL,
    relation_type TEXT NOT NULL,
    source_kind TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_wiki_relations_unique
    ON wiki_relations (relation_type, source_kind, source_id, target_kind, target_id);

-- 9. CompilationJob (задание возобновляемого конвейера)
CREATE TABLE IF NOT EXISTS wiki_compilation_jobs (
    job_id TEXT PRIMARY KEY NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL,
    current_stage INTEGER NOT NULL,
    source_snapshot_id TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

-- 10. CompilationCheckpoint (чекпоинт завершённой стадии конвейера)
CREATE TABLE IF NOT EXISTS wiki_compilation_checkpoints (
    checkpoint_id TEXT PRIMARY KEY NOT NULL,
    job_id TEXT NOT NULL,
    stage INTEGER NOT NULL,
    step_idempotency_key TEXT NOT NULL UNIQUE,
    input_versions_json TEXT NOT NULL,
    stage_output_json TEXT NOT NULL,
    completed_at TEXT NOT NULL,
    FOREIGN KEY (job_id) REFERENCES wiki_compilation_jobs (job_id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_wiki_checkpoints_job_stage
    ON wiki_compilation_checkpoints (job_id, stage);

-- 11. SummaryDependency (зависимости материализованных сводок от конкретных ревизий страниц)
CREATE TABLE IF NOT EXISTS wiki_summary_dependencies (
    dependency_id TEXT PRIMARY KEY NOT NULL,
    summary_page_id TEXT NOT NULL,
    summary_revision_number INTEGER NOT NULL,
    source_page_id TEXT NOT NULL,
    required_source_revision_number INTEGER NOT NULL,
    is_stale INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (summary_page_id) REFERENCES wiki_pages (page_id) ON DELETE CASCADE,
    FOREIGN KEY (source_page_id) REFERENCES wiki_pages (page_id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_wiki_summary_deps_unique
    ON wiki_summary_dependencies (summary_page_id, source_page_id);

CREATE INDEX IF NOT EXISTS idx_wiki_summary_deps_by_source
    ON wiki_summary_dependencies (source_page_id, is_stale);

-- 12. MarkdownImport (журнал импорта ручных правок Markdown)
CREATE TABLE IF NOT EXISTS wiki_markdown_imports (
    import_id TEXT PRIMARY KEY NOT NULL,
    page_id TEXT NOT NULL,
    file_rel_path TEXT NOT NULL,
    observed_file_hash TEXT NOT NULL,
    base_revision_number INTEGER,
    candidate_revision_id TEXT,
    status TEXT NOT NULL,
    imported_at TEXT NOT NULL,
    FOREIGN KEY (page_id) REFERENCES wiki_pages (page_id) ON DELETE CASCADE
) STRICT;

-- 13. SyncConflict (конфликты базовой ревизии и конкурентных ручных правок на диске)
CREATE TABLE IF NOT EXISTS wiki_sync_conflicts (
    conflict_id TEXT PRIMARY KEY NOT NULL,
    page_id TEXT NOT NULL,
    expected_base_revision INTEGER NOT NULL,
    actual_db_revision INTEGER NOT NULL,
    local_disk_hash TEXT,
    conflict_reason TEXT NOT NULL,
    competing_markdown TEXT NOT NULL,
    resolved INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    FOREIGN KEY (page_id) REFERENCES wiki_pages (page_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS idx_wiki_sync_conflicts_page_unresolved
    ON wiki_sync_conflicts (page_id, resolved);