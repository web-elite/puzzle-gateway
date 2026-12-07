# Assumptions and verified facts

This file records what was checked, what was assumed, and the rules that keep the
implementation honest. Where a claim could not be verified, it is marked as such
instead of being presented as a feature.

## Verified provider facts

| Provider | Fact | Source |
| --- | --- | --- |
| Z.ai (GLM) | Base URL `https://api.z.ai/api/paas/v4`, `Authorization: Bearer <key>`, OpenAI-compatible `POST /chat/completions` | Z.ai API docs |
| NVIDIA NIM | Base URL `https://integrate.api.nvidia.com/v1`, Bearer auth, NIM chat endpoints are OpenAI-compatible | NVIDIA NIM docs |

Both are seeded as catalogue entries only. No credential is bundled, and an
account is not marked active until its credential is validated against the
provider.

## Deliberately not seeded

- **OpenCode / Kilo** and similar aggregators: no stable, documented public API
  was verified. Shipping a provider entry that cannot work would be a fake
  integration.
- **OAuth-only providers**: the OAuth flow is not implemented, so no provider that
  requires one is offered.

## Capability rules

- `streaming` and `tools` are declared by the OpenAI-compatible adapter because
  they are part of the Chat Completions contract it implements.
- `images` and `reasoning` are only declared when the model's catalogue entry
  says so. The adapter never infers vision or reasoning from a model's name.
- The router refuses a request that needs an undeclared capability and records
  the missing capability in the routing reason.

## Quota rules

- A provider with no quota API produces `QuotaSnapshot { available: false }`.
- The UI renders "Unavailable", never a number derived from local usage.
- Local usage counters (`request_logs`, `usage_daily`) are shown separately as
  what they are: this gateway's own traffic.

## Streaming rules

- OpenAI streaming emits `chat.completion.chunk` objects and terminates with
  `data: [DONE]`.
- Anthropic streaming emits the documented event sequence, with one deviation:
  `message_start.usage.input_tokens` is `0` because usage is only known at the
  end; the real value is in `message_delta`.
- If an upstream fails mid-stream, the client receives an SSE error event. The
  gateway does not silently restart the stream.

## Mock provider

Exists only when `PUZZLE_ENABLE_MOCK_PROVIDER=true`. It is labelled
"offline, testing only", reports quota as unavailable, and is used by the test
suite and the end-to-end smoke test — never as a stand-in for a real integration.

## Data and privacy defaults

- Loopback bind by default.
- No prompt/response storage anywhere in the schema.
- Request logs carry metadata only.
- CORS closed by default.

## Language and platform scope of this phase

- The dashboard is English-only and LTR. Persian/RTL is a planned phase, not a
  hidden setting.
- The desktop and Android shells are absent rather than stubbed.
- The browser worker is absent; when added it will be a separate process, because
  rewriting it in Rust would discard the reference project's browser automation
  work and its license terms.

## Known behavioural limits

- Rate limits and token budgets are enforced per process.
- `token_budget` is checked at request start; a single large response can exceed
  it before the counter is incremented.
- Changing the routing policy requires a restart.
- Model sync is triggered by account validation or the refresh button, not by a
  scheduler.
