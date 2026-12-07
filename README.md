# Puzzle Gateway

A self-hosted AI gateway in Rust: one OpenAI/Anthropic-compatible endpoint in
front of multiple provider accounts, with encrypted credentials, explicit
capabilities, quota that is never invented, and routing that can explain every
decision.

This repository contains a **working foundation**, not the finished platform. The
status table below says exactly what runs today.

## Status

| Area | State |
| --- | --- |
| Gateway server (Axum + Tokio + SQLx/SQLite) | Working |
| `POST /v1/chat/completions` (stream + non-stream) | Working |
| `GET /v1/models` | Working |
| `POST /v1/responses` | Working, non-streaming only |
| `POST /v1/messages` (Anthropic, stream + non-stream) | Working |
| OpenAI-compatible provider adapter (real HTTP + SSE) | Working |
| OpenRouter adapter (published capabilities + real credit quota) | Working |
| Mock provider (offline, opt-in) | Working, testing only |
| AES-256-GCM credential vault | Working (env/file master key) |
| Multi-account routing, chains, fallback, 6 policies | Working |
| SQLite/PostgreSQL storage behind a `Repository` port | Working; PostgreSQL adapter needs live-server integration test |
| Request log, usage aggregates, scheduled quota polling | Working |
| Dashboard (React + TypeScript) | Working |
| Tauri 2 desktop shell | Not started |
| Android companion | Not started |
| Jev browser worker (separate process) | Not started |
| PostgreSQL adapter | Not started |
| OS keychain (Credential Manager / Secret Service) | Working, opt-in via `PUZZLE_MASTER_KEY_SOURCE=keychain` |
| Persian/English i18n and RTL | Not started |
| Release build (thin LTO, stripped) | Builds and smoke-tested |

Nothing in the "not started" rows is stubbed to look finished: the routes and
UI simply do not exist yet.

## Quick start

### 1. Toolchain

Rust is required. `scripts/bootstrap-toolchain.sh` installs a user-local
`rustup` (gnu host) plus a portable MinGW so SQLite's bundled C code compiles
without Visual Studio and without administrator rights:

```bash
bash scripts/bootstrap-toolchain.sh
source /tmp/pg-toolchain/env.sh
```

The script installs into `/tmp/pg-toolchain`, which is temporary. For a permanent
setup, install Rust normally and use any working C toolchain.

### 2. Run the gateway

```bash
source /tmp/pg-toolchain/env.sh
cargo run -p puzzle-server
```

On first start the server:

1. creates `data/puzzle.db` and runs migrations,
2. generates `data/master.key` (unless `PUZZLE_MASTER_KEY` is set),
3. seeds the built-in provider catalogue (`zai`, `openrouter`, `nvidia`),
4. prints a **bootstrap admin key once** to stdout.

Copy that key. Open <http://127.0.0.1:9494>, paste it, and you are in the
dashboard. The dashboard is built with `cd frontend && bun install && bun run
build`; the server serves `frontend/dist` automatically when the directory
exists.

> The admin key is printed once and only its SHA-256 hash is stored. If you lose
> it, create a new one by starting with `PUZZLE_DATA_DIR` pointing at a fresh
> directory, or insert one through a second admin key you already hold.

### 3. Add a provider account

Dashboard → **Accounts** → choose a provider, label it, paste the provider's API
key → **Add account** → **Validate**.

Validation checks the credential against the provider, stores the quota snapshot
the provider reports (or "Unavailable" when it has no quota API), and syncs the
model catalogue. Nothing is marked available before this step.

Quota is then refreshed automatically for every enabled account every
`PUZZLE_QUOTA_POLL_INTERVAL_SECS` (default 15 minutes, `0` disables it).
OpenRouter is the only seeded provider with real accounting today: its
`GET /api/v1/key` usage is stored as a `credits` snapshot in USD.

### 4. Create a client key and call it

Dashboard → **API Keys** → kind `client`. Then:

```bash
curl http://127.0.0.1:9494/v1/chat/completions \
  -H "Authorization: Bearer pgk_local_client_…" \
  -H "Content-Type: application/json" \
  -d '{"model":"zai/glm-5.3","messages":[{"role":"user","content":"hello"}]}'
```

Model ids are `provider_slug/upstream_id`, or a chain alias you created under
**Routing**.

## Configuration

Every knob is an environment variable; there is no config file to keep in sync.

| Variable | Default | Meaning |
| --- | --- | --- |
| `PUZZLE_BIND` | `127.0.0.1:9494` | Listen address. Loopback by default. |
| `PUZZLE_DATA_DIR` | `data` | Database and master key location. |
| `PUZZLE_DB_URL` | `sqlite://<data dir>/puzzle.db` | SQLx database URL. |
| `PUZZLE_MASTER_KEY` | — | Base64 or hex 32-byte key. Overrides the key file. |
| `PUZZLE_MASTER_KEY_FILE` | `<data dir>/master.key` | Key file, created with owner-only permissions. |
| `PUZZLE_MASTER_KEY_SOURCE` | auto | `env`, `file` or `keychain`. Unset keeps the old behaviour (env var if set, else key file). |
| `PUZZLE_UPSTREAM_TIMEOUT_MS` | `300000` | Per-request upstream timeout. |
| `PUZZLE_MAX_BODY_BYTES` | `33554432` | Request body limit enforced by axum. |
| `PUZZLE_CORS_ORIGINS` | *(empty)* | Comma-separated extra browser origins. |
| `PUZZLE_ENABLE_MOCK_PROVIDER` | `false` | Registers the offline mock provider. Never for real traffic. |
| `PUZZLE_ALLOW_PRIVATE_UPSTREAMS` | `false` | Allows private/loopback provider URLs (self-hosted models). |
| `PUZZLE_ROUTING_POLICY` | `priority` | `priority`, `round_robin`, `least_in_flight`, `quota_aware`, `latency_aware`, `affinity`. |
| `PUZZLE_QUOTA_POLL_INTERVAL_SECS` | `900` | How often stored account quota is refreshed. `0` disables the poller. |
| `PUZZLE_BOOTSTRAP_ADMIN_KEY` | `true` | Create an admin key on first start if none exists. |
| `PUZZLE_WEB_DIR` | `frontend/dist` if present | Dashboard build to serve from the same origin. |
| `RUST_LOG` | `info,…` | Tracing filter. |

## Production run

The release profile (`lto = "thin"`, stripped symbols, `panic = "abort"`) is what
you ship:

```bash
source /tmp/pg-toolchain/env.sh
cargo build --release --locked -p puzzle-server        # target/release/puzzle-server
cd frontend && bun install --frozen-lockfile && bun run build   # frontend/dist
```

Run it with the data directory outside the source tree and the built dashboard
served from the same origin:

```bash
PUZZLE_DATA_DIR=/var/lib/puzzle-gateway \
PUZZLE_WEB_DIR=/usr/local/share/puzzle-gateway/web \
PUZZLE_MASTER_KEY_SOURCE=file \
PUZZLE_MASTER_KEY_FILE=/var/lib/puzzle-gateway/master.key \
PUZZLE_BIND=127.0.0.1:9494 \
RUST_LOG=info \
/usr/local/bin/puzzle-server
```

`deployments/` holds the Docker and systemd shapes and the reverse-proxy notes
(TLS termination, SSE without buffering). Whichever way you run it, back up the
database and the master key together: either one alone restores nothing.

## Tests

```bash
source /tmp/pg-toolchain/env.sh
cargo test --workspace --locked
```

The GitHub Actions workflow runs formatting, Rust tests, Clippy, release-server
builds, and dashboard builds on Linux and Windows for every push and pull
request. A separate PostgreSQL 16 service runs the storage integration test.
Release publishing waits until the Tauri desktop shell exists.

The gateway was also exercised end to end against the real binary with the mock
provider: bootstrap, admin auth, account creation, validation, model sync, chat
(stream and non-stream), the Anthropic endpoint, 404 for unknown models, 401 for
missing keys, 403 for a client key on the admin surface, and request logging.

The release binary was smoke-tested the same way against the built dashboard:
`/healthz`, index and hashed CSS/JS asset types, anonymous 401s, single
bootstrap-key printing, `no-store` on admin responses, account validation and
model sync, client/admin key separation, chat, SSE ending in `[DONE]`, the
Anthropic envelope, 400 for an empty `messages` array, and a scan confirming that
neither the provider secret nor the issued client key appears in the log.

## Layout

```
crates/puzzle-core          domain model, canonical protocol, config, Repository port
crates/puzzle-vault         AES-256-GCM envelope, API key generation and hashing
crates/puzzle-storage       SQLite adapter + migrations
crates/puzzle-providers     Provider trait, OpenAI-compatible, OpenRouter and mock adapters
crates/puzzle-router        routing policies, chains, fallback ordering
crates/puzzle-gateway-api   HTTP surface (OpenAI, Anthropic, admin)
crates/puzzle-server        composition root and binary
frontend/                   React + TypeScript dashboard
scripts/                    toolchain bootstrap
docs/                       architecture, API, security, database, roadmap
```

## Documentation

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — crate boundaries and request lifecycle
- [`docs/API.md`](docs/API.md) — endpoints, streaming formats, documented deviations
- [`docs/SECURITY.md`](docs/SECURITY.md) — credential handling, key separation, SSRF, known gaps
- [`docs/DATABASE.md`](docs/DATABASE.md) — schema and the PostgreSQL path
- [`docs/ROADMAP.md`](docs/ROADMAP.md) — phase status and next steps
- [`docs/ASSUMPTIONS.md`](docs/ASSUMPTIONS.md) — verified provider facts and rules of honesty
- [`docs/REFERENCE-STUDY.md`](docs/REFERENCE-STUDY.md) — reference repositories and licensing

## License

No license file has been added yet. The reference projects studied were used for
research only; no code was copied. See `docs/REFERENCE-STUDY.md`.
