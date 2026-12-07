//! Gateway execution engine.
//!
//! Responsibilities kept here (and nowhere else):
//! 1. Project the database into an immutable [`RoutingSnapshot`].
//! 2. Ask the router for an ordered plan and honour its chain order.
//! 3. Execute with fallback, but only for failures that are safe to retry.
//! 4. Persist a request log and usage aggregate exactly once per request.
//!
//! Retry policy, in one place:
//! * client errors (4xx produced by us) are never retried;
//! * a failure after the first client-visible stream event is never retried,
//!   because replaying it would duplicate text;
//! * rate limits, 5xx and transport failures fall through to the next candidate.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::Stream;
use puzzle_core::canonical::{ChatRequest, ChatResponse, StreamEvent};
use puzzle_core::config::Config;
use puzzle_core::domain::{
    AccountStatus, ApiKeyRecord, ModelSpec, ProviderConfig, QuotaSnapshot, RequestLogEntry,
};
use puzzle_core::ports::Repository;
use puzzle_core::{Error, Result};
use puzzle_providers::{
    DiscoveredModel, EventStream, Provider, ProviderRegistry, ResolvedCredential,
};
use puzzle_router::{
    Decision, InFlightGuard, RouteCandidate, RouteRequest, Router, RoutingPolicy, RoutingSnapshot,
};
use puzzle_vault::SecretCipher;

/// Result of a non-streaming completion, with the metadata the log needs.
pub struct Completed {
    pub response: ChatResponse,
    pub model_id: String,
    pub provider_id: String,
    pub account_id: String,
    pub reason: String,
    pub retries: i32,
}

/// An opened upstream stream plus the metadata the log needs.
pub struct StreamOpen {
    pub stream: EventStream,
    pub model_id: String,
    pub provider_id: String,
    pub account_id: String,
    pub upstream_model: String,
    pub reason: String,
    pub retries: i32,
}

/// Result of one quota polling pass.
#[derive(Debug, Default, Clone, Copy)]
pub struct QuotaPollSummary {
    pub updated: usize,
    pub skipped: usize,
    pub failed: usize,
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub repo: Arc<dyn Repository>,
    pub cipher: Arc<SecretCipher>,
    pub router: Arc<Router>,
    providers: Arc<RwLock<ProviderRegistry>>,
    /// Single-tenant owner row created at bootstrap. Every request is still
    /// scoped by the authenticated key's `user_id`.
    pub owner_id: String,
    rate: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl AppState {
    pub fn new(
        config: Config,
        repo: Arc<dyn Repository>,
        cipher: Arc<SecretCipher>,
        provider_configs: &[ProviderConfig],
        owner_id: String,
    ) -> Result<Self> {
        let mut registry = ProviderRegistry::new(
            Duration::from_millis(config.upstream_timeout_ms),
            config.allow_private_upstreams,
            config.enable_mock_provider,
        );
        for provider in provider_configs {
            if !provider.enabled {
                continue;
            }
            if let Err(error) = registry.register(provider) {
                // Never fail startup because one upstream is misconfigured: the
                // provider shows as unregistered in diagnostics instead.
                tracing::warn!(
                    provider = %provider.slug,
                    %error,
                    "provider could not be registered"
                );
            }
        }
        let policy = RoutingPolicy::parse(&config.routing_policy).unwrap_or_else(|| {
            tracing::warn!(
                value = %config.routing_policy,
                "unknown PUZZLE_ROUTING_POLICY, falling back to priority"
            );
            RoutingPolicy::Priority
        });

        Ok(Self {
            config: Arc::new(config),
            repo,
            cipher,
            router: Arc::new(Router::new(policy)),
            providers: Arc::new(RwLock::new(registry)),
            owner_id,
            rate: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Rebuilds adapters after providers change.
    pub fn reload_providers(&self, provider_configs: &[ProviderConfig]) -> Vec<(String, String)> {
        let mut registry = ProviderRegistry::new(
            Duration::from_millis(self.config.upstream_timeout_ms),
            self.config.allow_private_upstreams,
            self.config.enable_mock_provider,
        );
        let mut failures = Vec::new();
        for provider in provider_configs {
            if !provider.enabled {
                continue;
            }
            if let Err(error) = registry.register(provider) {
                failures.push((provider.slug.clone(), error.to_string()));
            }
        }
        let mut guard = self.providers.write().unwrap_or_else(|p| p.into_inner());
        *guard = registry;
        failures
    }

    pub fn provider(&self, slug: &str) -> Option<Arc<dyn Provider>> {
        let guard = self.providers.read().unwrap_or_else(|p| p.into_inner());
        guard.get(slug)
    }

    pub fn provider_slugs(&self) -> Vec<String> {
        let guard = self.providers.read().unwrap_or_else(|p| p.into_inner());
        guard.slugs()
    }

    // ---- limits -----------------------------------------------------------

    /// Enforces per-key budget and rate limit. Called by the auth middleware,
    /// so a request is rejected before any upstream is contacted.
    pub fn check_limits(&self, key: &ApiKeyRecord) -> Result<()> {
        if let Some(budget) = key.token_budget {
            if key.tokens_used >= budget {
                return Err(Error::Forbidden(
                    "the token budget for this API key is exhausted".into(),
                ));
            }
        }
        if let Some(rpm) = key.requests_per_minute {
            let mut guard = self.rate.lock().unwrap_or_else(|p| p.into_inner());
            let window = guard.entry(key.id.clone()).or_default();
            let now = Instant::now();
            while window
                .front()
                .is_some_and(|at| now.duration_since(*at) > Duration::from_secs(60))
            {
                window.pop_front();
            }
            if window.len() as u32 >= rpm {
                return Err(Error::RateLimited {
                    retry_after_ms: Some(1_000),
                });
            }
            window.push_back(now);
        }
        Ok(())
    }

    // ---- routing ----------------------------------------------------------

    /// Projects accounts + models + chains into the router's input.
    pub async fn snapshot(&self, user_id: &str) -> Result<RoutingSnapshot> {
        let accounts = self.repo.list_accounts(user_id).await?;
        let models = self.repo.list_models(None).await?;
        let chains = self.repo.list_chains(user_id).await?;

        let registered: Vec<String> = self.provider_slugs();
        let mut candidates = Vec::new();

        for view in accounts {
            if !view.account.enabled || !view.account.status.is_routable() {
                continue;
            }
            if !registered.iter().any(|slug| slug == &view.provider_slug) {
                continue;
            }
            for model in models
                .iter()
                .filter(|model| model.provider_id == view.account.provider_id && model.available)
            {
                candidates.push(RouteCandidate {
                    account_id: view.account.id.clone(),
                    account_label: view.account.label.clone(),
                    provider_id: view.account.provider_id.clone(),
                    provider_slug: view.provider_slug.clone(),
                    model_id: model.id.clone(),
                    upstream_model: model.upstream_id.clone(),
                    priority: view.account.priority,
                    healthy: true,
                    capabilities: model.capabilities,
                    remaining_fraction: view
                        .quota
                        .as_ref()
                        .filter(|quota| quota.available)
                        .and_then(QuotaSnapshot::remaining_fraction),
                    latency_ms: self.router.latency(&view.account.id),
                    in_flight: self.router.in_flight(&view.account.id),
                });
            }
        }

        Ok(RoutingSnapshot { candidates, chains })
    }

    pub async fn decide(
        &self,
        user_id: &str,
        request: &ChatRequest,
        affinity_key: Option<&str>,
    ) -> Result<Decision> {
        let snapshot = self.snapshot(user_id).await?;
        self.router.plan(
            &RouteRequest {
                model: &request.model,
                need: request.capability_need(),
                affinity_key,
            },
            &snapshot,
        )
    }

    // ---- execution --------------------------------------------------------

    async fn credential(&self, account_id: &str) -> Result<ResolvedCredential> {
        let stored = self
            .repo
            .get_credential(account_id)
            .await?
            .ok_or_else(|| Error::Unavailable("account has no stored credential".into()))?;
        let plaintext = self.cipher.open(&stored.ciphertext, &stored.aad)?;
        let secret = std::str::from_utf8(&plaintext)
            .map_err(|_| Error::Internal("stored credential is not valid UTF-8".into()))?;
        Ok(ResolvedCredential::api_key(secret.to_owned()))
    }

    async fn target(
        &self,
        candidate: &RouteCandidate,
    ) -> Result<(
        Arc<dyn Provider>,
        puzzle_core::domain::Account,
        ResolvedCredential,
    )> {
        let provider = self.provider(&candidate.provider_slug).ok_or_else(|| {
            Error::Unavailable(format!(
                "provider '{}' is not registered",
                candidate.provider_slug
            ))
        })?;
        let account = self
            .repo
            .get_account(&candidate.account_id)
            .await?
            .ok_or_else(|| Error::NotFound("account no longer exists".into()))?;
        let credential = self.credential(&candidate.account_id).await?;
        Ok((provider, account, credential))
    }

    /// Non-streaming completion with safe fallback.
    pub async fn chat(&self, user_id: &str, request: &ChatRequest) -> Result<Completed> {
        let decision = self.decide(user_id, request, None).await?;
        let reason = decision.reason.clone();
        let mut last_error: Option<Error> = None;
        let mut retries = 0;

        for candidate in decision.candidates() {
            let (provider, account, credential) = match self.target(candidate).await {
                Ok(target) => target,
                Err(error) => {
                    tracing::warn!(account = %candidate.account_label, %error, "candidate unusable");
                    last_error = Some(error);
                    continue;
                }
            };

            let guard = self.router.begin_request(&candidate.account_id);
            let started = Instant::now();
            let result = provider
                .chat(&credential, &account, request, &candidate.upstream_model)
                .await;
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            drop(guard);

            match result {
                Ok(response) => {
                    self.router
                        .record_latency(&candidate.account_id, elapsed_ms);
                    return Ok(Completed {
                        response,
                        model_id: candidate.model_id.clone(),
                        provider_id: candidate.provider_id.clone(),
                        account_id: candidate.account_id.clone(),
                        reason,
                        retries,
                    });
                }
                Err(error) if error.retryable() => {
                    tracing::warn!(
                        account = %candidate.account_label,
                        %error,
                        "retryable upstream failure, trying the next candidate"
                    );
                    retries += 1;
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }

        Err(last_error.unwrap_or_else(|| Error::NoRoute(request.model.clone())))
    }

    /// Opens a stream, falling back only before the first byte is handed back.
    ///
    /// Once the stream is returned, every later error is surfaced to the client
    /// as an SSE error event. The gateway never silently replays a stream that
    /// may already have produced output.
    pub async fn open_stream(
        &self,
        user_id: &str,
        request: &ChatRequest,
        affinity_key: Option<&str>,
    ) -> Result<StreamOpen> {
        let decision = self.decide(user_id, request, affinity_key).await?;
        let reason = decision.reason.clone();
        let mut last_error: Option<Error> = None;
        let mut retries = 0;

        for candidate in decision.candidates() {
            let (provider, account, credential) = match self.target(candidate).await {
                Ok(target) => target,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };

            let guard = self.router.begin_request(&candidate.account_id);
            let result = provider
                .chat_stream(&credential, &account, request, &candidate.upstream_model)
                .await;

            match result {
                Ok(stream) => {
                    return Ok(StreamOpen {
                        stream: Box::pin(GuardedStream {
                            inner: stream,
                            _guard: guard,
                        }),
                        model_id: candidate.model_id.clone(),
                        provider_id: candidate.provider_id.clone(),
                        account_id: candidate.account_id.clone(),
                        upstream_model: candidate.upstream_model.clone(),
                        reason,
                        retries,
                    });
                }
                Err(error) if error.retryable() => {
                    drop(guard);
                    retries += 1;
                    last_error = Some(error);
                }
                Err(error) => {
                    drop(guard);
                    return Err(error);
                }
            }
        }

        Err(last_error.unwrap_or_else(|| Error::NoRoute(request.model.clone())))
    }

    // ---- telemetry --------------------------------------------------------

    pub async fn record(&self, entry: RequestLogEntry) {
        let tokens = entry.prompt_tokens.unwrap_or(0) + entry.completion_tokens.unwrap_or(0);
        if let (Some(key_id), true) = (entry.api_key_id.clone(), tokens > 0) {
            if let Err(error) = self.repo.add_api_key_usage(&key_id, tokens).await {
                tracing::warn!(%error, "could not update API key usage");
            }
        }
        let day = entry.created_at.format("%Y-%m-%d").to_string();
        if let Err(error) = self.repo.record_usage(&day, &entry).await {
            tracing::warn!(%error, "could not record usage aggregate");
        }
        if let Err(error) = self.repo.insert_request_log(&entry).await {
            tracing::warn!(%error, "could not store request log");
        }
    }

    /// Records a completed non-streaming request.
    pub async fn record_completed(
        &self,
        user_id: &str,
        api_key_id: &str,
        requested_model: &str,
        completed: &Completed,
        elapsed_ms: i64,
    ) {
        let mut entry = RequestLogEntry::new(user_id, requested_model);
        entry.api_key_id = Some(api_key_id.to_string());
        entry.provider_id = Some(completed.provider_id.clone());
        entry.account_id = Some(completed.account_id.clone());
        entry.model_id = Some(completed.model_id.clone());
        entry.status = 200;
        entry.duration_ms = elapsed_ms;
        entry.retries = completed.retries;
        entry.routing_reason = Some(completed.reason.clone());
        if let Some(usage) = completed.response.usage {
            entry.prompt_tokens = Some(usage.prompt_tokens as i64);
            entry.completion_tokens = Some(usage.completion_tokens as i64);
        }
        self.record(entry).await;
    }

    pub async fn record_failure(
        &self,
        user_id: &str,
        api_key_id: &str,
        requested_model: &str,
        error: &Error,
        elapsed_ms: i64,
        streamed: bool,
    ) {
        let mut entry = RequestLogEntry::new(user_id, requested_model);
        entry.api_key_id = Some(api_key_id.to_string());
        entry.status = error.status_code();
        entry.error_code = Some(error.code());
        entry.duration_ms = elapsed_ms;
        entry.streamed = streamed;
        self.record(entry).await;
    }

    // ---- account validation -----------------------------------------------

    /// Re-checks a stored credential, refreshes quota and model data, and
    /// updates the account status. Returns the provider's own verdict.
    pub async fn validate_account(
        &self,
        account_id: &str,
    ) -> Result<puzzle_providers::AccountValidation> {
        let account = self
            .repo
            .get_account(account_id)
            .await?
            .ok_or_else(|| Error::NotFound("account not found".into()))?;
        let providers = self.repo.list_providers().await?;
        let provider = providers
            .into_iter()
            .find(|provider| provider.id == account.provider_id)
            .ok_or_else(|| Error::NotFound("provider not found".into()))?;
        let adapter = self.provider(&provider.slug).ok_or_else(|| {
            Error::Unavailable(format!("provider '{}' is not registered", provider.slug))
        })?;
        let credential = self.credential(&account.id).await?;
        let validation = adapter.validate(&credential, &account).await?;

        if validation.ok {
            self.repo
                .set_account_status(
                    &account.id,
                    AccountStatus::Active,
                    validation.plan.as_deref(),
                    validation.external_id.as_deref(),
                    validation.expires_at,
                    None,
                )
                .await?;
            // Quota is stored exactly as the provider reports it; providers with
            // no quota API produce an `available = false` snapshot.
            if let Ok(quota) = adapter.quota(&credential, &account).await {
                let _ = self.repo.insert_quota(&quota).await;
            }
            if let Err(error) = self.refresh_provider_models(&provider).await {
                tracing::warn!(%error, provider = %provider.slug, "model refresh failed after validation");
            }
        } else {
            self.repo
                .set_account_status(
                    &account.id,
                    AccountStatus::Invalid,
                    validation.plan.as_deref(),
                    None,
                    None,
                    validation.message.as_deref(),
                )
                .await?;
        }

        Ok(validation)
    }

    // ---- quota polling ----------------------------------------------------

    /// Refreshes quota for every enabled account that has a credential.
    ///
    /// Run on a schedule by the server. Providers that publish no quota API
    /// return an `available = false` snapshot, so the UI keeps showing
    /// "unavailable" instead of a fabricated number. Failures are counted and
    /// logged; they never abort the pass or stop later accounts from updating.
    pub async fn poll_quota(&self) -> QuotaPollSummary {
        let mut summary = QuotaPollSummary::default();

        let accounts = match self.repo.list_all_accounts().await {
            Ok(accounts) => accounts,
            Err(error) => {
                tracing::warn!(%error, "quota poll could not list accounts");
                return summary;
            }
        };
        let providers = match self.repo.list_providers().await {
            Ok(providers) => providers,
            Err(error) => {
                tracing::warn!(%error, "quota poll could not list providers");
                return summary;
            }
        };

        for account in accounts {
            if !account.status.is_routable() {
                summary.skipped += 1;
                continue;
            }
            let Some(provider) = providers
                .iter()
                .find(|provider| provider.id == account.provider_id)
            else {
                summary.skipped += 1;
                continue;
            };
            let Some(adapter) = self.provider(&provider.slug) else {
                summary.skipped += 1;
                continue;
            };
            let credential = match self.credential(&account.id).await {
                Ok(credential) => credential,
                Err(error) => {
                    tracing::debug!(account = %account.label, %error, "quota poll skipped an account");
                    summary.skipped += 1;
                    continue;
                }
            };

            match adapter.quota(&credential, &account).await {
                Ok(quota) => match self.repo.insert_quota(&quota).await {
                    Ok(()) => summary.updated += 1,
                    Err(error) => {
                        tracing::warn!(account = %account.label, %error, "could not store quota snapshot");
                        summary.failed += 1;
                    }
                },
                Err(error) => {
                    tracing::warn!(
                        account = %account.label,
                        provider = %provider.slug,
                        %error,
                        "quota refresh failed"
                    );
                    summary.failed += 1;
                }
            }
        }

        summary
    }

    // ---- model catalogue --------------------------------------------------

    /// Pulls the provider's own model list and stores it. Capabilities come from
    /// the provider's metadata; nothing is inferred.
    pub async fn refresh_provider_models(&self, provider: &ProviderConfig) -> Result<usize> {
        let adapter = self.provider(&provider.slug).ok_or_else(|| {
            Error::Unavailable(format!("provider '{}' is not registered", provider.slug))
        })?;

        let accounts = self.repo.list_accounts(&self.owner_id).await?;
        let view = accounts
            .into_iter()
            .find(|view| view.account.provider_id == provider.id && view.account.enabled)
            .ok_or_else(|| {
                Error::Unavailable(format!(
                    "provider '{}' has no enabled account to read models with",
                    provider.slug
                ))
            })?;
        let credential = self.credential(&view.account.id).await?;
        let discovered = adapter.list_models(&credential, &view.account).await?;

        let now = Utc::now();
        let specs: Vec<ModelSpec> = discovered
            .iter()
            .map(|model| model_spec(provider, model, now))
            .collect();
        self.repo.upsert_models(&specs).await?;

        // Models that vanished from the catalogue are marked unavailable rather
        // than deleted, so historical logs keep a valid reference.
        let existing = self.repo.list_models(Some(&provider.id)).await?;
        for model in existing {
            if !specs.iter().any(|spec| spec.id == model.id) && model.available {
                self.repo.set_model_available(&model.id, false).await?;
            }
        }

        Ok(specs.len())
    }
}

fn model_spec(
    provider: &ProviderConfig,
    model: &DiscoveredModel,
    now: chrono::DateTime<Utc>,
) -> ModelSpec {
    ModelSpec {
        id: ModelSpec::internal_id(&provider.slug, &model.upstream_id),
        provider_id: provider.id.clone(),
        provider_slug: provider.slug.clone(),
        upstream_id: model.upstream_id.clone(),
        display_name: model.display_name.clone(),
        context_window: model.context_window,
        max_output_tokens: model.max_output_tokens,
        input_per_mtok: model.input_per_mtok,
        output_per_mtok: model.output_per_mtok,
        free_tier: model.free_tier,
        capabilities: model.capabilities,
        available: true,
        discovered_at: now,
        updated_at: now,
    }
}

/// Keeps an in-flight slot occupied for the whole life of a stream.
struct GuardedStream {
    inner: EventStream,
    _guard: InFlightGuard,
}

impl Stream for GuardedStream {
    type Item = Result<StreamEvent>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().inner.as_mut().poll_next(cx)
    }
}
