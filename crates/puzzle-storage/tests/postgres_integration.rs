use chrono::Utc;
use puzzle_core::domain::{
    Account, AccountStatus, ApiKeyKind, Capabilities, ModelChain, ModelSpec, NewApiKey,
    ProviderConfig, ProviderKind, QuotaKind, QuotaSnapshot, RequestLogEntry, StoredCredential,
    UserRole,
};
use puzzle_core::ports::Repository;
use puzzle_storage::PostgresRepository;

#[tokio::test]
async fn postgres_repository_roundtrips_core_gateway_data() {
    let Ok(url) = std::env::var("PUZZLE_TEST_POSTGRES_URL") else {
        eprintln!("skipping: PUZZLE_TEST_POSTGRES_URL is not set");
        return;
    };
    let repo = PostgresRepository::connect(&url)
        .await
        .expect("PostgreSQL connects and migrates");

    let email = format!("{}@example.test", uuid::Uuid::new_v4());
    let user = repo
        .ensure_user(&email, "PostgreSQL test", UserRole::Owner)
        .await
        .unwrap();
    assert_eq!(repo.get_user(&user.id).await.unwrap().unwrap().id, user.id);

    let provider = ProviderConfig::new(
        "postgres-test",
        "PostgreSQL test provider",
        ProviderKind::OpenAiCompatible,
        "https://example.test/v1",
    );
    repo.upsert_provider(&provider).await.unwrap();
    assert_eq!(
        repo.get_provider_by_slug("postgres-test")
            .await
            .unwrap()
            .unwrap()
            .id,
        provider.id
    );

    let account = Account::new(&user.id, &provider.id, "primary", 1);
    let credential = StoredCredential {
        account_id: account.id.clone(),
        scheme: puzzle_core::domain::CredentialScheme::ApiKey,
        ciphertext: vec![4, 3, 2, 1],
        aad: "postgres-integration-test".into(),
        key_version: 1,
        updated_at: Utc::now(),
    };
    repo.insert_account(&account, Some(&credential))
        .await
        .unwrap();
    repo.set_account_status(
        &account.id,
        AccountStatus::Active,
        Some("test"),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        repo.get_credential(&account.id)
            .await
            .unwrap()
            .unwrap()
            .ciphertext,
        vec![4, 3, 2, 1]
    );

    let mut quota = QuotaSnapshot::unavailable(&account.id, "integration test");
    quota.available = true;
    quota.kind = QuotaKind::Tokens;
    quota.remaining = Some(42.0);
    repo.insert_quota(&quota).await.unwrap();
    assert_eq!(
        repo.latest_quota(&account.id)
            .await
            .unwrap()
            .unwrap()
            .remaining,
        Some(42.0)
    );

    let model = ModelSpec {
        id: "postgres-test/model".into(),
        provider_id: provider.id.clone(),
        provider_slug: provider.slug.clone(),
        upstream_id: "model".into(),
        display_name: "Test model".into(),
        context_window: Some(4096),
        max_output_tokens: Some(1024),
        input_per_mtok: None,
        output_per_mtok: None,
        free_tier: None,
        capabilities: Capabilities {
            streaming: true,
            tools: false,
            images: false,
            reasoning: false,
        },
        available: true,
        discovered_at: Utc::now(),
        updated_at: Utc::now(),
    };
    repo.upsert_models(std::slice::from_ref(&model))
        .await
        .unwrap();
    assert_eq!(repo.list_models(Some(&provider.id)).await.unwrap().len(), 1);

    let chain = ModelChain::new(&user.id, "test-chain", vec![model.id.clone()]);
    repo.upsert_chain(&chain).await.unwrap();
    assert_eq!(
        repo.list_chains(&user.id).await.unwrap()[0].steps,
        chain.steps
    );

    let key = repo
        .create_api_key(NewApiKey {
            user_id: user.id.clone(),
            name: "integration key".into(),
            prefix: "pgk_test".into(),
            hash: uuid::Uuid::new_v4().to_string(),
            kind: ApiKeyKind::Client,
            expires_at: None,
            allowed_models: vec![model.id.clone()],
            allowed_providers: vec![],
            requests_per_minute: Some(60),
            token_budget: Some(10_000),
        })
        .await
        .unwrap();
    assert!(repo
        .find_api_key_by_hash(&key.hash)
        .await
        .unwrap()
        .is_some());

    let mut log = RequestLogEntry::new(&user.id, &model.id);
    log.provider_id = Some(provider.id);
    log.account_id = Some(account.id.clone());
    log.model_id = Some(model.id);
    log.prompt_tokens = Some(12);
    log.completion_tokens = Some(20);
    repo.insert_request_log(&log).await.unwrap();
    repo.record_usage(&Utc::now().format("%Y-%m-%d").to_string(), &log)
        .await
        .unwrap();
    assert_eq!(repo.list_request_logs(&user.id, 10).await.unwrap().len(), 1);
    assert_eq!(repo.overview(&user.id).await.unwrap().requests_24h, 1);
}
