//! PostgreSQL adapter for the storage port.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};

use puzzle_core::domain::{
    Account, AccountStatus, ApiKeyKind, ApiKeyRecord, Capabilities, CredentialScheme, ModelChain,
    ModelSpec, NewApiKey, OverviewStats, ProviderConfig, ProviderKind, QuotaKind, QuotaSnapshot,
    RequestLogEntry, StoredCredential, UsageAggregate, User, UserRole,
};
use puzzle_core::ports::{AccountView, Repository};
use puzzle_core::{Error, Result};

fn db_err(error: sqlx::Error) -> Error {
    match error {
        sqlx::Error::RowNotFound => Error::NotFound("row not found".into()),
        sqlx::Error::Database(database) if database.is_unique_violation() => {
            Error::Conflict("duplicate database value".into())
        }
        other => Error::Internal(format!("database error: {other}")),
    }
}

fn utc(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_utc(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn str_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<String> {
    row.try_get(name).map_err(db_err)
}

fn opt_str_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<Option<String>> {
    row.try_get(name).map_err(db_err)
}

fn i64_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<i64> {
    row.try_get(name).map_err(db_err)
}

fn opt_i64_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<Option<i64>> {
    row.try_get(name).map_err(db_err)
}

fn opt_f64_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<Option<f64>> {
    row.try_get(name).map_err(db_err)
}

fn dt_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<DateTime<Utc>> {
    Ok(parse_utc(&str_col(row, name)?))
}

fn opt_dt_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<Option<DateTime<Utc>>> {
    Ok(opt_str_col(row, name)?.map(|value| parse_utc(&value)))
}

fn bool_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<bool> {
    row.try_get(name).map_err(db_err)
}

fn opt_bool_col(row: &sqlx::postgres::PgRow, name: &str) -> Result<Option<bool>> {
    row.try_get(name).map_err(db_err)
}

fn user_from_row(row: &sqlx::postgres::PgRow) -> Result<User> {
    Ok(User {
        id: str_col(row, "id")?,
        email: str_col(row, "email")?,
        display_name: str_col(row, "display_name")?,
        role: UserRole::parse(&str_col(row, "role")?),
        created_at: dt_col(row, "created_at")?,
    })
}

fn provider_from_row(row: &sqlx::postgres::PgRow) -> Result<ProviderConfig> {
    Ok(ProviderConfig {
        id: str_col(row, "id")?,
        slug: str_col(row, "slug")?,
        display_name: str_col(row, "display_name")?,
        kind: ProviderKind::parse(&str_col(row, "kind")?),
        base_url: str_col(row, "base_url")?,
        enabled: bool_col(row, "enabled")?,
        builtin: bool_col(row, "builtin")?,
        created_at: dt_col(row, "created_at")?,
    })
}

fn account_from_row(row: &sqlx::postgres::PgRow) -> Result<Account> {
    Ok(Account {
        id: str_col(row, "id")?,
        user_id: str_col(row, "user_id")?,
        provider_id: str_col(row, "provider_id")?,
        label: str_col(row, "label")?,
        external_id: opt_str_col(row, "external_id")?,
        status: AccountStatus::parse(&str_col(row, "status")?),
        enabled: bool_col(row, "enabled")?,
        priority: i64_col(row, "priority")? as i32,
        plan: opt_str_col(row, "plan")?,
        expires_at: opt_dt_col(row, "expires_at")?,
        last_validated_at: opt_dt_col(row, "last_validated_at")?,
        last_error: opt_str_col(row, "last_error")?,
        created_at: dt_col(row, "created_at")?,
        updated_at: dt_col(row, "updated_at")?,
    })
}

fn quota_from_row(row: &sqlx::postgres::PgRow) -> Result<QuotaSnapshot> {
    Ok(QuotaSnapshot {
        id: str_col(row, "id")?,
        account_id: str_col(row, "account_id")?,
        model_id: opt_str_col(row, "model_id")?,
        kind: QuotaKind::parse(&str_col(row, "kind")?),
        total: opt_f64_col(row, "total")?,
        remaining: opt_f64_col(row, "remaining")?,
        used: opt_f64_col(row, "used")?,
        unit: opt_str_col(row, "unit")?,
        resets_at: opt_dt_col(row, "resets_at")?,
        source: str_col(row, "source")?,
        available: bool_col(row, "available")?,
        captured_at: dt_col(row, "captured_at")?,
    })
}

fn model_from_row(row: &sqlx::postgres::PgRow) -> Result<ModelSpec> {
    let capabilities: Capabilities =
        serde_json::from_str(&str_col(row, "capabilities")?).unwrap_or_default();
    Ok(ModelSpec {
        id: str_col(row, "id")?,
        provider_id: str_col(row, "provider_id")?,
        provider_slug: str_col(row, "provider_slug")?,
        upstream_id: str_col(row, "upstream_id")?,
        display_name: str_col(row, "display_name")?,
        context_window: opt_i64_col(row, "context_window")?.map(|value| value as u32),
        max_output_tokens: opt_i64_col(row, "max_output_tokens")?.map(|value| value as u32),
        input_per_mtok: opt_f64_col(row, "input_per_mtok")?,
        output_per_mtok: opt_f64_col(row, "output_per_mtok")?,
        free_tier: opt_bool_col(row, "free_tier")?,
        capabilities,
        available: bool_col(row, "available")?,
        discovered_at: dt_col(row, "discovered_at")?,
        updated_at: dt_col(row, "updated_at")?,
    })
}

fn chain_from_row(row: &sqlx::postgres::PgRow) -> Result<ModelChain> {
    Ok(ModelChain {
        id: str_col(row, "id")?,
        user_id: str_col(row, "user_id")?,
        alias: str_col(row, "alias")?,
        steps: serde_json::from_str(&str_col(row, "steps")?).unwrap_or_default(),
        is_default: bool_col(row, "is_default")?,
        created_at: dt_col(row, "created_at")?,
    })
}

fn key_from_row(row: &sqlx::postgres::PgRow) -> Result<ApiKeyRecord> {
    Ok(ApiKeyRecord {
        id: str_col(row, "id")?,
        user_id: str_col(row, "user_id")?,
        name: str_col(row, "name")?,
        prefix: str_col(row, "prefix")?,
        hash: str_col(row, "hash")?,
        kind: ApiKeyKind::parse(&str_col(row, "kind")?),
        enabled: bool_col(row, "enabled")?,
        expires_at: opt_dt_col(row, "expires_at")?,
        allowed_models: serde_json::from_str(&str_col(row, "allowed_models")?).unwrap_or_default(),
        allowed_providers: serde_json::from_str(&str_col(row, "allowed_providers")?)
            .unwrap_or_default(),
        requests_per_minute: opt_i64_col(row, "requests_per_minute")?.map(|value| value as u32),
        token_budget: opt_i64_col(row, "token_budget")?,
        tokens_used: i64_col(row, "tokens_used")?,
        created_at: dt_col(row, "created_at")?,
        last_used_at: opt_dt_col(row, "last_used_at")?,
    })
}

fn log_from_row(row: &sqlx::postgres::PgRow) -> Result<RequestLogEntry> {
    Ok(RequestLogEntry {
        id: str_col(row, "id")?,
        user_id: str_col(row, "user_id")?,
        api_key_id: opt_str_col(row, "api_key_id")?,
        requested_model: str_col(row, "requested_model")?,
        provider_id: opt_str_col(row, "provider_id")?,
        account_id: opt_str_col(row, "account_id")?,
        model_id: opt_str_col(row, "model_id")?,
        status: i64_col(row, "status")? as u16,
        error_code: opt_str_col(row, "error_code")?,
        duration_ms: i64_col(row, "duration_ms")?,
        prompt_tokens: opt_i64_col(row, "prompt_tokens")?,
        completion_tokens: opt_i64_col(row, "completion_tokens")?,
        retries: i64_col(row, "retries")? as i32,
        streamed: bool_col(row, "streamed")?,
        routing_reason: opt_str_col(row, "routing_reason")?,
        created_at: dt_col(row, "created_at")?,
    })
}

pub struct PostgresRepository {
    pool: PgPool,
}

impl PostgresRepository {
    pub async fn connect(url: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .acquire_timeout(Duration::from_secs(10))
            .connect(url)
            .await
            .map_err(db_err)?;
        sqlx::migrate!("./postgres-migrations")
            .run(&pool)
            .await
            .map_err(|error| Error::Internal(format!("database migration failed: {error}")))?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

#[async_trait]
impl Repository for PostgresRepository {
    async fn ensure_user(&self, email: &str, display_name: &str, role: UserRole) -> Result<User> {
        if let Some(row) = sqlx::query(
            "SELECT id, email, display_name, role, created_at FROM users WHERE email = $1",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?
        {
            return user_from_row(&row);
        }
        let user = User {
            id: uuid::Uuid::new_v4().to_string(),
            email: email.into(),
            display_name: display_name.into(),
            role,
            created_at: Utc::now(),
        };
        sqlx::query(
            "INSERT INTO users (id, email, display_name, role, created_at) VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(&user.id)
        .bind(&user.email)
        .bind(&user.display_name)
        .bind(user.role.as_str())
        .bind(utc(user.created_at))
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(user)
    }

    async fn get_user(&self, id: &str) -> Result<Option<User>> {
        let row = sqlx::query(
            "SELECT id, email, display_name, role, created_at FROM users WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        row.as_ref().map(user_from_row).transpose()
    }

    async fn upsert_provider(&self, provider: &ProviderConfig) -> Result<()> {
        sqlx::query(
            "INSERT INTO providers (id,slug,display_name,kind,base_url,enabled,builtin,created_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
            ON CONFLICT(slug) DO UPDATE SET display_name=EXCLUDED.display_name, kind=EXCLUDED.kind,
            base_url=EXCLUDED.base_url, enabled=EXCLUDED.enabled, builtin=EXCLUDED.builtin",
        )
        .bind(&provider.id)
        .bind(&provider.slug)
        .bind(&provider.display_name)
        .bind(provider.kind.as_str())
        .bind(&provider.base_url)
        .bind(provider.enabled)
        .bind(provider.builtin)
        .bind(utc(provider.created_at))
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn list_providers(&self) -> Result<Vec<ProviderConfig>> {
        let rows = sqlx::query("SELECT id,slug,display_name,kind,base_url,enabled,builtin,created_at FROM providers ORDER BY slug")
            .fetch_all(&self.pool).await.map_err(db_err)?;
        rows.iter().map(provider_from_row).collect()
    }

    async fn get_provider_by_slug(&self, slug: &str) -> Result<Option<ProviderConfig>> {
        let row = sqlx::query("SELECT id,slug,display_name,kind,base_url,enabled,builtin,created_at FROM providers WHERE slug=$1")
            .bind(slug).fetch_optional(&self.pool).await.map_err(db_err)?;
        row.as_ref().map(provider_from_row).transpose()
    }

    async fn insert_account(
        &self,
        account: &Account,
        credential: Option<&StoredCredential>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        sqlx::query("INSERT INTO accounts (id,user_id,provider_id,label,external_id,status,enabled,priority,plan,expires_at,last_validated_at,last_error,created_at,updated_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
            .bind(&account.id).bind(&account.user_id).bind(&account.provider_id).bind(&account.label)
            .bind(account.external_id.as_deref()).bind(account.status.as_str()).bind(account.enabled)
            .bind(account.priority as i64).bind(account.plan.as_deref()).bind(account.expires_at.map(utc))
            .bind(account.last_validated_at.map(utc)).bind(account.last_error.as_deref())
            .bind(utc(account.created_at)).bind(utc(account.updated_at))
            .execute(&mut *tx).await.map_err(db_err)?;
        if let Some(credential) = credential {
            sqlx::query("INSERT INTO credentials (id,account_id,scheme,ciphertext,aad,key_version,updated_at)
                VALUES ($1,$2,$3,$4,$5,$6,$7)
                ON CONFLICT(account_id) DO UPDATE SET scheme=EXCLUDED.scheme,ciphertext=EXCLUDED.ciphertext,
                aad=EXCLUDED.aad,key_version=EXCLUDED.key_version,updated_at=EXCLUDED.updated_at")
                .bind(uuid::Uuid::new_v4().to_string()).bind(&credential.account_id).bind(credential.scheme.as_str())
                .bind(credential.ciphertext.as_slice()).bind(&credential.aad).bind(credential.key_version as i64)
                .bind(utc(credential.updated_at)).execute(&mut *tx).await.map_err(db_err)?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(())
    }

    async fn list_accounts(&self, user_id: &str) -> Result<Vec<AccountView>> {
        let rows = sqlx::query("SELECT a.*,p.slug AS provider_slug,p.display_name AS provider_name FROM accounts a
            JOIN providers p ON p.id=a.provider_id WHERE a.user_id=$1 ORDER BY p.slug,a.priority,a.label")
            .bind(user_id).fetch_all(&self.pool).await.map_err(db_err)?;
        let quotas = sqlx::query(
            "SELECT q.* FROM quota_snapshots q
            JOIN (SELECT account_id,MAX(captured_at) mx FROM quota_snapshots GROUP BY account_id) l
            ON l.account_id=q.account_id AND l.mx=q.captured_at
            JOIN accounts a ON a.id=q.account_id WHERE a.user_id=$1",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        let mut by_account = std::collections::HashMap::new();
        for row in &quotas {
            let quota = quota_from_row(row)?;
            by_account.insert(quota.account_id.clone(), quota);
        }
        rows.iter()
            .map(|row| {
                Ok(AccountView {
                    quota: by_account.get(&account_from_row(row)?.id).cloned(),
                    provider_slug: str_col(row, "provider_slug")?,
                    provider_name: str_col(row, "provider_name")?,
                    account: account_from_row(row)?,
                })
            })
            .collect()
    }

    async fn list_all_accounts(&self) -> Result<Vec<Account>> {
        let rows = sqlx::query(
            "SELECT * FROM accounts WHERE enabled=TRUE ORDER BY provider_id,priority,label",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.iter().map(account_from_row).collect()
    }
    async fn get_account(&self, id: &str) -> Result<Option<Account>> {
        let row = sqlx::query("SELECT * FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        row.as_ref().map(account_from_row).transpose()
    }
    async fn set_account_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let result = sqlx::query("UPDATE accounts SET enabled=$1,updated_at=$2 WHERE id=$3")
            .bind(enabled)
            .bind(utc(Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        if result.rows_affected() == 0 {
            Err(Error::NotFound(format!("account {id}")))
        } else {
            Ok(())
        }
    }
    async fn set_account_status(
        &self,
        id: &str,
        status: AccountStatus,
        plan: Option<&str>,
        external_id: Option<&str>,
        expires_at: Option<DateTime<Utc>>,
        error: Option<&str>,
    ) -> Result<()> {
        let result=sqlx::query("UPDATE accounts SET status=$1,plan=COALESCE($2,plan),external_id=COALESCE($3,external_id),
            expires_at=COALESCE($4,expires_at),last_error=$5,last_validated_at=$6,updated_at=$7 WHERE id=$8")
            .bind(status.as_str()).bind(plan).bind(external_id).bind(expires_at.map(utc)).bind(error)
            .bind(utc(Utc::now())).bind(utc(Utc::now())).bind(id).execute(&self.pool).await.map_err(db_err)?;
        if result.rows_affected() == 0 {
            Err(Error::NotFound(format!("account {id}")))
        } else {
            Ok(())
        }
    }
    async fn delete_account(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM accounts WHERE id=$1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(())
    }
    async fn put_credential(&self, credential: &StoredCredential) -> Result<()> {
        sqlx::query("INSERT INTO credentials (id,account_id,scheme,ciphertext,aad,key_version,updated_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(account_id) DO UPDATE SET scheme=EXCLUDED.scheme,
            ciphertext=EXCLUDED.ciphertext,aad=EXCLUDED.aad,key_version=EXCLUDED.key_version,updated_at=EXCLUDED.updated_at")
            .bind(uuid::Uuid::new_v4().to_string()).bind(&credential.account_id).bind(credential.scheme.as_str())
            .bind(credential.ciphertext.as_slice()).bind(&credential.aad).bind(credential.key_version)
            .bind(utc(credential.updated_at)).execute(&self.pool).await.map_err(db_err)?;
        Ok(())
    }
    async fn get_credential(&self, account_id: &str) -> Result<Option<StoredCredential>> {
        let row=sqlx::query("SELECT account_id,scheme,ciphertext,aad,key_version,updated_at FROM credentials WHERE account_id=$1")
            .bind(account_id).fetch_optional(&self.pool).await.map_err(db_err)?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(StoredCredential {
            account_id: str_col(&row, "account_id")?,
            scheme: CredentialScheme::parse(&str_col(&row, "scheme")?),
            ciphertext: row.try_get::<Vec<u8>, _>("ciphertext").map_err(db_err)?,
            aad: str_col(&row, "aad")?,
            key_version: i64_col(&row, "key_version")? as i32,
            updated_at: dt_col(&row, "updated_at")?,
        }))
    }
    async fn insert_quota(&self, quota: &QuotaSnapshot) -> Result<()> {
        sqlx::query("INSERT INTO quota_snapshots (id,account_id,model_id,kind,total,remaining,used,unit,resets_at,source,available,captured_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
            .bind(&quota.id).bind(&quota.account_id).bind(quota.model_id.as_deref()).bind(quota.kind.as_str())
            .bind(quota.total).bind(quota.remaining).bind(quota.used).bind(quota.unit.as_deref())
            .bind(quota.resets_at.map(utc)).bind(&quota.source).bind(quota.available).bind(utc(quota.captured_at))
            .execute(&self.pool).await.map_err(db_err)?;
        Ok(())
    }
    async fn latest_quota(&self, account_id: &str) -> Result<Option<QuotaSnapshot>> {
        let row = sqlx::query(
            "SELECT * FROM quota_snapshots WHERE account_id=$1 ORDER BY captured_at DESC LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        row.as_ref().map(quota_from_row).transpose()
    }
    async fn upsert_models(&self, models: &[ModelSpec]) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        let now = utc(Utc::now());
        for model in models {
            sqlx::query("INSERT INTO models (id,provider_id,upstream_id,display_name,context_window,max_output_tokens,input_per_mtok,output_per_mtok,free_tier,capabilities,available,discovered_at,updated_at)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
                ON CONFLICT(id) DO UPDATE SET upstream_id=EXCLUDED.upstream_id,display_name=EXCLUDED.display_name,
                context_window=EXCLUDED.context_window,max_output_tokens=EXCLUDED.max_output_tokens,
                input_per_mtok=EXCLUDED.input_per_mtok,output_per_mtok=EXCLUDED.output_per_mtok,
                free_tier=COALESCE(EXCLUDED.free_tier,models.free_tier),capabilities=EXCLUDED.capabilities,
                available=EXCLUDED.available,updated_at=EXCLUDED.updated_at")
                .bind(&model.id).bind(&model.provider_id).bind(&model.upstream_id).bind(&model.display_name)
                .bind(model.context_window.map(|v|v as i64)).bind(model.max_output_tokens.map(|v|v as i64))
                .bind(model.input_per_mtok).bind(model.output_per_mtok).bind(model.free_tier)
                .bind(serde_json::to_string(&model.capabilities).unwrap_or_else(|_|"{}".into()))
                .bind(model.available).bind(&now).bind(&now).execute(&mut *tx).await.map_err(db_err)?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(())
    }
    async fn list_models(&self, provider_id: Option<&str>) -> Result<Vec<ModelSpec>> {
        let sql="SELECT m.*,p.slug AS provider_slug FROM models m JOIN providers p ON p.id=m.provider_id
            WHERE ($1::TEXT IS NULL OR m.provider_id=$1) ORDER BY p.slug,m.id";
        let rows = sqlx::query(sql)
            .bind(provider_id)
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        rows.iter().map(model_from_row).collect()
    }
    async fn set_model_available(&self, id: &str, available: bool) -> Result<()> {
        let result = sqlx::query("UPDATE models SET available=$1,updated_at=$2 WHERE id=$3")
            .bind(available)
            .bind(utc(Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        if result.rows_affected() == 0 {
            Err(Error::NotFound(format!("model {id}")))
        } else {
            Ok(())
        }
    }
    async fn list_chains(&self, user_id: &str) -> Result<Vec<ModelChain>> {
        let rows = sqlx::query("SELECT * FROM model_chains WHERE user_id=$1 ORDER BY alias")
            .bind(user_id)
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        rows.iter().map(chain_from_row).collect()
    }
    async fn upsert_chain(&self, chain: &ModelChain) -> Result<()> {
        let steps = serde_json::to_string(&chain.steps)
            .map_err(|e| Error::Internal(format!("cannot serialise chain steps: {e}")))?;
        sqlx::query(
            "INSERT INTO model_chains (id,user_id,alias,steps,is_default,created_at)
            VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(user_id,alias) DO UPDATE SET
            steps=EXCLUDED.steps,is_default=EXCLUDED.is_default",
        )
        .bind(&chain.id)
        .bind(&chain.user_id)
        .bind(&chain.alias)
        .bind(steps)
        .bind(chain.is_default)
        .bind(utc(chain.created_at))
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(())
    }
    async fn delete_chain(&self, user_id: &str, alias: &str) -> Result<()> {
        sqlx::query("DELETE FROM model_chains WHERE user_id=$1 AND alias=$2")
            .bind(user_id)
            .bind(alias)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(())
    }
    async fn create_api_key(&self, key: NewApiKey) -> Result<ApiKeyRecord> {
        let record = ApiKeyRecord {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: key.user_id,
            name: key.name,
            prefix: key.prefix,
            hash: key.hash,
            kind: key.kind,
            enabled: true,
            expires_at: key.expires_at,
            allowed_models: key.allowed_models,
            allowed_providers: key.allowed_providers,
            requests_per_minute: key.requests_per_minute,
            token_budget: key.token_budget,
            tokens_used: 0,
            created_at: Utc::now(),
            last_used_at: None,
        };
        sqlx::query("INSERT INTO api_keys (id,user_id,name,prefix,hash,kind,enabled,expires_at,allowed_models,allowed_providers,
            requests_per_minute,token_budget,tokens_used,created_at,last_used_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
            .bind(&record.id).bind(&record.user_id).bind(&record.name).bind(&record.prefix).bind(&record.hash)
            .bind(record.kind.as_str()).bind(record.enabled).bind(record.expires_at.map(utc))
            .bind(serde_json::to_string(&record.allowed_models).unwrap_or_else(|_|"[]".into()))
            .bind(serde_json::to_string(&record.allowed_providers).unwrap_or_else(|_|"[]".into()))
            .bind(record.requests_per_minute.map(|v|v as i64)).bind(record.token_budget).bind(record.tokens_used)
            .bind(utc(record.created_at)).bind(Option::<String>::None).execute(&self.pool).await.map_err(db_err)?;
        Ok(record)
    }
    async fn find_api_key_by_hash(&self, hash: &str) -> Result<Option<ApiKeyRecord>> {
        let row = sqlx::query("SELECT * FROM api_keys WHERE hash=$1")
            .bind(hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        if let Some(row) = &row {
            sqlx::query("UPDATE api_keys SET last_used_at=$1 WHERE id=$2")
                .bind(utc(Utc::now()))
                .bind(str_col(row, "id")?)
                .execute(&self.pool)
                .await
                .map_err(db_err)?;
        }
        row.as_ref().map(key_from_row).transpose()
    }
    async fn list_api_keys(&self, user_id: &str) -> Result<Vec<ApiKeyRecord>> {
        let rows = sqlx::query("SELECT * FROM api_keys WHERE user_id=$1 ORDER BY created_at DESC")
            .bind(user_id)
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        rows.iter().map(key_from_row).collect()
    }
    async fn revoke_api_key(&self, id: &str) -> Result<()> {
        let result = sqlx::query("UPDATE api_keys SET enabled=FALSE WHERE id=$1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        if result.rows_affected() == 0 {
            Err(Error::NotFound(format!("API key {id}")))
        } else {
            Ok(())
        }
    }
    async fn add_api_key_usage(&self, id: &str, tokens: i64) -> Result<()> {
        sqlx::query("UPDATE api_keys SET tokens_used=tokens_used+$1 WHERE id=$2")
            .bind(tokens)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(())
    }
    async fn insert_request_log(&self, entry: &RequestLogEntry) -> Result<()> {
        sqlx::query("INSERT INTO request_logs (id,user_id,api_key_id,requested_model,provider_id,account_id,model_id,status,error_code,duration_ms,prompt_tokens,completion_tokens,retries,streamed,routing_reason,created_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
            .bind(&entry.id).bind(&entry.user_id).bind(entry.api_key_id.as_deref()).bind(&entry.requested_model)
            .bind(entry.provider_id.as_deref()).bind(entry.account_id.as_deref()).bind(entry.model_id.as_deref())
            .bind(entry.status as i64).bind(entry.error_code.as_deref()).bind(entry.duration_ms)
            .bind(entry.prompt_tokens).bind(entry.completion_tokens).bind(entry.retries as i64)
            .bind(entry.streamed).bind(entry.routing_reason.as_deref()).bind(utc(entry.created_at))
            .execute(&self.pool).await.map_err(db_err)?;
        Ok(())
    }
    async fn list_request_logs(&self, user_id: &str, limit: i64) -> Result<Vec<RequestLogEntry>> {
        let rows = sqlx::query(
            "SELECT * FROM request_logs WHERE user_id=$1 ORDER BY created_at DESC LIMIT $2",
        )
        .bind(user_id)
        .bind(limit.clamp(1, 1000))
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.iter().map(log_from_row).collect()
    }
    async fn record_usage(&self, day: &str, entry: &RequestLogEntry) -> Result<()> {
        let dim = |value: Option<&str>| value.unwrap_or("").to_string();
        let failed = if entry.status >= 400 { 1i64 } else { 0 };
        sqlx::query("INSERT INTO usage_daily (day,user_id,provider_id,account_id,model_id,requests,failures,prompt_tokens,completion_tokens)
            VALUES ($1,$2,$3,$4,$5,1,$6,$7,$8)
            ON CONFLICT(day,user_id,provider_id,account_id,model_id) DO UPDATE SET
            requests=usage_daily.requests+1,failures=usage_daily.failures+EXCLUDED.failures,
            prompt_tokens=usage_daily.prompt_tokens+EXCLUDED.prompt_tokens,
            completion_tokens=usage_daily.completion_tokens+EXCLUDED.completion_tokens")
            .bind(day).bind(&entry.user_id).bind(dim(entry.provider_id.as_deref())).bind(dim(entry.account_id.as_deref()))
            .bind(dim(entry.model_id.as_deref())).bind(failed).bind(entry.prompt_tokens.unwrap_or(0))
            .bind(entry.completion_tokens.unwrap_or(0)).execute(&self.pool).await.map_err(db_err)?;
        Ok(())
    }
    async fn usage_series(&self, user_id: &str, days: i64) -> Result<Vec<UsageAggregate>> {
        let since = Utc::now() - ChronoDuration::days(days.clamp(1, 365));
        let rows=sqlx::query("SELECT day,provider_id,account_id,model_id,
            CAST(SUM(requests) AS BIGINT) requests,CAST(SUM(failures) AS BIGINT) failures,
            CAST(SUM(prompt_tokens) AS BIGINT) prompt_tokens,
            CAST(SUM(completion_tokens) AS BIGINT) completion_tokens FROM usage_daily
            WHERE user_id=$1 AND day>= $2 GROUP BY day,provider_id,account_id,model_id ORDER BY day ASC")
            .bind(user_id).bind(since.format("%Y-%m-%d").to_string()).fetch_all(&self.pool).await.map_err(db_err)?;
        let empty_to_none = |value: Option<String>| value.filter(|v| !v.is_empty());
        rows.iter()
            .map(|row| {
                Ok(UsageAggregate {
                    day: str_col(row, "day")?,
                    provider_id: empty_to_none(opt_str_col(row, "provider_id")?),
                    account_id: empty_to_none(opt_str_col(row, "account_id")?),
                    model_id: empty_to_none(opt_str_col(row, "model_id")?),
                    requests: i64_col(row, "requests")?,
                    failures: i64_col(row, "failures")?,
                    prompt_tokens: i64_col(row, "prompt_tokens")?,
                    completion_tokens: i64_col(row, "completion_tokens")?,
                })
            })
            .collect()
    }
    async fn overview(&self, user_id: &str) -> Result<OverviewStats> {
        let cutoff = utc(Utc::now() - ChronoDuration::hours(24));
        let providers = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM providers")
            .fetch_one(&self.pool)
            .await
            .map_err(db_err)?;
        let accounts =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM accounts WHERE user_id=$1")
                .bind(user_id)
                .fetch_one(&self.pool)
                .await
                .map_err(db_err)?;
        let healthy = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM accounts WHERE user_id=$1 AND status='active' AND enabled=TRUE",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(db_err)?;
        let expired = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM accounts WHERE user_id=$1 AND status IN ('expired','invalid')",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(db_err)?;
        let models = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM models")
            .fetch_one(&self.pool)
            .await
            .map_err(db_err)?;
        let available =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM models WHERE available=TRUE")
                .fetch_one(&self.pool)
                .await
                .map_err(db_err)?;
        let requests = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM request_logs WHERE user_id=$1 AND created_at>= $2",
        )
        .bind(user_id)
        .bind(&cutoff)
        .fetch_one(&self.pool)
        .await
        .map_err(db_err)?;
        let failures=sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM request_logs WHERE user_id=$1 AND status>=400 AND created_at>= $2").bind(user_id).bind(&cutoff).fetch_one(&self.pool).await.map_err(db_err)?;
        let prompt=sqlx::query_scalar::<_,i64>("SELECT CAST(COALESCE(SUM(prompt_tokens),0) AS BIGINT) FROM request_logs WHERE user_id=$1 AND created_at>= $2").bind(user_id).bind(&cutoff).fetch_one(&self.pool).await.map_err(db_err)?;
        let completion=sqlx::query_scalar::<_,i64>("SELECT CAST(COALESCE(SUM(completion_tokens),0) AS BIGINT) FROM request_logs WHERE user_id=$1 AND created_at>= $2").bind(user_id).bind(&cutoff).fetch_one(&self.pool).await.map_err(db_err)?;
        let latency=sqlx::query_scalar::<_,f64>("SELECT CAST(COALESCE(AVG(duration_ms),0) AS DOUBLE PRECISION) FROM request_logs WHERE user_id=$1 AND created_at>= $2").bind(user_id).bind(&cutoff).fetch_one(&self.pool).await.map_err(db_err)?;
        let error_rows=sqlx::query("SELECT * FROM request_logs WHERE user_id=$1 AND status>=400 ORDER BY created_at DESC LIMIT 5").bind(user_id).fetch_all(&self.pool).await.map_err(db_err)?;
        Ok(OverviewStats {
            providers,
            accounts,
            accounts_healthy: healthy,
            accounts_expired: expired,
            models,
            models_available: available,
            requests_24h: requests,
            failures_24h: failures,
            prompt_tokens_24h: prompt,
            completion_tokens_24h: completion,
            avg_latency_ms: latency,
            recent_errors: error_rows
                .iter()
                .map(log_from_row)
                .collect::<Result<Vec<_>>>()?,
        })
    }
}
