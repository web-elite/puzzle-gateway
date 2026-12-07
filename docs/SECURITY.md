# Security

## Threat model

The gateway holds provider credentials and sits on the path of every model call.
The realistic risks are, in order:

1. A credential leaks through a log, a database dump, or an API response.
2. A client key is used to administer the gateway.
3. The gateway is exposed publicly without authentication, or is turned into an
   SSRF pivot by a provider URL pointing at internal services.
4. A retry duplicates a non-idempotent request or a partially delivered stream.

Each is addressed below. Remaining gaps are listed at the end rather than hidden.

## Credentials at rest

Upstream credentials are sealed by `puzzle-vault` before they reach the database:

```
envelope = [version:1][nonce:12][ciphertext || GCM tag]
```

- AES-256-GCM with a fresh random nonce per seal.
- AAD is `puzzle-gateway/account/<account_id>`, so copying a ciphertext row onto
  another account makes decryption fail instead of lending credentials.
- The plaintext is zeroized when the `Zeroizing` buffer is dropped; it is never
  serialized into a response, a log line or a request log row.

The master key comes from:

- `PUZZLE_MASTER_KEY` (base64 or hex, 32 bytes), or
- a key file created on first start with owner-only permissions on Unix
  (`0600`). On Windows the file inherits the user profile's ACLs; this is a known
  gap (see below).

`key_version` is stored with every credential so a future rotation can select the
right key. Rotation itself is **not implemented yet**.

## API keys

- 256 bits from the OS CSPRNG, prefixed `pgk_<env>_<kind>_`.
- Only `SHA-256(key)` is stored. A database dump does not yield usable keys.
- The UI shows a non-secret prefix (`pgk_local_client_AbCdEf…`) for identification.
- Plaintext is returned exactly once, at creation.
- Revoking sets `enabled = 0`; the lookup rejects disabled and expired keys.

### Key separation

`client` keys may only reach `/v1/*`; `admin` keys may only reach `/admin/api/*`.
The check happens in middleware before any handler runs, and the result is
verified by the test suite: a client key on the admin surface returns `403`.

## Network posture

- Default bind is `127.0.0.1:9494`. Making the gateway public is an explicit
  `PUZZLE_BIND` change; the docs never suggest it without a reverse proxy and
  TLS.
- CORS is closed unless `PUZZLE_CORS_ORIGINS` lists origins. The bundled
  dashboard is served from the same origin, so it needs no CORS entry.
- Request bodies are capped by `PUZZLE_MAX_BODY_BYTES`.
- Admin responses are `no-store`.

## SSRF guard

Provider base URLs pass `validate_base_url` at creation and again when the
adapter is built:

- only `http` and `https` schemes;
- `localhost`, `*.localhost`, link-local, loopback and private IP literals are
  rejected unless `PUZZLE_ALLOW_PRIVATE_UPSTREAMS=true` (needed for
  self-hosted model servers);
- cloud metadata hostnames are rejected.

**Gap:** the check inspects the literal host, not the resolved address, so DNS
rebinding to a private IP is not defeated. A hardened deployment should add an
address filter at connect time.

## Retry safety

- Client errors (malformed request, unknown model, missing capability) are never
  retried — a different account cannot fix them.
- A stream that already delivered an event is never replayed; the error is
  forwarded as an SSE error event.
- Non-streaming requests retry only on 429, 5xx and transport failures.
- `Retry-After` from the upstream becomes the `Retry-After` header on the client
  response.

## What is deliberately not collected

There are no prompt or response columns in the schema. The request log records
model, account, status, latency, token counts, retry count and the routing
reason — never message content. There is no opt-in body logging yet, so there is
no way to accidentally enable it.

## Dashboard

The admin key is held in a module-level variable in memory. It is not written to
`localStorage`, `sessionStorage`, cookies, or the URL, so a reload asks for it
again and another script on the origin cannot read it after the tab closes. It is
sent only to the same origin (or through the Vite dev proxy on loopback).

## Known gaps

These are real and are tracked in `docs/ROADMAP.md`:

1. **Keychain mode is opt-in and desktop-oriented.** With
   `PUZZLE_MASTER_KEY_SOURCE=keychain` the key lives in the Windows Credential
   Manager, macOS Keychain or Secret Service, and an existing key file is
   imported on first start (the file is not deleted). Headless Linux servers
   usually have no Secret Service session, so they keep using the key file or
   `PUZZLE_MASTER_KEY`; the default remains the key file.
2. **Single owner.** Authentication is a key lookup, not a user directory; there
   is no password hashing, session cookie or role management yet.
3. **No admin audit log.** Admin actions are not recorded separately from request
   logs.
4. **Policy changes require a restart** (`PUZZLE_ROUTING_POLICY`).
5. **Per-process limits.** Rate limits and in-flight counters do not coordinate
   across instances.
6. **DNS rebinding** as described above.
7. **TLS termination** is delegated to a reverse proxy; the server itself speaks
   HTTP.
8. **No key rotation flow** for the master key, despite the version byte.
