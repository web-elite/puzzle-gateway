//! HTTP surface of Puzzle Gateway.
//!
//! Three client families are served from one binary:
//!
//! * `/v1/chat/completions`, `/v1/models`, `/v1/responses` — OpenAI-compatible.
//! * `/v1/messages` — Anthropic Messages compatible.
//! * `/admin/api/*` — the dashboard, guarded by a *separate* admin key kind.
//!
//! All three share the same routing/execution engine in [`service`], so a
//! request is authenticated, routed, executed, accounted and logged exactly
//! once regardless of which wire protocol the client speaks.

pub mod admin;
pub mod anthropic;
pub mod auth;
pub mod openai;
pub mod service;

use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{middleware, Json, Router};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

use puzzle_core::Error;

pub use service::AppState;

/// Newtype so the core error taxonomy can implement `IntoResponse` here
/// without `puzzle-core` depending on axum.
pub struct ApiError(pub Error);

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let retry_after = self.0.retry_after_ms();
        let mut response = (status, Json(self.0.envelope())).into_response();
        if let Some(ms) = retry_after {
            if let Ok(value) = header::HeaderValue::from_str(&ms.div_ceil(1000).to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
        }
        response
    }
}

pub type ApiResult<T> = std::result::Result<T, ApiError>;

/// Builds the full application router.
pub fn build_router(state: AppState) -> Router {
    let admin = Router::new()
        .route("/overview", get(admin::overview))
        .route(
            "/providers",
            get(admin::list_providers).post(admin::create_provider),
        )
        .route(
            "/accounts",
            get(admin::list_accounts).post(admin::create_account),
        )
        .route(
            "/accounts/{id}",
            axum::routing::delete(admin::delete_account),
        )
        .route(
            "/accounts/{id}/validate",
            axum::routing::post(admin::validate_account),
        )
        .route(
            "/accounts/{id}/enabled",
            axum::routing::post(admin::set_account_enabled),
        )
        .route("/models", get(admin::list_models))
        .route(
            "/models/refresh",
            axum::routing::post(admin::refresh_models),
        )
        .route(
            "/api-keys",
            get(admin::list_api_keys).post(admin::create_api_key),
        )
        .route(
            "/api-keys/{id}",
            axum::routing::delete(admin::revoke_api_key),
        )
        .route("/chains", get(admin::list_chains).post(admin::upsert_chain))
        .route(
            "/chains/{alias}",
            axum::routing::delete(admin::delete_chain),
        )
        .route("/logs", get(admin::list_logs))
        .route("/usage", get(admin::usage))
        .route("/diagnostics", get(admin::diagnostics))
        .fallback(admin_not_found)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_admin,
        ))
        // Outermost layer: even the 401 and 404 shapes from this subtree must
        // never be cached by a browser or an intermediary.
        .layer(middleware::from_fn(no_store_admin));

    let client = Router::new()
        .route(
            "/chat/completions",
            axum::routing::post(openai::chat_completions),
        )
        .route("/models", get(openai::list_models))
        .route("/responses", axum::routing::post(openai::responses))
        .route("/messages", axum::routing::post(anthropic::messages))
        .fallback(client_not_found)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_client,
        ));

    let cors = if state.config.cors_origins.is_empty() {
        None
    } else {
        let origins: Vec<header::HeaderValue> = state
            .config
            .cors_origins
            .iter()
            .filter_map(|origin| origin.parse().ok())
            .collect();
        Some(CorsLayer::new().allow_origin(AllowOrigin::list(origins)))
    };

    let mut router = Router::new()
        .route("/healthz", get(health))
        .nest("/admin/api", admin)
        .nest("/v1", client)
        .layer(DefaultBodyLimit::max(state.config.max_body_bytes))
        .layer(TraceLayer::new_for_http());

    if let Some(cors) = cors {
        router = router.layer(cors);
    }

    if let Some(dir) = state.config.web_dir.clone() {
        if dir.is_dir() {
            let index = dir.join("index.html");
            router = router.fallback_service(
                tower_http::services::ServeDir::new(dir)
                    .fallback(tower_http::services::ServeFile::new(index)),
            );
        }
    }

    router.with_state(state)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "service": "puzzle-gateway",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn client_not_found() -> ApiError {
    ApiError(Error::NotFound("unknown gateway endpoint".into()))
}

async fn admin_not_found() -> ApiError {
    ApiError(Error::NotFound("unknown admin endpoint".into()))
}

/// Every admin response is user-specific configuration, so none of it is
/// cacheable. Applied as middleware rather than per handler so a newly added
/// admin route cannot forget it.
async fn no_store_admin(request: Request, next: middleware::Next) -> Response {
    let mut response = next.run(request).await;
    no_store(&mut response);
    response
}

/// Every response that carries user-specific data must not be cached.
pub fn no_store(response: &mut Response) {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
}
