//! Puzzle Gateway server binary.
//!
//! Startup is deliberately linear and legible:
//! config → logging → database → master key → seeded providers → owner →
//! gateway state → HTTP listener.
//!
//! Nothing secret is written to logs. The only credential ever printed is the
//! one-time bootstrap admin key, and only on the first start.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use puzzle_core::config::Config;
use puzzle_core::domain::{ApiKeyKind, NewApiKey, ProviderConfig, ProviderKind, UserRole};
use puzzle_core::{Error, Result};
use puzzle_gateway_api::{build_router, AppState};
use puzzle_storage::{PostgresRepository, SqliteRepository};
use puzzle_vault::{generate_api_key, SecretCipher};

const BUILTIN_PROVIDERS: &[(&str, &str, &str, ProviderKind)] = &[
    (
        "zai",
        "Z.ai (GLM)",
        "https://api.z.ai/api/paas/v4",
        ProviderKind::OpenAiCompatible,
    ),
    (
        "openrouter",
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        ProviderKind::OpenRouter,
    ),
    (
        "nvidia",
        "NVIDIA NIM",
        "https://integrate.api.nvidia.com/v1",
        ProviderKind::OpenAiCompatible,
    ),
];

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let config = Config::from_env()?;
    std::fs::create_dir_all(&config.data_dir)?;
    init_tracing();

    let repo: Arc<dyn puzzle_core::ports::Repository> =
        if config.db_url.starts_with("postgres://") || config.db_url.starts_with("postgresql://") {
            Arc::new(PostgresRepository::connect(&config.db_url).await?)
        } else {
            Arc::new(SqliteRepository::connect(&config.db_url).await?)
        };
    let cipher = Arc::new(SecretCipher::from_config(&config.master_key)?);

    seed_providers(&repo, &config).await?;

    let owner = repo
        .ensure_user("owner@puzzle.local", "Local owner", UserRole::Owner)
        .await?;
    let providers = repo.list_providers().await?;

    let state = AppState::new(
        config.clone(),
        repo.clone(),
        cipher,
        &providers,
        owner.id.clone(),
    )?;

    bootstrap_admin_key(&state, &owner.id, config.bootstrap_admin_key).await?;

    if state.provider_slugs().is_empty() {
        tracing::warn!(
            "no providers are registered; add an account in the dashboard before sending requests"
        );
    }

    let bind = state.config.bind;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    spawn_quota_poller(state.clone());
    tracing::info!(%bind, "puzzle gateway listening");
    axum::serve(listener, build_router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    tracing::info!("puzzle gateway stopped");
    Ok(())
}

fn init_tracing() {
    let filter = std::env::var("RUST_LOG")
        .unwrap_or_else(|_| "info,puzzle_gateway_api=debug,puzzle_providers=debug".to_string());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_target(true)
        .init();
}

/// The providers in the product brief, each verified to expose an
/// OpenAI-compatible Bearer API, plus OpenRouter whose documented catalogue and
/// key endpoints add real capabilities and credit accounting. They are
/// *catalogue entries*: no credential is created for them, so nothing is claimed
/// to work until an account is added.
async fn seed_providers(
    repo: &std::sync::Arc<dyn puzzle_core::ports::Repository>,
    config: &Config,
) -> Result<()> {
    for (slug, name, base_url, kind) in BUILTIN_PROVIDERS {
        if repo.get_provider_by_slug(slug).await?.is_none() {
            let mut provider = ProviderConfig::new(slug, name, *kind, base_url);
            provider.builtin = true;
            repo.upsert_provider(&provider).await?;
            tracing::info!(provider = %slug, "seeded builtin provider");
        }
    }

    if config.enable_mock_provider && repo.get_provider_by_slug("mock").await?.is_none() {
        let mut provider = ProviderConfig::new(
            "mock",
            "Mock Provider (offline, testing only)",
            ProviderKind::Mock,
            "mock://local",
        );
        provider.builtin = true;
        repo.upsert_provider(&provider).await?;
        tracing::warn!("mock provider enabled: it must never be used for real traffic");
    }

    Ok(())
}

async fn bootstrap_admin_key(state: &AppState, user_id: &str, enabled: bool) -> Result<()> {
    if !enabled {
        tracing::warn!("bootstrap admin key creation is disabled");
        return Ok(());
    }
    let existing = state.repo.list_api_keys(user_id).await?;
    if existing.iter().any(|key| key.kind == ApiKeyKind::Admin) {
        return Ok(());
    }

    let material = generate_api_key("local", "admin");
    state
        .repo
        .create_api_key(NewApiKey {
            user_id: user_id.to_string(),
            name: "Bootstrap admin key".to_string(),
            prefix: material.prefix.clone(),
            hash: material.hash.clone(),
            kind: ApiKeyKind::Admin,
            expires_at: None,
            allowed_models: Vec::new(),
            allowed_providers: Vec::new(),
            requests_per_minute: None,
            token_budget: None,
        })
        .await?;

    // Printed once, on stdout, never written to the log or the database.
    println!("\n=== Puzzle Gateway: bootstrap admin key (shown once) ===");
    println!("{}", material.plaintext.as_str());
    println!("Use it as: Authorization: Bearer <key> against /admin/api/*");
    println!("Create a separate client key for AI clients under API Keys.\n");

    let _ = Utc::now();
    Ok(())
}

/// Refreshes account quota in the background. An interval of 0 disables it;
/// providers without a quota API simply store an `available = false` snapshot.
fn spawn_quota_poller(state: AppState) {
    let interval_secs = state.config.quota_poll_interval_secs;
    if interval_secs == 0 {
        tracing::info!("quota polling disabled (PUZZLE_QUOTA_POLL_INTERVAL_SECS=0)");
        return;
    }
    tracing::info!(interval_secs, "quota polling scheduled");
    tokio::spawn(async move {
        let delay = Duration::from_secs(interval_secs);
        loop {
            tokio::time::sleep(delay).await;
            let summary = state.poll_quota().await;
            if summary.updated > 0 || summary.failed > 0 {
                tracing::info!(
                    updated = summary.updated,
                    skipped = summary.skipped,
                    failed = summary.failed,
                    "quota poll finished"
                );
            } else {
                tracing::debug!(
                    skipped = summary.skipped,
                    "quota poll found nothing to refresh"
                );
            }
        }
    });
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl+C");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[allow(dead_code)]
fn _error_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Error>();
}
