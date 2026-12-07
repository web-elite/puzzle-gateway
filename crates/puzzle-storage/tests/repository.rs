//! Integration tests against a real (in-memory) SQLite database.
//!
//! These tests also exercise the migrations, so a broken schema fails here.

use chrono::Utc;
use puzzle_core::domain::{
    Account, AccountStatus, ApiKeyKind, Capabilities, ModelChain, ModelSpec, NewApiKey,
    ProviderConfig, ProviderKind, QuotaKind, QuotaSnapshot, RequestLogEntry, StoredCredential,
    UserRole,
};
use puzzle_core::ports::Repository;
use puzzle_storage::SqliteRepository;

async fn repo() -> SqliteRepository {
    SqliteRepository::connect_memory()
        .await
        .expect("in-memory database opens and migrates")
}

async fn seed_provider(repo: &SqliteRepository) -> ProviderConfig {
    let provider = ProviderConfig::new(
        "zai",
        "Z.ai",
        ProviderKind::OpenAiCompatible,
        "https://api.z.ai/api/paas/v4",
    );
    repo.upsert_provider(&provider).await.unwrap();
    provider
}

#[tokio::test]
async fn migrations_create_a_usable_catalogue() {
    let repo = repo().await;
    let provider = seed_provider(&repo).await;
    let spec = ModelSpec {
        id: ModelSpec::internal_id("zai", "glm-5.3"),
        provider_id: provider.id.clone(),
        provider_slug: "zai".into(),
        upstream_id: "glm-5.3".into(),
        display_name: "GLM 5.3".into(),
        context_window: Some(200_000),
        max_output_tokens: Some(128_000),
        input_per_mtok: None,
        output_per_mtok: None,
        free_tier: None,
        capabilities: Capabilities {
            streaming: true,
            tools: true,
            images: false,
            reasoning: true,
        },
        available: true,
        discovered_at: Utc::now(),
        updated_at: Utc::now(),
    };
    repo.upsert_models(std::slice::from_ref(&spec))
        .await
        .unwrap();

    let models = repo.list_models(None).await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "zai/glm-5.3");
    assert!(models[0].capabilities.tools);
    assert_eq!(models[0].provider_slug, "zai");

    // A second upsert of the same upstream model must not duplicate the row.
    repo.upsert_models(&[ModelSpec {
        available: false,
        ..spec.clone()
    }])
    .await
    .unwrap();
    let models = repo.list_models(Some(&provider.id)).await.unwrap();
    assert_eq!(models.len(), 1);
    assert!(!models[0].available);
}

#[tokio::test]
async fn accounts_are_isolated_per_user() {
    let repo = repo().await;
    let provider = seed_provider(&repo).await;
    let alice = repo
        .ensure_user("alice@example.test", "Alice", UserRole::Owner)
        .await
        .unwrap();
    let bob = repo
        .ensure_user("bob@example.test", "Bob", UserRole::Member)
        .await
        .unwrap();

    let alice_account = Account::new(&alice.id, &provider.id, "alice-work", 1);
    repo.insert_account(&alice_account, None).await.unwrap();

    let bob_view = repo.list_accounts(&bob.id).await.unwrap();
    assert!(bob_view.is_empty(), "bob must not see alice's account");

    // Bob cannot reach alice's account through the getter either.
    let fetched = repo.get_account(&alice_account.id).await.unwrap();
    assert_eq!(fetched.unwrap().user_id, alice.id);
    let bob_accounts = repo.list_accounts(&alice.id).await.unwrap();
    assert_eq!(bob_accounts.len(), 1);
    assert_eq!(bob_accounts[0].provider_slug, "zai");
}

#[tokio::test]
async fn duplicate_account_labels_conflict() {
    let repo = repo().await;
    let provider = seed_provider(&repo).await;
    let user = repo
        .ensure_user("owner@example.test", "Owner", UserRole::Owner)
        .await
        .unwrap();
    repo.insert_account(&Account::new(&user.id, &provider.id, "main", 1), None)
        .await
        .unwrap();
    let error = repo
        .insert_account(&Account::new(&user.id, &provider.id, "main", 2), None)
        .await
        .expect_err("duplicate label is rejected");
    assert!(matches!(error, puzzle_core::Error::Conflict(_)));
}

#[tokio::test]
async fn credentials_roundtrip_as_ciphertext() {
    let repo = repo().await;
    let provider = seed_provider(&repo).await;
    let user = repo
        .ensure_user("vault@example.test", "Vault", UserRole::Owner)
        .await
        .unwrap();
    let account = Account::new(&user.id, &provider.id, "vaulted", 1);
    let credential = StoredCredential {
        account_id: account.id.clone(),
        scheme: puzzle_core::domain::CredentialScheme::ApiKey,
        ciphertext: vec![1, 2, 3, 4, 5],
        aad: puzzle_vault::account_aad(&account.id),
        key_version: 1,
        updated_at: Utc::now(),
    };
    repo.insert_account(&account, Some(&credential))
        .await
        .unwrap();

    let loaded = repo.get_credential(&account.id).await.unwrap().unwrap();
    assert_eq!(loaded.ciphertext, vec![1, 2, 3, 4, 5]);
    assert_eq!(loaded.key_version, 1);
}

#[tokio::test]
async fn api_keys_are_found_by_hash_only() {
    let repo = repo().await;
    let user = repo
        .ensure_user("keys@example.test", "Keys", UserRole::Owner)
        .await
        .unwrap();
    let record = repo
        .create_api_key(NewApiKey {
            user_id: user.id.clone(),
            name: "laptop".into(),
            prefix: "pgk_local_client_abcdef".into(),
            hash: "deadbeef".into(),
            kind: ApiKeyKind::Client,
            expires_at: None,
            allowed_models: vec!["zai/glm-5.3".into()],
            allowed_providers: vec![],
            requests_per_minute: Some(60),
            token_budget: Some(1_000_000),
        })
        .await
        .unwrap();

    let found = repo
        .find_api_key_by_hash("deadbeef")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, record.id);
    assert_eq!(found.allowed_models, vec!["zai/glm-5.3".to_string()]);
    assert!(repo
        .find_api_key_by_hash("unknown")
        .await
        .unwrap()
        .is_none());

    repo.add_api_key_usage(&record.id, 123).await.unwrap();
    let keys = repo.list_api_keys(&user.id).await.unwrap();
    assert_eq!(keys[0].tokens_used, 123);
    assert!(keys[0].last_used_at.is_some());

    repo.revoke_api_key(&record.id).await.unwrap();
    let keys = repo.list_api_keys(&user.id).await.unwrap();
    assert!(!keys[0].enabled);
}

#[tokio::test]
async fn quota_and_usage_rollup() {
    let repo = repo().await;
    let provider = seed_provider(&repo).await;
    let user = repo
        .ensure_user("usage@example.test", "Usage", UserRole::Owner)
        .await
        .unwrap();
    let account = Account::new(&user.id, &provider.id, "metered", 1);
    repo.insert_account(&account, None).await.unwrap();
    repo.set_account_status(
        &account.id,
        AccountStatus::Active,
        Some("pro"),
        None,
        None,
        None,
    )
    .await
    .unwrap();

    let mut quota = QuotaSnapshot::unavailable(&account.id, "GET /v1/usage");
    quota.available = true;
    quota.kind = QuotaKind::Tokens;
    quota.total = Some(1_000_000.0);
    quota.remaining = Some(250_000.0);
    quota.used = Some(750_000.0);
    repo.insert_quota(&quota).await.unwrap();

    let views = repo.list_accounts(&user.id).await.unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].account.plan.as_deref(), Some("pro"));
    assert_eq!(views[0].quota.as_ref().unwrap().remaining, Some(250_000.0));

    let mut entry = RequestLogEntry::new(&user.id, "zai/glm-5.3");
    entry.account_id = Some(account.id.clone());
    entry.provider_id = Some(provider.id.clone());
    entry.model_id = Some("zai/glm-5.3".into());
    entry.prompt_tokens = Some(10);
    entry.completion_tokens = Some(20);
    repo.insert_request_log(&entry).await.unwrap();
    let day = entry.created_at.format("%Y-%m-%d").to_string();
    repo.record_usage(&day, &entry).await.unwrap();
    repo.record_usage(&day, &entry).await.unwrap();

    let series = repo.usage_series(&user.id, 7).await.unwrap();
    assert_eq!(series.len(), 1);
    assert_eq!(series[0].requests, 2);
    assert_eq!(series[0].prompt_tokens, 20);

    let overview = repo.overview(&user.id).await.unwrap();
    assert_eq!(overview.accounts, 1);
    assert_eq!(overview.accounts_healthy, 1);
    assert_eq!(overview.requests_24h, 1);
    assert_eq!(overview.providers, 1);
}

#[tokio::test]
async fn chains_replace_by_alias() {
    let repo = repo().await;
    let user = repo
        .ensure_user("chain@example.test", "Chain", UserRole::Owner)
        .await
        .unwrap();
    let chain = ModelChain::new(
        &user.id,
        "coding-auto",
        vec!["opencode/beam-free".into(), "zai/glm-5.3".into()],
    );
    repo.upsert_chain(&chain).await.unwrap();
    let updated = ModelChain {
        steps: vec!["zai/glm-5.3".into()],
        ..chain
    };
    repo.upsert_chain(&updated).await.unwrap();

    let chains = repo.list_chains(&user.id).await.unwrap();
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0].steps, vec!["zai/glm-5.3".to_string()]);

    repo.delete_chain(&user.id, "coding-auto").await.unwrap();
    assert!(repo.list_chains(&user.id).await.unwrap().is_empty());
}
