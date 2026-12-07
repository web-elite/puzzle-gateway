# Architecture

## Shape

A modular monolith: one binary, seven crates with explicit responsibilities, and
one storage port that keeps business logic free of SQL.

```
                    ┌──────────────────────────────┐
  OpenAI clients ──▶│  puzzle-gateway-api           │
  Anthropic clients │  /v1/chat/completions         │
  Dashboard ───────▶│  /v1/messages  /admin/api/*   │──▶ Axum router
                    └──────────┬───────────────────┘
                               │
                    ┌──────────▼───────────┐
                    │  service::AppState    │  execution engine
                    │  route → execute →    │
                    │  fallback → account   │
                    └───┬────────┬──────────┘
                        │        │
        ┌───────────────▼──┐  ┌──▼──────────────┐   ┌──────────────────┐
        │ puzzle-router    │  │ puzzle-providers│   │ puzzle-vault     │
        │ pure decision    │  │ trait + adapters│   │ AES-GCM, key hash│
        └──────────────────┘  └───────┬─────────┘   └──────────────────┘
                                      │ HTTP/SSE
                                provider APIs
                        ┌──────────────▼──────────────┐
                        │ puzzle-storage (SQLite)      │
                        │ implements Repository port   │
                        └──────────────────────────────┘
                        ┌──────────────────────────────┐
                        │ puzzle-core (no I/O)         │
                        └──────────────────────────────┘
```

## Why these crates

The blueprint suggested up to fourteen crates. Seven were used because a boundary
only earns its keep when it changes independently:

| Crate | Changes when… | Depends on |
| --- | --- | --- |
| `puzzle-core` | domain rules, protocol shape, config | nothing (no I/O) |
| `puzzle-vault` | encryption format, key material | core |
| `puzzle-storage` | schema or query engine | core |
| `puzzle-providers` | a vendor's wire protocol changes | core |
| `puzzle-router` | a routing policy changes | core |
| `puzzle-gateway-api` | a public API surface changes | core, vault, providers, router |
| `puzzle-server` | composition/startup changes | all of the above |

The desktop and mobile shells live outside the workspace members (`apps/desktop`,
`apps/mobile`) so building the server never requires WebView2 or the Android NDK.
They are not implemented yet.

## One storage port

`puzzle_core::ports::Repository` is the only interface business logic has to
storage. `puzzle-storage::SqliteRepository` implements it. A PostgreSQL adapter
implements the same trait and nothing else changes; the SQL translation notes are
in `docs/DATABASE.md`.

Rust forbids splitting one trait implementation across modules, so the methods
live as inherent `db_*` methods next to their SQL in `catalog.rs`, `keys.rs` and
`telemetry.rs`, and a single `impl Repository` in `lib.rs` forwards to them. The
port stays one interface; the SQL stays grouped by concern.

## Request lifecycle

A non-streaming `/v1/chat/completions` call:

1. **Hydrate the routing snapshot** — accounts joined with providers, the model
   catalogue, quota snapshots, chain definitions. Accounts that are disabled,
   non-routable, or whose provider adapter is not registered are excluded.
2. **Decide** — `Router::plan` filters candidates by health, capability need and
   exhausted quota, then orders them by the active policy *inside* each chain
   step. Step order always wins over account priority.
3. **Execute** — for the primary candidate: decrypt the credential (AAD-bound to
   the account id), mark the account in-flight, call the adapter, record latency.
4. **Fall back** — only when the error is retryable (429, 5xx, transport). Invalid
   client requests are never retried.
5. **Translate** — the provider-neutral `ChatResponse` becomes the client's wire
   format.
6. **Account** — one `RequestLogEntry`, one usage aggregate row, one API-key
   usage increment, and the routing reason that explains the choice.

Streaming follows the same path, but fallback can only happen *before* the first
event is handed to the client. Once output has started, an upstream failure is
forwarded as an SSE error event; the gateway never replays a partially delivered
stream.

## Provider abstraction

```rust
async fn validate(...) -> Result<AccountValidation>;
async fn list_models(...) -> Result<Vec<DiscoveredModel>>;
async fn quota(...) -> Result<QuotaSnapshot>;
async fn chat(...) -> Result<ChatResponse>;
async fn chat_stream(...) -> Result<EventStream>;
```

Capabilities are data, not assumptions. `Capabilities` is copied from the
provider's own catalogue into `ModelSpec`; the router refuses a request that
needs a capability the candidate does not declare, and says so in the routing
reason.

Adding a vendor that speaks OpenAI Chat Completions requires **no code**: create
a provider row with its base URL (dashboard → Providers is intentionally limited
to this kind for now). A vendor with a different protocol needs a new module in
`puzzle-providers` implementing the trait.

## Concurrency and state

- `AppState` is cheap to clone (`Arc` fields) and shared by every handler.
- The router keeps live counters (in-flight, latency EMA, affinity) behind a
  `Mutex`; the snapshot is immutable.
- Provider adapters are rebuilt behind an `RwLock` when providers change, so a
  bad base URL surfaces in diagnostics instead of crashing the process.
- SQLite runs in WAL mode with a bounded connection pool.

## Error model

`puzzle_core::Error` is the only error type crossing layers. It carries an HTTP
status, a stable machine code, and whether a retry is safe. The API crate maps it
to `{"error": {...}}` for OpenAI-style clients and to the Anthropic envelope for
`/v1/messages`.

## Deliberate non-goals in this phase

- No in-process scheduler: model sync happens on validation or on demand.
- No distributed coordination: rate limits and in-flight counters are per process.
- No prompt storage: the request log has no body columns at all.
