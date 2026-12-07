//! Upstream provider adapters.
//!
//! Every upstream speaks through [`Provider`]. The gateway never assumes a
//! capability: adapters report exactly what the provider declares, and the
//! router refuses to send a request that needs something a candidate does not
//! support.
//!
//! Implemented here:
//! * [`openai_compat`] — any provider exposing the OpenAI Chat Completions
//!   schema (Z.ai / GLM, NVIDIA NIM, self-hosted gateways, …). Real HTTP, real
//!   SSE parsing, no canned responses.
//! * [`openrouter`] — OpenAI-compatible chat plus the documented capability
//!   (`/models`) and credit-accounting (`/key`) endpoints.
//! * [`mock`] — a deterministic offline provider for tests and demos. It is
//!   never registered unless `PUZZLE_ENABLE_MOCK_PROVIDER=true`, and it reports
//!   no quota information rather than inventing any.

pub mod mock;
pub mod openai_compat;
pub mod openrouter;
pub mod registry;

pub use registry::ProviderRegistry;

use std::pin::Pin;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::Stream;
use zeroize::Zeroizing;

use puzzle_core::canonical::{ChatRequest, ChatResponse, StreamEvent};
use puzzle_core::domain::{Account, Capabilities, CredentialScheme, ProviderConfig, QuotaSnapshot};
use puzzle_core::{Error, Result};

/// A credential after decryption. Dropped (and zeroized) as soon as the call ends.
pub struct ResolvedCredential {
    pub scheme: CredentialScheme,
    pub secret: Zeroizing<String>,
}

impl ResolvedCredential {
    pub fn api_key(secret: impl Into<String>) -> Self {
        Self {
            scheme: CredentialScheme::ApiKey,
            secret: Zeroizing::new(secret.into()),
        }
    }

    pub fn bearer(&self) -> &str {
        self.secret.as_str()
    }
}

/// A model as reported by the provider's own catalogue.
#[derive(Debug, Clone)]
pub struct DiscoveredModel {
    pub upstream_id: String,
    pub display_name: String,
    pub context_window: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub input_per_mtok: Option<f64>,
    pub output_per_mtok: Option<f64>,
    pub free_tier: Option<bool>,
    pub capabilities: Capabilities,
}

/// Outcome of a credential check against the provider.
#[derive(Debug, Clone)]
pub struct AccountValidation {
    pub ok: bool,
    pub external_id: Option<String>,
    pub plan: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub message: Option<String>,
}

impl AccountValidation {
    pub fn ok() -> Self {
        Self {
            ok: true,
            external_id: None,
            plan: None,
            expires_at: None,
            message: None,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            external_id: None,
            plan: None,
            expires_at: None,
            message: Some(message.into()),
        }
    }
}

pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    fn slug(&self) -> &str;
    fn config(&self) -> &ProviderConfig;

    /// Checks that the stored credential still works.
    async fn validate(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
    ) -> Result<AccountValidation>;

    /// Model discovery from the provider's catalogue endpoint.
    async fn list_models(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
    ) -> Result<Vec<DiscoveredModel>>;

    /// Quota discovery. Providers without a quota API return an
    /// `available = false` snapshot; nothing is estimated.
    async fn quota(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
    ) -> Result<QuotaSnapshot>;

    async fn chat(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
        request: &ChatRequest,
        upstream_model: &str,
    ) -> Result<ChatResponse>;

    async fn chat_stream(
        &self,
        credential: &ResolvedCredential,
        account: &Account,
        request: &ChatRequest,
        upstream_model: &str,
    ) -> Result<EventStream>;
}

/// Rejects upstream base URLs that would let an admin turn the gateway into an
/// SSRF pivot. Private/loopback targets are only allowed when the operator opts
/// in (`PUZZLE_ALLOW_PRIVATE_UPSTREAMS=true`), which self-hosted model servers
/// need.
pub fn validate_base_url(raw: &str, allow_private: bool) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw)
        .map_err(|e| Error::InvalidRequest(format!("provider base URL is invalid: {e}")))?;
    match url.scheme() {
        "https" | "http" => {}
        other => {
            return Err(Error::InvalidRequest(format!(
                "provider base URL must use http or https, not '{other}'"
            )))
        }
    }

    let host = url
        .host_str()
        .ok_or_else(|| Error::InvalidRequest("provider base URL has no host".into()))?;

    if allow_private {
        return Ok(url);
    }

    let lower = host.to_ascii_lowercase();
    let looks_private = lower == "localhost"
        || lower.ends_with(".localhost")
        || lower == "metadata.google.internal"
        || lower.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()
            }
            std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        });

    if looks_private {
        return Err(Error::Forbidden(
            "provider base URL points at a private or loopback address; \
             set PUZZLE_ALLOW_PRIVATE_UPSTREAMS=true to allow self-hosted model servers"
                .into(),
        ));
    }
    Ok(url)
}

/// Maps an upstream HTTP failure onto the canonical error taxonomy.
pub(crate) async fn normalize_http_error(provider: &str, response: reqwest::Response) -> Error {
    let status = response.status().as_u16();
    let retry_after_ms = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|seconds| seconds.saturating_mul(1000));

    let body = response.text().await.unwrap_or_default();
    let (code, message) = parse_error_body(&body, status);

    if status == 429 {
        return Error::RateLimited { retry_after_ms };
    }

    Error::Upstream {
        provider: provider.to_string(),
        status: Some(status),
        code,
        message,
        retryable: matches!(status, 408 | 409 | 425) || status >= 500,
    }
}

fn parse_error_body(body: &str, status: u16) -> (String, String) {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        // OpenAI style: {"error": {"message": "...", "code": "..."}}
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("upstream request failed");
            let code = error
                .get("code")
                .and_then(|c| c.as_str())
                .or_else(|| error.get("type").and_then(|t| t.as_str()))
                .unwrap_or("upstream_error");
            return (code.to_string(), message.to_string());
        }
        // Anthropic style: {"type": "error", "error": {...}} handled above;
        // Z.ai/NIM variants: {"message": "..."}.
        if let Some(message) = value.get("message").and_then(|m| m.as_str()) {
            return ("upstream_error".to_string(), message.to_string());
        }
    }
    let trimmed = body.trim();
    let message = if trimmed.is_empty() {
        format!("upstream returned HTTP {status} with an empty body")
    } else {
        trimmed.chars().take(400).collect()
    };
    ("upstream_error".to_string(), message)
}

/// Reads `usage` from an OpenAI-compatible payload.
pub(crate) fn usage_from_json(value: &serde_json::Value) -> Option<puzzle_core::canonical::Usage> {
    let usage = value.get("usage")?;
    if usage.is_null() {
        return None;
    }
    let prompt = usage
        .get("prompt_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total = usage
        .get("total_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(prompt + completion);
    let reasoning = usage
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Some(puzzle_core::canonical::Usage {
        prompt_tokens: prompt.min(u32::MAX as u64) as u32,
        completion_tokens: completion.min(u32::MAX as u64) as u32,
        total_tokens: total.min(u32::MAX as u64) as u32,
        reasoning_tokens: reasoning.min(u32::MAX as u64) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_upstreams_are_refused_by_default() {
        assert!(validate_base_url("https://api.z.ai/api/paas/v4", false).is_ok());
        assert!(validate_base_url("http://127.0.0.1:11434/v1", false).is_err());
        assert!(validate_base_url("http://localhost:11434/v1", false).is_err());
        assert!(validate_base_url("http://192.168.1.10:8080/v1", false).is_err());
        assert!(validate_base_url("http://127.0.0.1:11434/v1", true).is_ok());
        assert!(validate_base_url("file:///etc/passwd", true).is_err());
    }

    #[test]
    fn error_bodies_are_normalised() {
        let (code, message) = parse_error_body(
            r#"{"error":{"message":"quota exceeded","code":"insufficient"}}"#,
            429,
        );
        assert_eq!(code, "insufficient");
        assert_eq!(message, "quota exceeded");

        let (_, message) = parse_error_body("plain text failure", 500);
        assert_eq!(message, "plain text failure");
    }
}
