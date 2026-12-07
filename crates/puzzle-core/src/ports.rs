//! Storage port.
//!
//! Business logic depends on this trait, never on SQL or on a specific engine.
//! `puzzle-storage` provides the SQLite adapter; a PostgreSQL adapter implements
//! the same trait without any change in the router, API or account layers.
//!
//! Isolation rule: every method that returns user-owned data takes a `user_id`,
//! and the adapter must filter on it. Callers never pass a client-supplied id
//! without also passing the authenticated user.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::{
    Account, AccountStatus, ApiKeyRecord, ModelChain, ModelSpec, NewApiKey, OverviewStats,
    ProviderConfig, QuotaSnapshot, RequestLogEntry, StoredCredential, UsageAggregate, User,
    UserRole,
};
use crate::Result;

/// An account joined with the provider information the UI and router need.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AccountView {
    pub account: Account,
    pub provider_slug: String,
    pub provider_name: String,
    pub quota: Option<QuotaSnapshot>,
}

#[async_trait]
pub trait Repository: Send + Sync {
    // ---- users -----------------------------------------------------------
    async fn ensure_user(&self, email: &str, display_name: &str, role: UserRole) -> Result<User>;
    async fn get_user(&self, id: &str) -> Result<Option<User>>;

    // ---- providers -------------------------------------------------------
    async fn upsert_provider(&self, provider: &ProviderConfig) -> Result<()>;
    async fn list_providers(&self) -> Result<Vec<ProviderConfig>>;
    async fn get_provider_by_slug(&self, slug: &str) -> Result<Option<ProviderConfig>>;

    // ---- accounts --------------------------------------------------------
    async fn insert_account(
        &self,
        account: &Account,
        credential: Option<&StoredCredential>,
    ) -> Result<()>;
    async fn list_accounts(&self, user_id: &str) -> Result<Vec<AccountView>>;
    /// Every enabled account across all users. Used only by the background
    /// quota poller, which must refresh each account exactly once.
    async fn list_all_accounts(&self) -> Result<Vec<Account>>;
    async fn get_account(&self, id: &str) -> Result<Option<Account>>;
    async fn set_account_enabled(&self, id: &str, enabled: bool) -> Result<()>;
    async fn set_account_status(
        &self,
        id: &str,
        status: AccountStatus,
        plan: Option<&str>,
        external_id: Option<&str>,
        expires_at: Option<DateTime<Utc>>,
        error: Option<&str>,
    ) -> Result<()>;
    async fn delete_account(&self, id: &str) -> Result<()>;

    // ---- credentials -----------------------------------------------------
    async fn put_credential(&self, credential: &StoredCredential) -> Result<()>;
    async fn get_credential(&self, account_id: &str) -> Result<Option<StoredCredential>>;

    // ---- model catalogue -------------------------------------------------
    async fn upsert_models(&self, models: &[ModelSpec]) -> Result<()>;
    async fn list_models(&self, provider_id: Option<&str>) -> Result<Vec<ModelSpec>>;
    async fn set_model_available(&self, id: &str, available: bool) -> Result<()>;

    // ---- quota -----------------------------------------------------------
    async fn insert_quota(&self, quota: &QuotaSnapshot) -> Result<()>;
    async fn latest_quota(&self, account_id: &str) -> Result<Option<QuotaSnapshot>>;

    // ---- routing chains --------------------------------------------------
    async fn list_chains(&self, user_id: &str) -> Result<Vec<ModelChain>>;
    async fn upsert_chain(&self, chain: &ModelChain) -> Result<()>;
    async fn delete_chain(&self, user_id: &str, alias: &str) -> Result<()>;

    // ---- client API keys -------------------------------------------------
    async fn create_api_key(&self, key: NewApiKey) -> Result<ApiKeyRecord>;
    async fn find_api_key_by_hash(&self, hash: &str) -> Result<Option<ApiKeyRecord>>;
    async fn list_api_keys(&self, user_id: &str) -> Result<Vec<ApiKeyRecord>>;
    async fn revoke_api_key(&self, id: &str) -> Result<()>;
    async fn add_api_key_usage(&self, id: &str, tokens: i64) -> Result<()>;

    // ---- telemetry -------------------------------------------------------
    async fn insert_request_log(&self, entry: &RequestLogEntry) -> Result<()>;
    async fn list_request_logs(&self, user_id: &str, limit: i64) -> Result<Vec<RequestLogEntry>>;
    async fn record_usage(&self, day: &str, entry: &RequestLogEntry) -> Result<()>;
    async fn usage_series(&self, user_id: &str, days: i64) -> Result<Vec<UsageAggregate>>;
    async fn overview(&self, user_id: &str) -> Result<OverviewStats>;
}
