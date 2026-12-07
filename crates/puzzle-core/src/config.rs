//! Runtime configuration.
//!
//! Everything is overridable by environment variable so the same binary runs
//! locally, in Docker and under systemd without recompilation. Nothing secret is
//! read from a checked-in file: the master key comes from the environment or a
//! key file created with owner-only permissions.

use std::net::SocketAddr;
use std::path::PathBuf;

use crate::{Error, Result};

/// Where the credential-encryption master key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MasterKeySource {
    /// Base64-encoded 32-byte key supplied through `PUZZLE_MASTER_KEY`.
    Env,
    /// File holding base64 or raw 32 bytes, created on first start.
    File(PathBuf),
    /// OS keychain entry (Windows Credential Manager, macOS Keychain, Secret
    /// Service). `PathBuf` is an existing key file that is imported into the
    /// keychain on first start, so already-sealed credentials keep working.
    Keychain(PathBuf),
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Loopback by default: an unauthenticated public listener is never the default.
    pub bind: SocketAddr,
    pub db_url: String,
    pub data_dir: PathBuf,
    pub master_key: MasterKeySource,
    pub upstream_timeout_ms: u64,
    pub max_body_bytes: usize,
    /// Additional allowed browser origins. Same-origin is always allowed.
    pub cors_origins: Vec<String>,
    /// The mock provider exists for tests and offline demos. It is never enabled
    /// implicitly, and never presented as a real provider.
    pub enable_mock_provider: bool,
    /// Create an admin API key on first start when none exists.
    pub bootstrap_admin_key: bool,
    /// Largest accepted request body, enforced by an axum body-limit layer.
    /// Allow provider base URLs that resolve to private/loopback addresses.
    /// Required for self-hosted model servers, off by default (SSRF guard).
    pub allow_private_upstreams: bool,
    /// Default routing policy name; see `puzzle_router::RoutingPolicy`.
    pub routing_policy: String,
    /// How often stored account quota is refreshed, in seconds. 0 disables the
    /// background poller; providers without a quota API store `available = false`.
    pub quota_poll_interval_secs: u64,
    /// Optional directory with the built dashboard, served by the same origin.
    pub web_dir: Option<PathBuf>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let data_dir = env_path("PUZZLE_DATA_DIR").unwrap_or_else(|| PathBuf::from("data"));
        let bind = match env_str("PUZZLE_BIND") {
            Some(value) => value.parse().map_err(|e| {
                Error::InvalidRequest(format!("PUZZLE_BIND is not a socket address: {e}"))
            })?,
            None => "127.0.0.1:9494"
                .parse()
                .expect("default bind address is valid"),
        };
        let db_url = env_str("PUZZLE_DB_URL").unwrap_or_else(|| {
            let path = data_dir.join("puzzle.db");
            format!("sqlite://{}", path.to_string_lossy().replace('\\', "/"))
        });
        let key_file =
            env_path("PUZZLE_MASTER_KEY_FILE").unwrap_or_else(|| data_dir.join("master.key"));
        let master_key = match env_str("PUZZLE_MASTER_KEY_SOURCE") {
            Some(value) => match value.to_ascii_lowercase().as_str() {
                "env" => MasterKeySource::Env,
                "file" => MasterKeySource::File(key_file),
                "keychain" => MasterKeySource::Keychain(key_file),
                other => {
                    return Err(Error::InvalidRequest(format!(
                    "PUZZLE_MASTER_KEY_SOURCE must be 'env', 'file' or 'keychain', not '{other}'"
                )))
                }
            },
            None if env_str("PUZZLE_MASTER_KEY").is_some() => MasterKeySource::Env,
            None => MasterKeySource::File(key_file),
        };

        Ok(Self {
            bind,
            db_url,
            data_dir,
            master_key,
            upstream_timeout_ms: env_u64("PUZZLE_UPSTREAM_TIMEOUT_MS", 300_000),
            max_body_bytes: env_u64("PUZZLE_MAX_BODY_BYTES", 32 * 1024 * 1024) as usize,
            cors_origins: env_str("PUZZLE_CORS_ORIGINS")
                .map(|raw| {
                    raw.split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            enable_mock_provider: env_bool("PUZZLE_ENABLE_MOCK_PROVIDER", false),
            bootstrap_admin_key: env_bool("PUZZLE_BOOTSTRAP_ADMIN_KEY", true),
            allow_private_upstreams: env_bool("PUZZLE_ALLOW_PRIVATE_UPSTREAMS", false),
            routing_policy: env_str("PUZZLE_ROUTING_POLICY")
                .unwrap_or_else(|| "priority".to_string()),
            quota_poll_interval_secs: env_u64("PUZZLE_QUOTA_POLL_INTERVAL_SECS", 900),
            web_dir: env_path("PUZZLE_WEB_DIR").or_else(|| {
                let candidate = PathBuf::from("frontend/dist");
                candidate.is_dir().then_some(candidate)
            }),
        })
    }

    /// Filesystem location of the SQLite database when a file URL is used.
    pub fn sqlite_path(&self) -> Option<PathBuf> {
        self.db_url
            .strip_prefix("sqlite://")
            .map(|rest| PathBuf::from(rest.split('?').next().unwrap_or(rest)))
    }
}

fn env_str(key: &str) -> Option<String> {
    match std::env::var(key) {
        Ok(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        _ => None,
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    env_str(key).map(PathBuf::from)
}

fn env_u64(key: &str, default: u64) -> u64 {
    env_str(key)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_bool(key: &str, default: bool) -> bool {
    match env_str(key).map(|v| v.to_ascii_lowercase()) {
        Some(v) => matches!(v.as_str(), "1" | "true" | "yes" | "on"),
        None => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_loopback_and_sqlite() {
        // No env vars are set for these keys in the test process.
        let config = Config::from_env().expect("config loads");
        assert_eq!(config.bind.ip().to_string(), "127.0.0.1");
        assert!(config.db_url.starts_with("sqlite://"));
        assert!(!config.enable_mock_provider);
        assert!(!config.allow_private_upstreams);
        assert_eq!(config.routing_policy, "priority");
    }
}
