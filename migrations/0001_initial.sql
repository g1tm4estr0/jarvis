-- migrations/0001_initial.sql
-- Минимальная схема этапа 1A (без будущей Wiki-схемы этапа 2).

CREATE TABLE IF NOT EXISTS schema_metadata (
    version INTEGER PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    checksum_sha256 TEXT NOT NULL,
    applied_at TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS sessions (
    session_id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL,
    channel TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

-- Запрос: поиск активных/последних сессий пользователя по каналу
CREATE INDEX IF NOT EXISTS idx_sessions_user_updated
    ON sessions (user_id, channel, updated_at DESC);

CREATE TABLE IF NOT EXISTS requests (
    request_id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    channel TEXT NOT NULL,
    priority TEXT NOT NULL,
    state TEXT NOT NULL,
    source_kind TEXT NOT NULL,
    input_text TEXT NOT NULL,
    raw_text TEXT,
    response_text TEXT,
    error_message TEXT,
    revision INTEGER NOT NULL DEFAULT 1,
    received_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT,
    FOREIGN KEY (session_id) REFERENCES sessions (session_id) ON DELETE RESTRICT
) STRICT;

-- Запрос: выборка незавершённых запросов при восстановлении/shutdown и фильтрация по состоянию
CREATE INDEX IF NOT EXISTS idx_requests_state_updated
    ON requests (state, updated_at);

-- Запрос: история запросов внутри сессии в хронологическом порядке
CREATE INDEX IF NOT EXISTS idx_requests_session_received
    ON requests (session_id, received_at DESC);

CREATE TABLE IF NOT EXISTS operations (
    operation_id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    skill_name TEXT NOT NULL,
    args_json TEXT NOT NULL,
    args_hash TEXT NOT NULL,
    outcome TEXT,
    requires_approval INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT,
    FOREIGN KEY (request_id) REFERENCES requests (request_id) ON DELETE RESTRICT
) STRICT;

-- Запрос: получение всех операций, порождённых конкретным запросом
CREATE INDEX IF NOT EXISTS idx_operations_request
    ON operations (request_id, created_at);

-- Запрос: поиск незавершённых операций (outcome IS NULL) при восстановлении и graceful shutdown
CREATE INDEX IF NOT EXISTS idx_operations_pending
    ON operations (outcome, updated_at)
    WHERE outcome IS NULL;

CREATE TABLE IF NOT EXISTS operation_events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    operation_id TEXT NOT NULL,
    event_kind TEXT NOT NULL,
    details_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (operation_id) REFERENCES operations (operation_id) ON DELETE CASCADE
) STRICT;

-- Запрос: чтение хронологического журнала событий по operation_id
CREATE INDEX IF NOT EXISTS idx_operation_events_op_id
    ON operation_events (operation_id, event_id);

CREATE TABLE IF NOT EXISTS approvals (
    operation_id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL,
    nonce TEXT NOT NULL UNIQUE,
    summary TEXT NOT NULL,
    args_hash TEXT NOT NULL,
    status TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    decided_at TEXT,
    created_at TEXT NOT NULL,
    FOREIGN KEY (operation_id) REFERENCES operations (operation_id) ON DELETE CASCADE
) STRICT;

-- Запрос: поиск ожидающих подтверждений пользователя и очистка просроченных по expires_at
CREATE INDEX IF NOT EXISTS idx_approvals_status_expires
    ON approvals (status, expires_at);

-- Минимальная заглушка durable_jobs для этапа 1A (п. 7: job_id, owner, next_run_at, статус, payload).
-- Полная схема Job/JobRun и таблица запусков вводятся миграцией на этапе 6.
CREATE TABLE IF NOT EXISTS durable_jobs (
    job_id TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL,
    next_run_at TEXT NOT NULL,
    status TEXT NOT NULL,
    payload TEXT NOT NULL
) STRICT;

-- Запрос: выборка готовых к запуску заданий планировщиком по статусу и времени next_run_at
CREATE INDEX IF NOT EXISTS idx_durable_jobs_status_next_run
    ON durable_jobs (status, next_run_at);

CREATE TABLE IF NOT EXISTS outbox (
    outbox_id TEXT PRIMARY KEY NOT NULL,
    topic TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT NOT NULL,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

-- Запрос: выборка сообщений outbox со статусом 'pending', готовых к доставке к моменту next_attempt_at
CREATE INDEX IF NOT EXISTS idx_outbox_pending_schedule
    ON outbox (status, next_attempt_at, created_at)
    WHERE status = 'pending';