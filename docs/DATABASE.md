# Database

SQLite and PostgreSQL adapters implement the same `Repository` port. Select the
backend with `PUZZLE_DB_URL`; SQLite URLs use `sqlite://` and PostgreSQL URLs use
`postgres://` or `postgresql://`. PostgreSQL migrations live in
`crates/puzzle-storage/postgres-migrations/` and CI runs them against PostgreSQL 16.

## Conventions

- **Ids**: UUIDv4 as `TEXT`. No auto-increment integers, so ids can be generated
  by any node.
- **Timestamps**: RFC3339 UTC as `TEXT` (`2026-12-03T13:14:43.590Z`). Sortable,
  readable, and free of timezone ambiguity. `sqlx`'s chrono/uuid features are not
  needed, which keeps the dependency surface small.
- **Booleans**: `INTEGER` 0/1.
- **Empty-means-none**: nullable dimensions in `usage_daily` default to `''`
  rather than `NULL`, because a composite primary key treats `NULL` values as
  distinct and the upsert would stop being idempotent.
- **No secrets**: only `credentials.ciphertext` (a vault envelope) is stored.

## Tables

| Table | Purpose |
| --- | --- |
| `users` | owner/admin/member rows; one local owner is created at bootstrap |
| `providers` | configured upstreams (slug, kind, base URL, builtin flag) |
| `accounts` | connected provider accounts, status, priority, plan, expiry |
| `credentials` | one sealed envelope per account, AAD-bound |
| `models` | discovered catalogue with declared capabilities and prices |
| `account_models` | per-account availability (schema ready, not yet populated) |
| `quota_snapshots` | append-only quota readings; `available = 0` when unknown |
| `api_keys` | SHA-256 hash, prefix, kind, limits, usage counter |
| `request_logs` | one row per request: status, latency, tokens, routing reason |
| `usage_daily` | aggregate counters keyed by day + provider + account + model |
| `model_chains` | named fallback chains (`alias` is what clients send) |

`request_logs` and `usage_daily` deliberately have no prompt or completion text.

## Migrations

`crates/puzzle-storage/migrations/0001_init.sql`, applied by
`sqlx::migrate!` at connect time. Migration files are append-only; changing an
applied one silently diverges environments.

## Indexes

- `accounts(user_id, provider_id)`
- `models(provider_id)`
- `quota_snapshots(account_id, captured_at DESC)` — latest snapshot lookup
- `api_keys(user_id)`
- `request_logs` by user and time, `usage_daily` by day

## Transaction boundaries

- `upsert_models` writes a whole catalogue in one transaction, so a refresh never
  leaves a half-updated list.
- Account creation writes the account and its credential in one transaction;
  deleting an account cascades to the credential and quota rows.

## PostgreSQL path

Changes required, all local to `puzzle-storage`:

| SQLite | PostgreSQL |
| --- | --- |
| `?` placeholders | `$1, $2, …` |
| `INSERT … ON CONFLICT(id) DO UPDATE SET … = excluded.…` | same syntax, works |
| `INTEGER` booleans | `BOOLEAN` (decode with `bool`) |
| `BLOB` ciphertext | `BYTEA` |
| `REAL` | `DOUBLE PRECISION` |
| `CAST(… AS REAL)` in the latency average | `CAST(… AS DOUBLE PRECISION)` |
| WAL / busy timeout options | removed; use a connection pool |

The `Repository` trait does not change. No query uses SQLite-only functions or
triggers, and ids/timestamps are already text, so no type mapping leaks into
business logic.

## Backup

`data/puzzle.db` plus `data/master.key`. Without the master key the credential
ciphertexts are unrecoverable by design — back both up together, and never store
the key next to a database dump in the same bucket.
