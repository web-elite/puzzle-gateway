-- Puzzle Gateway initial schema (SQLite dialect).
--
-- Conventions
--  * ids are UUIDv4 text; timestamps are RFC3339 UTC text (sortable, readable).
--  * booleans are INTEGER 0/1.
--  * user-owned rows always carry user_id so isolation is enforced by the
--    adapter's WHERE clauses, not by the caller.
--  * secrets never appear in this schema: only ciphertext envelopes created by
--    puzzle-vault are stored (credentials.ciphertext).

CREATE TABLE IF NOT EXISTS users (
    id            TEXT PRIMARY KEY,
    email         TEXT NOT NULL UNIQUE,
    display_name  TEXT NOT NULL,
    role          TEXT NOT NULL DEFAULT 'member',
    created_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS providers (
    id            TEXT PRIMARY KEY,
    slug          TEXT NOT NULL UNIQUE,
    display_name  TEXT NOT NULL,
    kind          TEXT NOT NULL,
    base_url      TEXT NOT NULL,
    enabled       INTEGER NOT NULL DEFAULT 1,
    builtin       INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS accounts (
    id                TEXT PRIMARY KEY,
    user_id           TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider_id       TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
    label             TEXT NOT NULL,
    external_id       TEXT,
    status            TEXT NOT NULL DEFAULT 'unverified',
    enabled           INTEGER NOT NULL DEFAULT 1,
    priority          INTEGER NOT NULL DEFAULT 100,
    plan              TEXT,
    expires_at        TEXT,
    last_validated_at TEXT,
    last_error        TEXT,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    UNIQUE (user_id, provider_id, label)
);
CREATE INDEX IF NOT EXISTS idx_accounts_user ON accounts (user_id, provider_id);

CREATE TABLE IF NOT EXISTS credentials (
    id          TEXT PRIMARY KEY,
    account_id  TEXT NOT NULL UNIQUE REFERENCES accounts(id) ON DELETE CASCADE,
    scheme      TEXT NOT NULL,
    ciphertext  BLOB NOT NULL,
    aad         TEXT NOT NULL,
    key_version INTEGER NOT NULL DEFAULT 1,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS models (
    id               TEXT PRIMARY KEY,
    provider_id      TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
    upstream_id      TEXT NOT NULL,
    display_name     TEXT NOT NULL,
    context_window   INTEGER,
    max_output_tokens INTEGER,
    input_per_mtok   REAL,
    output_per_mtok  REAL,
    free_tier        INTEGER,
    capabilities     TEXT NOT NULL DEFAULT '{}',
    available        INTEGER NOT NULL DEFAULT 1,
    discovered_at    TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    UNIQUE (provider_id, upstream_id)
);
CREATE INDEX IF NOT EXISTS idx_models_provider ON models (provider_id);

-- Per-account model availability, filled by account validation/discovery.
CREATE TABLE IF NOT EXISTS account_models (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    model_id   TEXT NOT NULL REFERENCES models(id) ON DELETE CASCADE,
    available  INTEGER NOT NULL DEFAULT 1,
    checked_at TEXT NOT NULL,
    PRIMARY KEY (account_id, model_id)
);

CREATE TABLE IF NOT EXISTS quota_snapshots (
    id          TEXT PRIMARY KEY,
    account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    model_id    TEXT,
    kind        TEXT NOT NULL,
    total       REAL,
    remaining   REAL,
    used        REAL,
    unit        TEXT,
    resets_at   TEXT,
    source      TEXT NOT NULL,
    available   INTEGER NOT NULL DEFAULT 1,
    captured_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_quota_account ON quota_snapshots (account_id, captured_at DESC);

CREATE TABLE IF NOT EXISTS api_keys (
    id                   TEXT PRIMARY KEY,
    user_id              TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name                 TEXT NOT NULL,
    prefix               TEXT NOT NULL,
    hash                 TEXT NOT NULL UNIQUE,
    kind                 TEXT NOT NULL DEFAULT 'client',
    enabled              INTEGER NOT NULL DEFAULT 1,
    expires_at           TEXT,
    allowed_models       TEXT NOT NULL DEFAULT '[]',
    allowed_providers    TEXT NOT NULL DEFAULT '[]',
    requests_per_minute  INTEGER,
    token_budget         INTEGER,
    tokens_used          INTEGER NOT NULL DEFAULT 0,
    created_at           TEXT NOT NULL,
    last_used_at         TEXT
);
CREATE INDEX IF NOT EXISTS idx_api_keys_user ON api_keys (user_id);

CREATE TABLE IF NOT EXISTS routing_policies (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    mode       TEXT NOT NULL,
    config     TEXT NOT NULL DEFAULT '{}',
    is_default INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    UNIQUE (user_id, name)
);

CREATE TABLE IF NOT EXISTS model_chains (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    alias      TEXT NOT NULL,
    steps      TEXT NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    UNIQUE (user_id, alias)
);

CREATE TABLE IF NOT EXISTS request_logs (
    id                TEXT PRIMARY KEY,
    user_id           TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    api_key_id        TEXT,
    requested_model   TEXT NOT NULL,
    provider_id       TEXT,
    account_id        TEXT,
    model_id          TEXT,
    status            INTEGER NOT NULL,
    error_code        TEXT,
    duration_ms       INTEGER NOT NULL DEFAULT 0,
    prompt_tokens     INTEGER,
    completion_tokens INTEGER,
    retries           INTEGER NOT NULL DEFAULT 0,
    streamed          INTEGER NOT NULL DEFAULT 0,
    routing_reason    TEXT,
    created_at        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_request_logs_user_time ON request_logs (user_id, created_at DESC);

-- Aggregated counters. Empty string, never NULL, for the optional dimensions so
-- the composite primary key stays unique.
CREATE TABLE IF NOT EXISTS usage_daily (
    day               TEXT NOT NULL,
    user_id           TEXT NOT NULL,
    provider_id       TEXT NOT NULL DEFAULT '',
    account_id        TEXT NOT NULL DEFAULT '',
    model_id          TEXT NOT NULL DEFAULT '',
    requests          INTEGER NOT NULL DEFAULT 0,
    failures          INTEGER NOT NULL DEFAULT 0,
    prompt_tokens     INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day, user_id, provider_id, account_id, model_id)
);
CREATE INDEX IF NOT EXISTS idx_usage_daily_user ON usage_daily (user_id, day DESC);

CREATE TABLE IF NOT EXISTS browser_jobs (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,
    status     TEXT NOT NULL,
    target_url TEXT,
    progress   TEXT,
    result     TEXT,
    error      TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_browser_jobs_user ON browser_jobs (user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS user_settings (
    user_id       TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    theme         TEXT NOT NULL DEFAULT 'system',
    locale        TEXT NOT NULL DEFAULT 'en',
    timezone      TEXT NOT NULL DEFAULT 'UTC',
    routing_mode  TEXT NOT NULL DEFAULT 'priority',
    updated_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS audit_events (
    id         TEXT PRIMARY KEY,
    user_id    TEXT,
    action     TEXT NOT NULL,
    target     TEXT,
    detail     TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_time ON audit_events (created_at DESC);
