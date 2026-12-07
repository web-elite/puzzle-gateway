# Reference study and licensing

The brief asked for reference repositories to be studied and audited before
implementation. This file records what was studied, under which license, and what
was (and was not) carried over.

## Rule applied

**No code was copied from any reference project.** Architectures and product
decisions were studied; every line in this repository was written for it. This
avoids license contamination entirely and keeps the implementation coherent in
Rust.

## Reference projects

### Antigravity Manager

- **License:** CC BY-NC-SA 4.0 (non-commercial, share-alike).
- **Studied for:** the shape of a multi-account provider manager — account list
  with status, per-account quota display, model catalogue, routing preferences.
- **Not carried over:** any source code, UI assets, or data files. CC BY-NC-SA is
  incompatible with a permissively licensed product and its share-alike clause
  would reach derivative code.
- **Influence visible here:** the *concept* of explicit account status
  (`active`/`expired`/`invalid`/`unverified`) and of showing quota only when the
  provider reports it. Both are generic product ideas, implemented independently.

### Jev browser agent (`ali-master/jev-browser-agent`)

- **License:** MIT.
- **Decision:** when browser automation is added (Phase 10), it will run as a
  **separate worker process** in its native Bun/TypeScript, invoked over a narrow
  IPC contract. It will not be rewritten in Rust.
- **Reasons:** the value is in its browser-driving logic; a Rust port would be a
  rewrite with no benefit, and the brief requires CAPTCHA/MFA flows to pause for
  a human rather than being automated.
- **Status:** not implemented in this phase. No placeholder process exists.

### Provider documentation

Z.ai and NVIDIA NIM API documentation were used to verify base URLs, auth headers
and protocol compatibility (`docs/ASSUMPTIONS.md`). Documentation facts are not
copyrightable expression and were not copied beyond the endpoint facts needed to
configure an adapter.

## Dependency licenses

The Rust dependencies are permissively licensed (MIT / Apache-2.0), including
axum, tokio, sqlx, reqwest, aes-gcm, serde, tracing and tower-http. The frontend
uses React (MIT), Vite (MIT) and TypeScript (Apache-2.0).

A formal `cargo deny` / license-scan gate is **not** configured yet; it is listed
in `docs/ROADMAP.md` as part of hardening before a public release.

## Attribution

No third-party code or assets are vendored in this repository, so no attribution
notices are required at this time. If a future phase vendors any reference
component, its license text and attribution must be added next to it.
