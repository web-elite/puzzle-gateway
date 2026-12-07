//! Administrative API used by the dashboard.
//!
//! Every route here requires an **admin** key, which is a different key kind
//! from the client keys used against `/v1/*`. That separation is what stops a
//! leaked client key from reading accounts or minting new keys.
//!
//! Secrets: an upstream credential is accepted here, sealed by the vault, and
//! never returned again. API key plaintext is returned exactly once, at creation.

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use axum::Json;
use chrono::{DateTime, Utc};
use puzzle_core::domain::{
    Account, ApiKeyKind, CredentialScheme, ModelChain, NewApiKey, ProviderConfig, ProviderKind,
    StoredCredential,
};
use puzzle_core::Error;
use puzzle_providers::validate_base_url;
use puzzle_vault::{account_aad, generate_api_key};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthContext;
use crate::service::AppState;
use crate::{ApiError, ApiResult};

fn to_json<T: serde::Serialize>(value: T) -> ApiResult<Json<Value>> {
    serde_json::to_value(value).map(Json).map_err(|error| {
        ApiError(Error::Internal(format!(
            "cannot serialize response: {error}"
        )))
    })
}

pub async fn overview(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let stats = state.repo.overview(ctx.user_id()).await.map_err(ApiError)?;
    let mut payload = serde_json::to_value(&stats)
        .map_err(|error| ApiError(Error::Internal(error.to_string())))?;
    payload["routing_policy"] = json!(state.router.policy().as_str());
    Ok(Json(payload))
}

// ---------------------------------------------------------------------------
// providers
// ---------------------------------------------------------------------------

pub async fn list_providers(
    State(state): State<AppState>,
    Extension(_ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let providers = state.repo.list_providers().await.map_err(ApiError)?;
    to_json(providers)
}

#[derive(Debug, Deserialize)]
pub struct CreateProviderBody {
    pub slug: String,
    pub display_name: String,
    pub base_url: String,
}

pub async fn create_provider(
    State(state): State<AppState>,
    Json(body): Json<CreateProviderBody>,
) -> ApiResult<Json<Value>> {
    let slug = body.slug.trim().to_ascii_lowercase();
    if slug.is_empty()
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ApiError(Error::InvalidRequest(
            "provider slug must contain only letters, digits, '-' or '_'".into(),
        )));
    }
    let base_url = body.base_url.trim().to_string();
    // SSRF guard: this is the only place a base URL enters the system.
    validate_base_url(&base_url, state.config.allow_private_upstreams).map_err(ApiError)?;

    if state
        .repo
        .get_provider_by_slug(&slug)
        .await
        .map_err(ApiError)?
        .is_some()
    {
        return Err(ApiError(Error::Conflict(format!(
            "provider '{slug}' already exists"
        ))));
    }

    let provider = ProviderConfig::new(
        &slug,
        body.display_name.trim(),
        ProviderKind::OpenAiCompatible,
        &base_url,
    );
    state
        .repo
        .upsert_provider(&provider)
        .await
        .map_err(ApiError)?;

    let all = state.repo.list_providers().await.map_err(ApiError)?;
    let failures = state.reload_providers(&all);
    if let Some((_, message)) = failures.iter().find(|(failed, _)| failed == &slug) {
        return Err(ApiError(Error::InvalidRequest(message.clone())));
    }

    to_json(provider)
}

// ---------------------------------------------------------------------------
// accounts
// ---------------------------------------------------------------------------

pub async fn list_accounts(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let accounts = state
        .repo
        .list_accounts(ctx.user_id())
        .await
        .map_err(ApiError)?;
    to_json(accounts)
}

#[derive(Debug, Deserialize)]
pub struct CreateAccountBody {
    pub provider_slug: String,
    pub label: String,
    #[serde(default)]
    pub priority: Option<i32>,
    pub api_key: String,
}

pub async fn create_account(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<CreateAccountBody>,
) -> ApiResult<Json<Value>> {
    let provider = state
        .repo
        .get_provider_by_slug(body.provider_slug.trim())
        .await
        .map_err(ApiError)?
        .ok_or_else(|| {
            ApiError(Error::NotFound(format!(
                "provider '{}' is not configured",
                body.provider_slug
            )))
        })?;

    let secret = body.api_key.trim();
    if secret.is_empty() {
        return Err(ApiError(Error::InvalidRequest(
            "'api_key' must not be empty".into(),
        )));
    }
    let label = body.label.trim();
    if label.is_empty() {
        return Err(ApiError(Error::InvalidRequest(
            "'label' must not be empty".into(),
        )));
    }

    let account = Account::new(
        ctx.user_id(),
        &provider.id,
        label,
        body.priority.unwrap_or(100),
    );
    let aad = account_aad(&account.id);
    let ciphertext = state
        .cipher
        .seal(secret.as_bytes(), &aad)
        .map_err(ApiError)?;
    let credential = StoredCredential {
        account_id: account.id.clone(),
        scheme: CredentialScheme::ApiKey,
        ciphertext,
        aad,
        key_version: state.cipher.key_version(),
        updated_at: Utc::now(),
    };

    state
        .repo
        .insert_account(&account, Some(&credential))
        .await
        .map_err(ApiError)?;

    // The plaintext key is never echoed back and never logged.
    to_json(json!({
        "id": account.id,
        "label": account.label,
        "provider": provider.slug,
        "status": account.status,
        "enabled": account.enabled,
        "priority": account.priority,
    }))
}

pub async fn delete_account(
    State(state): State<AppState>,
    Extension(_ctx): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.repo.delete_account(&id).await.map_err(ApiError)?;
    Ok(Json(json!({"deleted": id})))
}

pub async fn validate_account(
    State(state): State<AppState>,
    Extension(_ctx): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let validation = state.validate_account(&id).await.map_err(ApiError)?;
    Ok(Json(json!({
        "ok": validation.ok,
        "message": validation.message,
        "plan": validation.plan,
        "external_id": validation.external_id,
    })))
}

#[derive(Debug, Deserialize)]
pub struct EnabledBody {
    pub enabled: bool,
}

pub async fn set_account_enabled(
    State(state): State<AppState>,
    Extension(_ctx): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(body): Json<EnabledBody>,
) -> ApiResult<Json<Value>> {
    state
        .repo
        .set_account_enabled(&id, body.enabled)
        .await
        .map_err(ApiError)?;
    Ok(Json(json!({"id": id, "enabled": body.enabled})))
}

// ---------------------------------------------------------------------------
// models
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ProviderQuery {
    #[serde(default)]
    pub provider: Option<String>,
}

pub async fn list_models(
    State(state): State<AppState>,
    Extension(_ctx): Extension<AuthContext>,
    Query(query): Query<ProviderQuery>,
) -> ApiResult<Json<Value>> {
    let models = state
        .repo
        .list_models(query.provider.as_deref())
        .await
        .map_err(ApiError)?;
    to_json(models)
}

pub async fn refresh_models(
    State(state): State<AppState>,
    Extension(_ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let providers = state.repo.list_providers().await.map_err(ApiError)?;
    let mut results = Vec::new();
    for provider in providers {
        match state.refresh_provider_models(&provider).await {
            Ok(count) => results.push(json!({"provider": provider.slug, "models": count})),
            Err(error) => {
                results.push(json!({"provider": provider.slug, "error": error.to_string()}))
            }
        }
    }
    Ok(Json(json!({"results": results})))
}

// ---------------------------------------------------------------------------
// client / admin API keys
// ---------------------------------------------------------------------------

pub async fn list_api_keys(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let keys = state
        .repo
        .list_api_keys(ctx.user_id())
        .await
        .map_err(ApiError)?;
    to_json(keys)
}

#[derive(Debug, Deserialize)]
pub struct CreateKeyBody {
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_providers: Vec<String>,
    #[serde(default)]
    pub requests_per_minute: Option<u32>,
    #[serde(default)]
    pub token_budget: Option<i64>,
}

pub async fn create_api_key(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<CreateKeyBody>,
) -> ApiResult<Response> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError(Error::InvalidRequest(
            "'name' must not be empty".into(),
        )));
    }
    let kind = ApiKeyKind::parse(body.kind.as_deref().unwrap_or("client"));
    let material = generate_api_key("local", kind.as_str());
    let record = state
        .repo
        .create_api_key(NewApiKey {
            user_id: ctx.user_id().to_string(),
            name: name.to_string(),
            prefix: material.prefix.clone(),
            hash: material.hash.clone(),
            kind,
            expires_at: body.expires_at,
            allowed_models: body.allowed_models,
            allowed_providers: body.allowed_providers,
            requests_per_minute: body.requests_per_minute,
            token_budget: body.token_budget,
        })
        .await
        .map_err(ApiError)?;

    let payload = json!({
        "key": material.plaintext.as_str(),
        "record": record,
        "notice": "store this key now; only its hash is kept"
    });
    let mut response = Json(payload).into_response();
    crate::no_store(&mut response);
    Ok(response)
}

pub async fn revoke_api_key(
    State(state): State<AppState>,
    Extension(_ctx): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.repo.revoke_api_key(&id).await.map_err(ApiError)?;
    Ok(Json(json!({"revoked": id})))
}

// ---------------------------------------------------------------------------
// routing chains
// ---------------------------------------------------------------------------

pub async fn list_chains(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let chains = state
        .repo
        .list_chains(ctx.user_id())
        .await
        .map_err(ApiError)?;
    to_json(chains)
}

#[derive(Debug, Deserialize)]
pub struct ChainBody {
    pub alias: String,
    pub steps: Vec<String>,
    #[serde(default)]
    pub is_default: bool,
}

pub async fn upsert_chain(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<ChainBody>,
) -> ApiResult<Json<Value>> {
    let alias = body.alias.trim().to_ascii_lowercase();
    if alias.is_empty()
        || !alias
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ApiError(Error::InvalidRequest(
            "chain alias must contain only letters, digits, '-' or '_'".into(),
        )));
    }
    if body.steps.is_empty() {
        return Err(ApiError(Error::InvalidRequest(
            "a chain needs at least one step".into(),
        )));
    }

    let mut chain = ModelChain::new(ctx.user_id(), &alias, body.steps.clone());
    chain.is_default = body.is_default;
    state.repo.upsert_chain(&chain).await.map_err(ApiError)?;
    to_json(chain)
}

pub async fn delete_chain(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(alias): Path<String>,
) -> ApiResult<Json<Value>> {
    state
        .repo
        .delete_chain(ctx.user_id(), &alias)
        .await
        .map_err(ApiError)?;
    Ok(Json(json!({"deleted": alias})))
}

// ---------------------------------------------------------------------------
// telemetry and diagnostics
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct LimitQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

pub async fn list_logs(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Query(query): Query<LimitQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(100).clamp(1, 1_000);
    let logs = state
        .repo
        .list_request_logs(ctx.user_id(), limit)
        .await
        .map_err(ApiError)?;
    to_json(logs)
}

#[derive(Debug, Deserialize)]
pub struct DaysQuery {
    #[serde(default)]
    pub days: Option<i64>,
}

pub async fn usage(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Query(query): Query<DaysQuery>,
) -> ApiResult<Json<Value>> {
    let days = query.days.unwrap_or(30).clamp(1, 365);
    let series = state
        .repo
        .usage_series(ctx.user_id(), days)
        .await
        .map_err(ApiError)?;
    to_json(series)
}

pub async fn diagnostics(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let providers = state.repo.list_providers().await.map_err(ApiError)?;
    let accounts = state
        .repo
        .list_accounts(ctx.user_id())
        .await
        .map_err(ApiError)?;
    let models = state.repo.list_models(None).await.map_err(ApiError)?;
    let registered = state.provider_slugs();

    let providers: Vec<Value> = providers
        .iter()
        .map(|provider| {
            json!({
                "slug": provider.slug,
                "display_name": provider.display_name,
                "kind": provider.kind,
                "base_url": provider.base_url,
                "enabled": provider.enabled,
                "builtin": provider.builtin,
                "registered": registered.iter().any(|slug| slug == &provider.slug),
            })
        })
        .collect();

    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "bind": state.config.bind.to_string(),
        "database": state.config.db_url,
        "routing_policy": state.router.policy().as_str(),
        "mock_provider_enabled": state.config.enable_mock_provider,
        "private_upstreams_allowed": state.config.allow_private_upstreams,
        "providers": providers,
        "accounts": accounts.len(),
        "models": models.len(),
    })))
}
