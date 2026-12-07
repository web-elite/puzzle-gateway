//! Provider-neutral domain model.
//!
//! Responses from different vendors are mapped into these types before anything
//! else in the platform touches them, so routing, accounting and the public API
//! never depend on a vendor's JSON shape.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub type Id = String;

fn new_id() -> Id {
    uuid::Uuid::new_v4().to_string()
}

/// Explicit capability declaration. A capability is only advertised when the
/// provider documents it for that model; adapters must never guess.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    pub streaming: bool,
    pub tools: bool,
    pub images: bool,
    pub reasoning: bool,
}

impl Capabilities {
    pub fn supports(&self, need: &CapabilityNeed) -> bool {
        (!need.streaming || self.streaming)
            && (!need.tools || self.tools)
            && (!need.images || self.images)
            && (!need.reasoning || self.reasoning)
    }
}

/// Features a single request actually requires.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapabilityNeed {
    pub streaming: bool,
    pub tools: bool,
    pub images: bool,
    pub reasoning: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    Owner,
    Admin,
    Member,
}

impl UserRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            UserRole::Owner => "owner",
            UserRole::Admin => "admin",
            UserRole::Member => "member",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "owner" => UserRole::Owner,
            "admin" => UserRole::Admin,
            _ => UserRole::Member,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: Id,
    pub email: String,
    pub display_name: String,
    pub role: UserRole,
    pub created_at: DateTime<Utc>,
}

/// Which wire protocol an upstream expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Any provider that speaks the OpenAI Chat Completions schema.
    OpenAiCompatible,
    /// OpenRouter: OpenAI-compatible chat plus documented capability metadata
    /// (`/models`) and credit accounting (`/key`).
    #[serde(rename = "openrouter")]
    OpenRouter,
    /// Deterministic offline provider used by tests and local development only.
    Mock,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderKind::OpenAiCompatible => "openai_compatible",
            ProviderKind::OpenRouter => "openrouter",
            ProviderKind::Mock => "mock",
        }
    }

    pub fn parse(value: &str) -> ProviderKind {
        match value {
            "openrouter" => ProviderKind::OpenRouter,
            "mock" => ProviderKind::Mock,
            _ => ProviderKind::OpenAiCompatible,
        }
    }
}

/// A configured upstream. Credentials deliberately live in the vault, never in
/// this row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: Id,
    /// Short stable slug used in public model ids, e.g. `zai`, `nvidia`.
    pub slug: String,
    pub display_name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub enabled: bool,
    pub builtin: bool,
    pub created_at: DateTime<Utc>,
}

impl ProviderConfig {
    pub fn new(slug: &str, display_name: &str, kind: ProviderKind, base_url: &str) -> Self {
        Self {
            id: new_id(),
            slug: slug.to_string(),
            display_name: display_name.to_string(),
            kind,
            base_url: base_url.to_string(),
            enabled: true,
            builtin: false,
            created_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    /// Credentials present and the last validation succeeded.
    Active,
    /// Manually switched off by the user.
    Disabled,
    /// Token or subscription expired; needs reconnect.
    Expired,
    /// Provider rejected the stored credentials.
    Invalid,
    /// Added but not yet validated.
    Unverified,
}

impl AccountStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            AccountStatus::Active => "active",
            AccountStatus::Disabled => "disabled",
            AccountStatus::Expired => "expired",
            AccountStatus::Invalid => "invalid",
            AccountStatus::Unverified => "unverified",
        }
    }

    pub fn parse(value: &str) -> AccountStatus {
        match value {
            "active" => AccountStatus::Active,
            "disabled" => AccountStatus::Disabled,
            "expired" => AccountStatus::Expired,
            "invalid" => AccountStatus::Invalid,
            _ => AccountStatus::Unverified,
        }
    }

    pub fn is_routable(&self) -> bool {
        matches!(self, AccountStatus::Active | AccountStatus::Unverified)
    }
}

/// One connected provider account. Multiple accounts may exist per provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: Id,
    pub user_id: Id,
    pub provider_id: Id,
    pub label: String,
    /// Provider-side identity (email, org id, key alias) when known.
    pub external_id: Option<String>,
    pub status: AccountStatus,
    pub enabled: bool,
    /// Lower value wins for priority routing.
    pub priority: i32,
    pub plan: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_validated_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Account {
    pub fn new(user_id: &str, provider_id: &str, label: &str, priority: i32) -> Self {
        let now = Utc::now();
        Self {
            id: new_id(),
            user_id: user_id.to_string(),
            provider_id: provider_id.to_string(),
            label: label.to_string(),
            external_id: None,
            status: AccountStatus::Unverified,
            enabled: true,
            priority,
            plan: None,
            expires_at: None,
            last_validated_at: None,
            last_error: None,
            created_at: now,
            updated_at: now,
        }
    }
}

/// How a credential authenticates against an upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialScheme {
    ApiKey,
    OAuthBearer,
    /// Provider-specific bundle (for example `{ "api_key": "...", "team": "..." }`).
    Composite,
}

impl CredentialScheme {
    pub fn as_str(&self) -> &'static str {
        match self {
            CredentialScheme::ApiKey => "api_key",
            CredentialScheme::OAuthBearer => "oauth_bearer",
            CredentialScheme::Composite => "composite",
        }
    }

    pub fn parse(value: &str) -> CredentialScheme {
        match value {
            "oauth_bearer" => CredentialScheme::OAuthBearer,
            "composite" => CredentialScheme::Composite,
            _ => CredentialScheme::ApiKey,
        }
    }
}

/// Ciphertext plus the metadata needed to decrypt it. The plaintext never
/// leaves the process that decrypted it.
#[derive(Debug, Clone)]
pub struct StoredCredential {
    pub account_id: Id,
    pub scheme: CredentialScheme,
    /// AES-256-GCM envelope produced by the vault.
    pub ciphertext: Vec<u8>,
    /// Additional authenticated data binding the ciphertext to its owner.
    pub aad: String,
    pub key_version: i32,
    pub updated_at: DateTime<Utc>,
}

/// A model as offered by upstream, with a stable internal identifier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSpec {
    /// Internal id, `provider_slug/upstream_id`, e.g. `zai/glm-5.3`.
    pub id: String,
    pub provider_id: Id,
    pub provider_slug: String,
    /// The identifier actually sent upstream.
    pub upstream_id: String,
    pub display_name: String,
    pub context_window: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub input_per_mtok: Option<f64>,
    pub output_per_mtok: Option<f64>,
    /// Only `Some(true)` when the provider's own catalogue says a free tier exists.
    pub free_tier: Option<bool>,
    pub capabilities: Capabilities,
    pub available: bool,
    pub discovered_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ModelSpec {
    pub fn internal_id(provider_slug: &str, upstream_id: &str) -> String {
        format!("{provider_slug}/{upstream_id}")
    }
}

/// Different providers express quota in different units. `available` is false
/// whenever the provider exposes no quota API; the UI must show "unavailable"
/// rather than a fabricated number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaKind {
    Requests,
    Tokens,
    Credits,
    PercentRemaining,
    Unknown,
}

impl QuotaKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            QuotaKind::Requests => "requests",
            QuotaKind::Tokens => "tokens",
            QuotaKind::Credits => "credits",
            QuotaKind::PercentRemaining => "percent_remaining",
            QuotaKind::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> QuotaKind {
        match value {
            "requests" => QuotaKind::Requests,
            "tokens" => QuotaKind::Tokens,
            "credits" => QuotaKind::Credits,
            "percent_remaining" => QuotaKind::PercentRemaining,
            _ => QuotaKind::Unknown,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub id: Id,
    pub account_id: Id,
    pub model_id: Option<String>,
    pub kind: QuotaKind,
    pub total: Option<f64>,
    pub remaining: Option<f64>,
    pub used: Option<f64>,
    pub unit: Option<String>,
    pub resets_at: Option<DateTime<Utc>>,
    /// Where the numbers came from, e.g. `GET /v1/usage` or `response headers`.
    pub source: String,
    /// False when the provider publishes no quota API.
    pub available: bool,
    pub captured_at: DateTime<Utc>,
}

impl QuotaSnapshot {
    pub fn unavailable(account_id: &str, source: &str) -> Self {
        Self {
            id: new_id(),
            account_id: account_id.to_string(),
            model_id: None,
            kind: QuotaKind::Unknown,
            total: None,
            remaining: None,
            used: None,
            unit: None,
            resets_at: None,
            source: source.to_string(),
            available: false,
            captured_at: Utc::now(),
        }
    }

    /// Fraction of quota left, when both numbers are known.
    pub fn remaining_fraction(&self) -> Option<f64> {
        match (self.total, self.remaining) {
            (Some(total), Some(remaining)) if total > 0.0 => {
                Some((remaining / total).clamp(0.0, 1.0))
            }
            _ => None,
        }
    }
}

/// A named, ordered fallback chain. `alias` is what clients send as `model`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelChain {
    pub id: Id,
    pub user_id: Id,
    pub alias: String,
    /// Internal model ids in priority order.
    pub steps: Vec<String>,
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
}

impl ModelChain {
    pub fn new(user_id: &str, alias: &str, steps: Vec<String>) -> Self {
        Self {
            id: new_id(),
            user_id: user_id.to_string(),
            alias: alias.to_string(),
            steps,
            is_default: false,
            created_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyKind {
    /// Used by AI clients against `/v1/*`.
    Client,
    /// Used by the dashboard against `/admin/*`. Always kept separate from
    /// client keys so a leaked client key can never administer the gateway.
    Admin,
}

impl ApiKeyKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ApiKeyKind::Client => "client",
            ApiKeyKind::Admin => "admin",
        }
    }

    pub fn parse(value: &str) -> ApiKeyKind {
        match value {
            "admin" => ApiKeyKind::Admin,
            _ => ApiKeyKind::Client,
        }
    }
}

/// A stored API key. Only the SHA-256 hash is persisted; the plaintext is shown
/// once at creation time and is never recoverable afterwards.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyRecord {
    pub id: Id,
    pub user_id: Id,
    pub name: String,
    /// Non-secret prefix (`pgk_ab12…`) used to identify a key in the UI.
    pub prefix: String,
    #[serde(skip_serializing)]
    pub hash: String,
    pub kind: ApiKeyKind,
    pub enabled: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub allowed_models: Vec<String>,
    pub allowed_providers: Vec<String>,
    /// Requests per minute, enforced in-process.
    pub requests_per_minute: Option<u32>,
    pub token_budget: Option<i64>,
    pub tokens_used: i64,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewApiKey {
    pub user_id: Id,
    pub name: String,
    pub prefix: String,
    pub hash: String,
    pub kind: ApiKeyKind,
    pub expires_at: Option<DateTime<Utc>>,
    pub allowed_models: Vec<String>,
    pub allowed_providers: Vec<String>,
    pub requests_per_minute: Option<u32>,
    pub token_budget: Option<i64>,
}

/// A request outcome. Prompt and response bodies are intentionally absent:
/// storing them is opt-in and off by default.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestLogEntry {
    pub id: Id,
    pub user_id: Id,
    pub api_key_id: Option<Id>,
    pub requested_model: String,
    pub provider_id: Option<Id>,
    pub account_id: Option<Id>,
    pub model_id: Option<String>,
    pub status: u16,
    pub error_code: Option<String>,
    pub duration_ms: i64,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub retries: i32,
    pub streamed: bool,
    pub routing_reason: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl RequestLogEntry {
    pub fn new(user_id: &str, requested_model: &str) -> Self {
        Self {
            id: new_id(),
            user_id: user_id.to_string(),
            api_key_id: None,
            requested_model: requested_model.to_string(),
            provider_id: None,
            account_id: None,
            model_id: None,
            status: 200,
            error_code: None,
            duration_ms: 0,
            prompt_tokens: None,
            completion_tokens: None,
            retries: 0,
            streamed: false,
            routing_reason: None,
            created_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageAggregate {
    pub day: String,
    pub provider_id: Option<Id>,
    pub account_id: Option<Id>,
    pub model_id: Option<String>,
    pub requests: i64,
    pub failures: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OverviewStats {
    pub providers: i64,
    pub accounts: i64,
    pub accounts_healthy: i64,
    pub accounts_expired: i64,
    pub models: i64,
    pub models_available: i64,
    pub requests_24h: i64,
    pub failures_24h: i64,
    pub prompt_tokens_24h: i64,
    pub completion_tokens_24h: i64,
    pub avg_latency_ms: f64,
    pub recent_errors: Vec<RequestLogEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_need_is_enforced() {
        let caps = Capabilities {
            streaming: true,
            tools: false,
            images: false,
            reasoning: false,
        };
        assert!(caps.supports(&CapabilityNeed {
            streaming: true,
            ..Default::default()
        }));
        assert!(!caps.supports(&CapabilityNeed {
            tools: true,
            ..Default::default()
        }));
    }

    #[test]
    fn quota_fraction_is_bounded() {
        let mut q = QuotaSnapshot::unavailable("acc", "test");
        q.total = Some(100.0);
        q.remaining = Some(25.0);
        assert_eq!(q.remaining_fraction(), Some(0.25));
        q.remaining = Some(400.0);
        assert_eq!(q.remaining_fraction(), Some(1.0));
    }
}
