# API

Base URL: `http://127.0.0.1:9494` by default.

Authentication is a bearer key. Both header styles are accepted:

```
Authorization: Bearer pgk_local_client_…
x-api-key: pgk_local_client_…        # Anthropic SDK style
```

Two key kinds exist and are **not interchangeable**:

| Kind | Prefix | Allowed surface |
| --- | --- | --- |
| client | `pgk_local_client_` | `/v1/*` |
| admin | `pgk_local_admin_` | `/admin/api/*` |

A client key on an admin route returns `403`; an admin key on `/v1/*` also
returns `403` (create a client key for AI clients).

## Errors

OpenAI-style envelope:

```json
{
  "error": {
    "message": "no eligible route for model 'does-not-exist'",
    "type": "not_found_error",
    "code": "no_route"
  }
}
```

`code` is stable and safe to branch on: `invalid_request`, `unauthorized`,
`forbidden`, `not_found`, `no_route`, `unsupported_capability`, `rate_limited`,
`conflict`, `unavailable`, `internal`, or an upstream code such as
`insufficient_quota`.

`429` responses include `Retry-After` when the upstream supplied one.

## Gateway endpoints

### `POST /v1/chat/completions`

Accepts the OpenAI Chat Completions request shape: `model`, `messages`
(string or content-part arrays, including `image_url`), `tools`, `tool_choice`,
`temperature`, `top_p`, `max_tokens`/`max_completion_tokens`, `stop`,
`response_format`, `stream`, and `stream_options`.

```bash
curl http://127.0.0.1:9494/v1/chat/completions \
  -H "Authorization: Bearer $CLIENT_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "coding-auto",
    "messages": [{"role":"user","content":"Explain SSE in two sentences."}]
  }'
```

`model` may be an internal id (`zai/glm-5.3`) or a chain alias.

Streaming returns `text/event-stream` with `chat.completion.chunk` objects and a
final `data: [DONE]`. The first chunk carries `{"role":"assistant"}`. Usage is
included in the final chunk when the upstream reported it.

`stream_options.include_usage` is passed through to the upstream; the gateway
always reports usage it actually received and never estimates it.

### `GET /v1/models`

Lists only models that are currently routable: catalogue entries whose provider
adapter is registered and that have at least one eligible account. Chain aliases
appear with `"owned_by": "puzzle-router"`.

### `POST /v1/responses`

A non-streaming shim over the same engine for clients that use the Responses API
shape (`input` as a string or an array of messages, optional `instructions`).

**Streaming is not implemented for this endpoint.** `stream: true` returns
`unsupported_capability` with a message telling the client to use
`/v1/chat/completions`. This is deliberate: emulating Responses streaming on top
of Chat Completions would produce events the API does not define.

### `POST /v1/messages` (Anthropic)

Accepts `model`, `messages` (text, image, `tool_use`, `tool_result` blocks),
`system`, `tools`, `tool_choice`, `max_tokens`, `temperature`, `top_p`,
`stop_sequences`, `stream`.

Non-streaming returns a `message` object with `content` blocks (`text`,
`tool_use`) and `usage`.

Streaming emits the documented sequence: `message_start`, `content_block_start`,
`content_block_delta` (`text_delta`, `thinking_delta`, `input_json_delta`),
`content_block_stop`, `message_delta`, `message_stop`.

**Documented deviation:** token usage is only known when the upstream finishes, so
`message_start.usage.input_tokens` is `0` and the real counts arrive in
`message_delta`. A client that displays usage from `message_start` alone will
under-report it.

## Admin endpoints

All require an **admin** key. Responses are `no-store`.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/admin/api/overview` | counts, 24h traffic, recent failures, policy |
| GET | `/admin/api/providers` | configured providers |
| POST | `/admin/api/providers` | add an OpenAI-compatible provider |
| GET | `/admin/api/accounts` | accounts with provider and quota |
| POST | `/admin/api/accounts` | add account (credential sealed immediately) |
| DELETE | `/admin/api/accounts/{id}` | delete account and credential |
| POST | `/admin/api/accounts/{id}/validate` | check credential, quota, sync models |
| POST | `/admin/api/accounts/{id}/enabled` | `{"enabled": true|false}` |
| GET | `/admin/api/models` | catalogue (`?provider=<id>`) |
| POST | `/admin/api/models/refresh` | refresh every provider |
| GET | `/admin/api/api-keys` | keys (hash never returned) |
| POST | `/admin/api/api-keys` | create key; plaintext returned **once** |
| DELETE | `/admin/api/api-keys/{id}` | revoke |
| GET | `/admin/api/chains` | routing chains |
| POST | `/admin/api/chains` | upsert `{alias, steps, is_default}` |
| DELETE | `/admin/api/chains/{alias}` | delete chain |
| GET | `/admin/api/logs?limit=100` | request log |
| GET | `/admin/api/usage?days=30` | daily aggregates |
| GET | `/admin/api/diagnostics` | runtime configuration and provider wiring |

### Creating an account

```bash
curl -X POST http://127.0.0.1:9494/admin/api/accounts \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{"provider_slug":"zai","label":"Personal","api_key":"…","priority":100}'
```

The `api_key` is encrypted with AES-256-GCM bound to the new account id before
insertion. It is not echoed, not logged, and cannot be read back through any
endpoint.

### Creating a key

```bash
curl -X POST http://127.0.0.1:9494/admin/api/api-keys \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{"name":"Laptop","kind":"client","requests_per_minute":60,"token_budget":200000}'
```

Response: `{"key": "pgk_local_client_…", "record": {…}, "notice": "…"}`. The
plaintext exists only in that response.

## Quota semantics

`quota` is `null` until checked, or a snapshot with `available: false` when the
provider publishes no quota API. There is no estimation anywhere.

OpenRouter publishes real credit accounting at `GET /api/v1/key`, which the
dedicated adapter reads as a `credits` snapshot in USD
(`used`/`remaining`/`total`). A key with no spending limit stores the usage it
reports and leaves `total`/`remaining` empty. Z.ai and NVIDIA NIM use the
OpenAI-compatible adapter, which has no quota endpoint, so their snapshots are
`available: false` by design.

Every enabled account is polled in the background every
`PUZZLE_QUOTA_POLL_INTERVAL_SECS` seconds (default 900, `0` disables), so
`quota_aware` routing and the dashboard see fresh numbers without a manual
validate. A failed poll logs a warning and never blocks the next account.

## Rate limits and budgets

`requests_per_minute` is a sliding one-minute window per key, enforced in the
process before any upstream call. `token_budget` is checked at request start
against `tokens_used`, which is incremented after each request. This is
per-process state: running several gateway instances multiplies the effective
rate limit.
