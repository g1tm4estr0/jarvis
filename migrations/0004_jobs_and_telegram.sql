-- migrations/0004_jobs_and_telegram.sql
-- Этап 6: Домен расписаний (jobs, job_runs, job_deliveries) и состояние адаптера Telegram (adapter_checkpoints, telegram_approval_callbacks).

CREATE TABLE IF NOT EXISTS adapter_checkpoints (
    adapter_name TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (adapter_name, key)
) STRICT;

CREATE TABLE IF NOT EXISTS jobs (
    job_id TEXT PRIMARY KEY NOT NULL,
    owner_user_id TEXT NOT NULL,
    title TEXT NOT NULL,
    action_kind TEXT NOT NULL,
    action_version INTEGER NOT NULL DEFAULT 1,
    action_payload_json TEXT NOT NULL,
    timezone_iana TEXT NOT NULL,
    local_rule_text TEXT NOT NULL,
    recurrence_json TEXT NOT NULL,
    next_run_at_utc INTEGER,
    misfire_policy_json TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'paused', 'completed', 'cancelled', 'failed')),
    approval_policy_json TEXT NOT NULL,
    created_at_utc INTEGER NOT NULL,
    updated_at_utc INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_jobs_status_next_run
    ON jobs (status, next_run_at_utc);

CREATE INDEX IF NOT EXISTS idx_jobs_owner
    ON jobs (owner_user_id, status);

CREATE TABLE IF NOT EXISTS job_runs (
    run_id TEXT PRIMARY KEY NOT NULL,
    job_id TEXT NOT NULL,
    scheduled_for_utc INTEGER NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 1,
    lease_owner TEXT,
    lease_expires_at_utc INTEGER,
    execution_state TEXT NOT NULL CHECK (
        execution_state IN (
            'leased',
            'executing',
            'awaiting_approval',
            'succeeded',
            'failed',
            'skipped_misfire',
            'unknown_outcome',
            'cancelled'
        )
    ),
    has_external_side_effect INTEGER NOT NULL DEFAULT 0 CHECK (has_external_side_effect IN (0, 1)),
    result_reference TEXT,
    error_message TEXT,
    started_at_utc INTEGER NOT NULL,
    finished_at_utc INTEGER,
    FOREIGN KEY (job_id) REFERENCES jobs(job_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS idx_job_runs_job_scheduled
    ON job_runs (job_id, scheduled_for_utc);

CREATE INDEX IF NOT EXISTS idx_job_runs_state_lease
    ON job_runs (execution_state, lease_expires_at_utc);

CREATE TABLE IF NOT EXISTS job_deliveries (
    job_id TEXT NOT NULL,
    scheduled_for_utc INTEGER NOT NULL,
    channel TEXT NOT NULL,
    run_id TEXT NOT NULL,
    provider_message_ref TEXT,
    delivered_at_utc INTEGER NOT NULL,
    PRIMARY KEY (job_id, scheduled_for_utc, channel),
    FOREIGN KEY (job_id) REFERENCES jobs(job_id) ON DELETE CASCADE
) STRICT;

CREATE TABLE IF NOT EXISTS telegram_approval_callbacks (
    callback_id TEXT PRIMARY KEY NOT NULL,
    operation_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    telegram_user_id INTEGER NOT NULL,
    telegram_chat_id INTEGER NOT NULL,
    telegram_message_id INTEGER,
    approval_nonce TEXT NOT NULL,
    expires_at_utc INTEGER NOT NULL,
    used_at_utc INTEGER,
    vote_applied TEXT CHECK (vote_applied IN ('approve', 'reject')),
    created_at_utc INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_tg_callbacks_operation
    ON telegram_approval_callbacks (operation_id);