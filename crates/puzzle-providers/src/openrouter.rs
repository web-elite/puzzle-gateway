//! OpenRouter adapter.
//!
//! OpenRouter is OpenAI-compatible (`POST /api/v1/chat/completions`,
//! `Authorization: Bearer <key>`), so the chat paths are delegated to
//! [`OpenAiCompatibleProvider`]. Two documented endpoints are what justify a
//! dedicated adapter:
//!
//! * `GET /api/v1/models` publishes per-model capability metadata
//!   (`architecture.input_modalities`, `supported_parameters`), context length,
//!   pricing and the top provider's max completion tokens. Capabilities are read
//!   from exactly those fields — never inferred from a model name.
//! * `GET /api/v1/key` publishes real credit usage for the calling key
//!   (`limit`, `limit_remaining`, `usage`, `is_free_tier`, reset time), which is
//!   the first genuine quota source in this gateway. When a key has no spending
//!   limit, only the usage that was actually reported is stored; no total or
//!   remaining value is invented.

use std::time::Duration;

use async_trait::async_trait;
use puzzle_core::domain::{Account, Capabilities, ProviderConfig, QuotaKind, QuotaSnapshot};
use puzzle_core::{Error, Result};
use serde_json::Value;

use crate::openai_compat::OpenAiCompatibleProvider;
use crate::{
    normalize_http_error, validate_base_url, AccountValidation, DiscoveredModel, EventStream,
    Provider, ResolvedCredential,
};

/// Documented source of the numbers stored by [`Provider::quota`].
const QUOTA_SOURCE: &str = "GET /api/v1/key";

pub struct OpenRouterProvider {
    config: ProviderConfig,
    /// Chat / SSE implementation, shared with every OpenAI-compatible vendor.
    wire: OpenAiCompatibleProvider,
    client: reqwest::Client,
}

impl OpenRouterProvider {
    pub fn new(config: ProviderConfig, timeout: Duration, allow_private: bool) -> Result<Self> {
        // The same SSRF guard as every other provider, applied before any request.
        validate_base_url(&config.base_url, allow_private)?;
        let wire = OpenAiCompatibleProvider::new(config.clone(), timeout, allow_private)?;
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("puzzle-gateway/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::Internal(format!("cannot build HTTP client: {e}")))?;
        Ok(Self {
            config,
            wire,
            client,
        })
    }

    fn transport_error(&self, error: reqwest::Error) -> Error {
        Error::Upstream {
            provider: self.config.slug.clone(),
            status: None,
            code: "connection_failed".into(),
            message: error.to_string(),
            retryable: true,
        }
    }

    async fn get_json(&self, path: &str, credential: &ResolvedCredential) -> Result<Value> {
        let url = self.wire.endpoint(path)?;
        let response = self
            .client
            .get(url)
            .bearer_auth(credential.bearer())
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;
        if !response.status().is_success() {
            return Err(normalize_http_error(&self.config.slug, response).await);
        }
        response.json().await.map_err(|e| Error::Upstream {
            provider: self.config.slug.clone(),
            status: None,
            code: "invalid_response".into(),
            message: format!("OpenRouter response was not valid JSON: {e}"),
            retryable: false,
        })
    }
}

#[async_trait]
impl Provider for OpenRouterProvider {
    fn slug(&self) -> &str {
        &self.config.slug
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    /// Credential check against `/api/v1/key`, the key-authenticated accounting
    /// endpoint, so the result reflects the key's own state.
    async fn validate(
        &self,
        credential: &ResolvedCredential,
        _account: &Account,
    ) -> Result<AccountValidation> {
        let url = self.wire.endpoint("key")?;
        let response = self
            .client
            .get(url)
            .bearer_auth(credential.bearer())
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let error = normalize_http_error(&self.config.slug, response).await;
            return Ok(AccountValidation {
                message: Some(match status {
                    401 | 403 => format!("OpenRouter rejected the credentials (HTTP {status})"),
                    _ => error.to_string(),
                }),
                ..AccountValidation::failed("")
            });
        }

        let body: Value = response.json().await.unwrap_or(Value::Null);
        let data = body.get("data").cloned().unwrap_or(Value::Null);
        Ok(AccountValidation {
            ok: true,
            external_id: data
                .get("label")
                .and_then(|v| v.as_str())
                .map(|v| v.to_string()),
            plan: data
                .get("is_free_tier")
                .and_then(|v| v.as_bool())
                .map(|free| {
                    if free {
                        "free".to_string()
                    } else {
                        "paid".to_string()
                    }
                }),
            expires_at: data
                .get("expires_at")
                .and_then(|v| v.as_str())
                .and_then(parse_rfc3339),
            message: None,
        })
    }

    async fn list_models(
        &self,
        credential: &ResolvedCredential,
        _account: &Account,
    ) -> Result<Vec<DiscoveredModel>> {
        let body = self.get_json("models", credential).await?;
        let models = parse_models(&body);
        if models.is_empty() {
            tracing::warn!(
                provider = %self.config.slug,
                "OpenRouter catalogue returned no usable entries"
            );
        }
        Ok(models)
    }

    async fn quota(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
    ) -> Result<QuotaSnapshot> {
        let body = self.get_json("key", credential).await?;
        Ok(quota_from_key_payload(&account.id, &body))
    }

    async fn chat(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
        request: &puzzle_core::canonical::ChatRequest,
        upstream_model: &str,
    ) -> Result<puzzle_core::canonical::ChatResponse> {
        Provider::chat(&self.wire, credential, account, request, upstream_model).await
    }

    async fn chat_stream(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
        request: &puzzle_core::canonical::ChatRequest,
        upstream_model: &str,
    ) -> Result<EventStream> {
        Provider::chat_stream(&self.wire, credential, account, request, upstream_model).await
    }
}

fn parse_rfc3339(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

/// Maps a `/api/v1/models` payload using only documented fields.
fn parse_models(body: &Value) -> Vec<DiscoveredModel> {
    let entries = body
        .get("data")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();

    let mut models = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(id) = entry.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        models.push(DiscoveredModel {
            upstream_id: id.to_string(),
            display_name: entry
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(id)
                .to_string(),
            context_window: entry
                .get("context_length")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            // `top_provider.max_completion_tokens` is the documented upper bound.
            max_output_tokens: entry
                .pointer("/top_provider/max_completion_tokens")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            input_per_mtok: per_token_to_per_mtok(entry.pointer("/pricing/prompt")),
            output_per_mtok: per_token_to_per_mtok(entry.pointer("/pricing/completion")),
            // OpenRouter documents free model variants as ids ending in `:free`.
            free_tier: Some(id.ends_with(":free")),
            capabilities: capabilities_from_entry(&entry),
        });
    }
    models
}

/// Capabilities are read from `architecture.input_modalities` and
/// `supported_parameters` only.
fn capabilities_from_entry(entry: &Value) -> Capabilities {
    let modalities: Vec<&str> = entry
        .pointer("/architecture/input_modalities")
        .and_then(|v| v.as_array())
        .map(|list| list.iter().filter_map(|item| item.as_str()).collect())
        .unwrap_or_default();
    let parameters: Vec<&str> = entry
        .get("supported_parameters")
        .and_then(|v| v.as_array())
        .map(|list| list.iter().filter_map(|item| item.as_str()).collect())
        .unwrap_or_default();

    Capabilities {
        // Streaming is part of the Chat Completions contract this adapter speaks.
        streaming: true,
        tools: parameters.contains(&"tools"),
        images: modalities.contains(&"image"),
        reasoning: parameters.contains(&"reasoning"),
    }
}

/// OpenRouter prices are USD per token as strings; the catalogue stores USD per
/// million tokens.
fn per_token_to_per_mtok(value: Option<&Value>) -> Option<f64> {
    let raw = match value? {
        Value::String(text) => text.parse::<f64>().ok()?,
        Value::Number(number) => number.as_f64()?,
        _ => return None,
    };
    Some(raw * 1_000_000.0)
}

/// Builds a snapshot from `GET /api/v1/key`. `usage` is always real when
/// present; `total`/`remaining` stay empty for unlimited keys.
fn quota_from_key_payload(account_id: &str, body: &Value) -> QuotaSnapshot {
    let data = body.get("data").unwrap_or(body);
    let number = |name: &str| data.get(name).and_then(|v| v.as_f64());

    let usage = number("usage");
    let mut snapshot = QuotaSnapshot::unavailable(account_id, QUOTA_SOURCE);
    snapshot.used = usage;
    snapshot.total = number("limit");
    snapshot.remaining = number("limit_remaining");
    snapshot.resets_at = data
        .pointer("/effective_budget/resets_at")
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339);

    if usage.is_some() || snapshot.total.is_some() {
        // The provider answered with real accounting data.
        snapshot.available = true;
        snapshot.kind = QuotaKind::Credits;
        snapshot.unit = Some("USD".into());
    }
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;
    use puzzle_core::domain::ProviderKind;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Minimal HTTP/1.1 server: answers two requests (models, then key) and
    /// returns the request lines it saw, so the bearer header is verified too.
    async fn fake_openrouter(
        models: String,
        key: String,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0u8; 8192];
                let read = socket.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let body = if request.starts_with("GET /api/v1/key") {
                    &key
                } else {
                    &models
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                seen.push(request);
            }
            seen
        });
        (base, handle)
    }

    #[tokio::test]
    async fn models_and_quota_are_fetched_over_http_with_bearer_auth() {
        let models = json!({
            "data": [model("vendor/vision", json!(["text", "image"]), json!(["tools"]))]
        })
        .to_string();
        let key = json!({
            "data": { "limit": 100.0, "limit_remaining": 60.0, "usage": 40.0 }
        })
        .to_string();
        let (base, server) = fake_openrouter(models, key).await;

        let provider = OpenRouterProvider::new(
            ProviderConfig::new("openrouter", "OpenRouter", ProviderKind::OpenRouter, &base),
            Duration::from_secs(5),
            // Loopback upstream, allowed explicitly for this test only.
            true,
        )
        .unwrap();
        let credential = ResolvedCredential::api_key("test-key");
        let account = Account::new("user", "provider", "label", 1);

        let discovered = provider.list_models(&credential, &account).await.unwrap();
        assert_eq!(discovered.len(), 1);
        assert!(discovered[0].capabilities.images);
        assert!(discovered[0].capabilities.tools);

        let quota = provider.quota(&credential, &account).await.unwrap();
        assert!(quota.available);
        assert_eq!(quota.used, Some(40.0));
        assert_eq!(quota.remaining, Some(60.0));

        let seen = server.await.unwrap();
        assert!(seen[0].starts_with("GET /api/v1/models"));
        assert!(seen[1].starts_with("GET /api/v1/key"));
        for request in &seen {
            assert!(
                request.to_ascii_lowercase().contains("bearer test-key"),
                "missing bearer auth: {request}"
            );
        }
    }

    fn model(id: &str, modalities: Value, parameters: Value) -> Value {
        json!({
            "id": id,
            "name": "Test model",
            "context_length": 131072,
            "architecture": { "input_modalities": modalities, "output_modalities": ["text"] },
            "supported_parameters": parameters,
            "pricing": { "prompt": "0.000003", "completion": "0.000015" },
            "top_provider": { "max_completion_tokens": 32768 }
        })
    }

    #[test]
    fn capabilities_come_only_from_published_metadata() {
        let body = json!({
            "data": [
                model("vendor/vision", json!(["text", "image"]), json!(["tools", "reasoning", "temperature"])),
                model("vendor/text", json!(["text"]), json!(["temperature"])),
            ]
        });
        let parsed = parse_models(&body);

        let vision = &parsed[0];
        assert!(vision.capabilities.images);
        assert!(vision.capabilities.tools);
        assert!(vision.capabilities.reasoning);
        assert!(vision.capabilities.streaming);
        assert_eq!(vision.context_window, Some(131_072));
        assert_eq!(vision.max_output_tokens, Some(32_768));

        let text_only = &parsed[1];
        assert!(!text_only.capabilities.images);
        assert!(!text_only.capabilities.tools);
        assert!(!text_only.capabilities.reasoning);
    }

    #[test]
    fn prices_convert_to_per_million_tokens() {
        let parsed = parse_models(&json!({
            "data": [model("vendor/one", json!(["text"]), json!([]))]
        }));
        assert_eq!(parsed[0].input_per_mtok, Some(3.0));
        assert_eq!(parsed[0].output_per_mtok, Some(15.0));
    }

    #[test]
    fn free_tier_uses_the_documented_suffix_only() {
        let parsed = parse_models(&json!({
            "data": [
                model("vendor/model", json!(["text"]), json!([])),
                model("vendor/model:free", json!(["text"]), json!([])),
            ]
        }));
        assert_eq!(parsed[0].free_tier, Some(false));
        assert_eq!(parsed[1].free_tier, Some(true));
    }

    #[test]
    fn quota_uses_real_credit_accounting() {
        let payload = json!({
            "data": {
                "label": "sk-or-...1234",
                "limit": 500.0,
                "limit_remaining": 406.5,
                "usage": 93.5,
                "is_free_tier": false,
                "effective_budget": { "resets_at": "2026-11-23T00:00:00.000Z" }
            }
        });
        let quota = quota_from_key_payload("acc", &payload);
        assert!(quota.available);
        assert_eq!(quota.kind, QuotaKind::Credits);
        assert_eq!(quota.unit.as_deref(), Some("USD"));
        assert_eq!(quota.total, Some(500.0));
        assert_eq!(quota.remaining, Some(406.5));
        assert_eq!(quota.used, Some(93.5));
        assert_eq!(quota.source, QUOTA_SOURCE);
        assert!(quota.resets_at.is_some());
        assert_eq!(quota.remaining_fraction(), Some(0.813));
    }

    #[test]
    fn unlimited_key_reports_usage_without_inventing_limits() {
        let quota = quota_from_key_payload(
            "acc",
            &json!({
                "data": { "usage": 12.5, "limit": null, "limit_remaining": null }
            }),
        );
        assert!(quota.available);
        assert_eq!(quota.used, Some(12.5));
        assert_eq!(quota.total, None);
        assert_eq!(quota.remaining, None);
        assert_eq!(quota.remaining_fraction(), None);
    }

    #[test]
    fn payload_without_accounting_is_reported_unavailable() {
        let quota = quota_from_key_payload("acc", &json!({ "data": {} }));
        assert!(!quota.available);
        assert_eq!(quota.kind, QuotaKind::Unknown);
        assert_eq!(quota.used, None);
    }
}
