# Roadmap

The blueprint defined phases 0–10. This table is the honest status of each.

| Phase | Scope | Status |
| --- | --- | --- |
| 0 | Architecture, security model, database design, licensing audit | **Done** (this `docs/` set) |
| 1 | Rust workspace, core domain, vault, SQLite/PostgreSQL storage, config | **Done**, SQLite tested; PostgreSQL compile-added, integration pending |
| 2 | Provider trait + OpenAI-compatible adapter + mock | **Done**; plus a dedicated OpenRouter adapter that reads published capability metadata |
| 3 | Credential vault, account manager, validation | **Done**, including opt-in OS keychain storage for the master key |
| 4 | Routing engine, chains, fallback, policies | **Done**, 10 tests |
| 5 | Gateway API (OpenAI + Anthropic) | **Done**; Responses streaming not implemented |
| 6 | Dashboard | **Done** for all implemented endpoints |
| 7 | Quota tracking and usage analytics | **Done** for OpenRouter (`GET /api/v1/key`, polled on a schedule); vendors with no quota API still store "Unavailable" |
| 8 | Tauri 2 desktop shell | **Not started** |
| 9 | Android companion | **Not started** |
| 10 | Browser automation worker (Jev) | **Not started** |

## How quota works now

`QuotaSnapshot` is stored whenever a provider reports one, and the UI shows
"Unavailable" when it does not. A background poller refreshes every enabled
account every `PUZZLE_QUOTA_POLL_INTERVAL_SECS` (default 900, `0` disables it).

Only OpenRouter currently exposes real accounting: `GET /api/v1/key` returns
`usage`, `limit` and `limit_remaining` in USD, which is stored as a `credits`
snapshot. A key without a spending limit stores the usage it reports and leaves
total/remaining empty rather than deriving them. Z.ai and NVIDIA NIM publish no
quota endpoint through the Chat Completions API, so their snapshots remain
`available = false`.

## Next steps, in dependency order

1. **PostgreSQL adapter** behind the existing `Repository` port.
2. **Tauri 2 shell.** Reuse `puzzle-gateway-api` in-process; the dashboard already
   speaks the admin API. Desktop-specific: autostart, tray, single-instance.
3. **i18n + RTL.** Persian and English dictionaries, `dir` switching, mirrored
   layout. The stylesheet uses logical spacing in most places but not everywhere.
4. **Android companion.** Read-only status/client app first; no credential export.
5. **Jev browser worker.** Separate Bun/TypeScript process, launched by the
   gateway only when a provider flow needs a browser; pauses for CAPTCHA/MFA and
   never automates solving them.
6. **Master key rotation** using the stored `key_version`.
8. **Admin audit log** for account/key/routing changes.

## Guardrails that must survive future work

- No fabricated quota, capability, or usage numbers.
- No retry after a partially delivered stream.
- No client key on an admin route.
- No secret in a log, a response after creation, or browser storage.
- No public bind by default.
