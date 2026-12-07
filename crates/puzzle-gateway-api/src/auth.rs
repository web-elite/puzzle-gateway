//! Bearer-key authentication.
//!
//! * Client keys (`pgk_*_client_*`) may only reach `/v1/*`.
//! * Admin keys (`pgk_*_admin_*`) may only reach `/admin/api/*`.
//!
//! The two kinds are stored in the same table but are checked against the
//! requested surface, so a leaked client key cannot read accounts, create keys
//! or change routing.
//!
//! Only the SHA-256 hash of a key is persisted; a lookup hashes the presented
//! value and compares it with the stored hash.

use axum::extract::{Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;

use puzzle_core::domain::{ApiKeyKind, ApiKeyRecord};
use puzzle_core::Error;
use puzzle_vault::hash_api_key;

use crate::service::AppState;
use crate::ApiError;

/// The authenticated caller, attached to the request extensions.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub key: ApiKeyRecord,
}

impl AuthContext {
    pub fn user_id(&self) -> &str {
        &self.key.user_id
    }

    pub fn key_id(&self) -> &str {
        &self.key.id
    }
}

pub async fn require_client(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> std::result::Result<Response, ApiError> {
    require(&state, request, next, ApiKeyKind::Client).await
}

pub async fn require_admin(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> std::result::Result<Response, ApiError> {
    require(&state, request, next, ApiKeyKind::Admin).await
}

async fn require(
    state: &AppState,
    mut request: Request,
    next: Next,
    expected: ApiKeyKind,
) -> std::result::Result<Response, ApiError> {
    let presented = presented_key(&request).ok_or(Error::Unauthorized)?;
    let hash = hash_api_key(&presented);

    let record = state
        .repo
        .find_api_key_by_hash(&hash)
        .await
        .map_err(ApiError)?
        .ok_or(Error::Unauthorized)?;

    if !record.enabled {
        return Err(ApiError(Error::Forbidden(
            "this API key is disabled".into(),
        )));
    }
    if record.kind != expected {
        return Err(ApiError(Error::Forbidden(match expected {
            ApiKeyKind::Admin => "an admin key is required for this endpoint".into(),
            ApiKeyKind::Client => "a client key is required for this endpoint".into(),
        })));
    }
    if let Some(expires_at) = record.expires_at {
        if expires_at <= chrono::Utc::now() {
            return Err(ApiError(Error::Forbidden(
                "this API key has expired".into(),
            )));
        }
    }

    state.check_limits(&record).map_err(ApiError)?;

    request.extensions_mut().insert(AuthContext { key: record });
    Ok(next.run(request).await)
}

/// Accepts both `Authorization: Bearer …` (OpenAI style) and `x-api-key`
/// (Anthropic SDK style).
fn presented_key(request: &Request) -> Option<String> {
    if let Some(value) = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        if let Some(token) = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
        {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    request
        .headers()
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[allow(dead_code)]
fn _key_kind_is_comparable() {
    let _ = ApiKeyKind::Client == ApiKeyKind::Admin;
}
