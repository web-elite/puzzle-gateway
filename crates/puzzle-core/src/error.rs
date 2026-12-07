//! Error taxonomy shared by every layer.
//!
//! Adapters normalise their failures into [`Error`] so the HTTP layer can render
//! a single, documented error envelope for OpenAI-compatible, Anthropic-compatible
//! and administrative clients alike.

use serde::Serialize;

pub type Result<T> = std::result::Result<T, Error>;

/// The canonical gateway error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("unauthorized")]
    Unauthorized,

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("no eligible route for model '{0}'")]
    NoRoute(String),

    #[error("capability not supported: {0}")]
    Unsupported(String),

    #[error("rate limited")]
    RateLimited { retry_after_ms: Option<u64> },

    #[error("upstream error ({provider}{status_suffix}): {message}", status_suffix = status.map(|s| format!(", status {s}")).unwrap_or_default())]
    Upstream {
        provider: String,
        status: Option<u16>,
        code: String,
        message: String,
        retryable: bool,
    },

    #[error("service unavailable: {0}")]
    Unavailable(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl Error {
    /// HTTP status code returned to the client.
    pub fn status_code(&self) -> u16 {
        match self {
            Error::InvalidRequest(_) => 400,
            Error::Unauthorized => 401,
            Error::Forbidden(_) => 403,
            Error::NotFound(_) => 404,
            Error::Conflict(_) => 409,
            Error::NoRoute(_) => 404,
            Error::Unsupported(_) => 400,
            Error::RateLimited { .. } => 429,
            Error::Upstream { status, .. } => status.unwrap_or(502),
            Error::Unavailable(_) => 503,
            Error::Internal(_) => 500,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Error::InvalidRequest(_) => "invalid_request_error",
            Error::Unauthorized => "authentication_error",
            Error::Forbidden(_) => "permission_error",
            Error::NotFound(_) | Error::NoRoute(_) => "not_found_error",
            Error::Conflict(_) => "conflict_error",
            Error::Unsupported(_) => "unsupported_capability_error",
            Error::RateLimited { .. } => "rate_limit_error",
            Error::Upstream { .. } => "upstream_error",
            Error::Unavailable(_) => "overloaded_error",
            Error::Internal(_) => "api_error",
        }
    }

    /// Stable machine-readable code. Clients may branch on this value.
    pub fn code(&self) -> String {
        match self {
            Error::InvalidRequest(_) => "invalid_request".into(),
            Error::Unauthorized => "unauthorized".into(),
            Error::Forbidden(_) => "forbidden".into(),
            Error::NotFound(_) => "not_found".into(),
            Error::Conflict(_) => "conflict".into(),
            Error::NoRoute(_) => "no_route".into(),
            Error::Unsupported(_) => "unsupported_capability".into(),
            Error::RateLimited { .. } => "rate_limited".into(),
            Error::Upstream { code, .. } => code.clone(),
            Error::Unavailable(_) => "unavailable".into(),
            Error::Internal(_) => "internal".into(),
        }
    }

    /// Whether the router may try another candidate for this failure.
    ///
    /// Client errors are never retried, because a malformed request stays
    /// malformed no matter which account serves it.
    pub fn retryable(&self) -> bool {
        match self {
            Error::Upstream { retryable, .. } => *retryable,
            Error::RateLimited { .. } | Error::Unavailable(_) => true,
            _ => false,
        }
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Error::RateLimited { retry_after_ms } => *retry_after_ms,
            _ => None,
        }
    }

    pub fn envelope(&self) -> ErrorEnvelope {
        ErrorEnvelope {
            error: ErrorBody {
                message: self.to_string(),
                kind: self.kind().to_string(),
                code: Some(self.code()),
            },
        }
    }
}

/// Anthropic-compatible error envelope; the message text is reworded by callers.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorBody {
    pub message: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub code: Option<String>,
}

impl From<serde_json::Error> for Error {
    fn from(value: serde_json::Error) -> Self {
        Error::InvalidRequest(format!("malformed JSON body: {value}"))
    }
}
