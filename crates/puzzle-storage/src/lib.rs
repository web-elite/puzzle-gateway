//! SQLite adapter for [`puzzle_core::ports::Repository`].
//!
//! The SQL here is intentionally plain (no stored procedures, no SQLite-only
//! features in the hot paths) so a PostgreSQL adapter can implement the same
//! port. Where SQLite syntax is used — `ON CONFLICT ... DO UPDATE`, `?`
//! placeholders — the PostgreSQL translation is a small, local change and is
//! tracked in `docs/DATABASE.md`.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::{Row, SqlitePool};

use puzzle_core::domain::{
    Account, AccountStatus, CredentialScheme, ProviderConfig, ProviderKind, QuotaKind,
    QuotaSnapshot, StoredCredential, User, UserRole,
};
use puzzle_core::ports::AccountView;
use puzzle_core::Error;
use puzzle_core::Result;

mod catalog;
mod keys;
mod postgres;
mod telemetry;

pub use postgres::PostgresRepository;

pub struct SqliteRepository {
    pool: SqlitePool,
}

impl SqliteRepository {
    /// Opens (creating if needed) the database and runs migrations.
    pub async fn connect(url: &str) -> Result<Self> {
        let mut options = SqliteConnectOptions::from_str(url)
            .map_err(|e| Error::InvalidRequest(format!("invalid database URL: {e}")))?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));

        if let Some(path) = url.strip_prefix("sqlite://") {
            let path = path.split('?').next().unwrap_or(path);
            if path != ":memory:" && !path.is_empty() {
                if let Some(parent) = Path::new(path).parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent).map_err(|e| {
                            Error::Internal(format!("cannot create data directory: {e}"))
                        })?;
                    }
                }
            }
        }
        if url.contains(":memory:") {
            options = options.shared_cache(true);
        }

        let pool = SqlitePoolOptions::new()
            .max_connections(if url.contains(":memory:") { 1 } else { 8 })
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .map_err(db_err)?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|e| Error::Internal(format!("database migration failed: {e}")))?;

        Ok(Self { pool })
    }

    /// Single-connection in-memory database for tests.
    pub async fn connect_memory() -> Result<Self> {
        Self::connect("sqlite::memory:").await
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

pub(crate) fn db_err(error: sqlx::Error) -> Error {
    match error {
        sqlx::Error::RowNotFound => Error::NotFound("row not found".into()),
        other => Error::Internal(format!("database error: {other}")),
    }
}

pub(crate) fn utc(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn parse_utc(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub(crate) fn str_col(row: &SqliteRow, name: &str) -> Result<String> {
    row.try_get::<String, _>(name).map_err(db_err)
}

pub(crate) fn opt_str_col(row: &SqliteRow, name: &str) -> Result<Option<String>> {
    row.try_get::<Option<String>, _>(name).map_err(db_err)
}

pub(crate) fn i64_col(row: &SqliteRow, name: &str) -> Result<i64> {
    row.try_get::<i64, _>(name).map_err(db_err)
}

pub(crate) fn opt_i64_col(row: &SqliteRow, name: &str) -> Result<Option<i64>> {
    row.try_get::<Option<i64>, _>(name).map_err(db_err)
}

pub(crate) fn opt_f64_col(row: &SqliteRow, name: &str) -> Result<Option<f64>> {
    row.try_get::<Option<f64>, _>(name).map_err(db_err)
}

pub(crate) fn bool_col(row: &SqliteRow, name: &str) -> Result<bool> {
    Ok(i64_col(row, name)? != 0)
}

pub(crate) fn dt_col(row: &SqliteRow, name: &str) -> Result<DateTime<Utc>> {
    Ok(parse_utc(&str_col(row, name)?))
}

pub(crate) fn opt_dt_col(row: &SqliteRow, name: &str) -> Result<Option<DateTime<Utc>>> {
    Ok(opt_str_col(row, name)?.map(|value| parse_utc(&value)))
}

fn user_from_row(row: &SqliteRow) -> Result<User> {
    Ok(User {
        id: str_col(row, "id")?,
        email: str_col(row, "email")?,
        display_name: str_col(row, "display_name")?,
        role: UserRole::parse(&str_col(row, "role")?),
        created_at: dt_col(row, "created_at")?,
    })
}

pub(crate) fn provider_from_row(row: &SqliteRow) -> Result<ProviderConfig> {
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

pub(crate) fn account_from_row(row: &SqliteRow) -> Result<Account> {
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

pub(crate) fn quota_from_row(row: &SqliteRow) -> Result<QuotaSnapshot> {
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

async fn insert_credential(
    tx: &mut sqlx::SqliteConnection,
    credential: &StoredCredential,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO credentials (id, account_id, scheme, ciphertext, aad, key_version, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(account_id) DO UPDATE SET
            scheme = excluded.scheme,
            ciphertext = excluded.ciphertext,
            aad = excluded.aad,
            key_version = excluded.key_version,
            updated_at = excluded.updated_at",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&credential.account_id)
    .bind(credential.scheme.as_str())
    .bind(credential.ciphertext.as_slice())
    .bind(&credential.aad)
    .bind(credential.key_version as i64)
    .bind(utc(credential.updated_at))
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// port implementation
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl puzzle_core::ports::Repository for SqliteRepository {
    async fn ensure_user(&self, email: &str, display_name: &str, role: UserRole) -> Result<User> {
        let existing = sqlx::query(
            "SELECT id, email, display_name, role, created_at FROM users WHERE email = ?",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;

        if let Some(row) = existing {
            return user_from_row(&row);
        }

        let user = User {
            id: uuid::Uuid::new_v4().to_string(),
            email: email.to_string(),
            display_name: display_name.to_string(),
            role,
            created_at: Utc::now(),
        };
        sqlx::query(
            "INSERT INTO users (id, email, display_name, role, created_at) VALUES (?, ?, ?, ?, ?)",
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
        let row =
            sqlx::query("SELECT id, email, display_name, role, created_at FROM users WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(db_err)?;
        row.as_ref().map(user_from_row).transpose()
    }

    async fn upsert_provider(&self, provider: &ProviderConfig) -> Result<()> {
        sqlx::query(
            "INSERT INTO providers (id, slug, display_name, kind, base_url, enabled, builtin, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(slug) DO UPDATE SET
                display_name = excluded.display_name,
                kind = excluded.kind,
                base_url = excluded.base_url,
                enabled = excluded.enabled,
                builtin = excluded.builtin",
        )
        .bind(&provider.id)
        .bind(&provider.slug)
        .bind(&provider.display_name)
        .bind(provider.kind.as_str())
        .bind(&provider.base_url)
        .bind(provider.enabled as i64)
        .bind(provider.builtin as i64)
        .bind(utc(provider.created_at))
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn list_providers(&self) -> Result<Vec<ProviderConfig>> {
        let rows = sqlx::query(
            "SELECT id, slug, display_name, kind, base_url, enabled, builtin, created_at
             FROM providers ORDER BY slug",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.iter().map(provider_from_row).collect()
    }

    async fn get_provider_by_slug(&self, slug: &str) -> Result<Option<ProviderConfig>> {
        let row = sqlx::query(
            "SELECT id, slug, display_name, kind, base_url, enabled, builtin, created_at
             FROM providers WHERE slug = ?",
        )
        .bind(slug)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        row.as_ref().map(provider_from_row).transpose()
    }

    async fn insert_account(
        &self,
        account: &Account,
        credential: Option<&StoredCredential>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        sqlx::query(
            "INSERT INTO accounts (id, user_id, provider_id, label, external_id, status, enabled,
                                   priority, plan, expires_at, last_validated_at, last_error,
                                   created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&account.id)
        .bind(&account.user_id)
        .bind(&account.provider_id)
        .bind(&account.label)
        .bind(account.external_id.as_deref())
        .bind(account.status.as_str())
        .bind(account.enabled as i64)
        .bind(account.priority as i64)
        .bind(account.plan.as_deref())
        .bind(account.expires_at.map(utc))
        .bind(account.last_validated_at.map(utc))
        .bind(account.last_error.as_deref())
        .bind(utc(account.created_at))
        .bind(utc(account.updated_at))
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(db) if db.is_unique_violation() => Error::Conflict(
                "an account with this label already exists for this provider".into(),
            ),
            other => db_err(other),
        })?;

        if let Some(credential) = credential {
            insert_credential(&mut tx, credential).await?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(())
    }

    async fn list_accounts(&self, user_id: &str) -> Result<Vec<AccountView>> {
        let rows = sqlx::query(
            "SELECT a.*, p.slug AS provider_slug, p.display_name AS provider_name
             FROM accounts a JOIN providers p ON p.id = a.provider_id
             WHERE a.user_id = ?
             ORDER BY p.slug, a.priority, a.label",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;

        let quotas = sqlx::query(
            "SELECT q.* FROM quota_snapshots q
             JOIN (SELECT account_id, MAX(captured_at) AS mx FROM quota_snapshots GROUP BY account_id) l
               ON l.account_id = q.account_id AND l.mx = q.captured_at
             JOIN accounts a ON a.id = q.account_id
             WHERE a.user_id = ?",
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
                let account = account_from_row(row)?;
                Ok(AccountView {
                    quota: by_account.get(&account.id).cloned(),
                    provider_slug: str_col(row, "provider_slug")?,
                    provider_name: str_col(row, "provider_name")?,
                    account,
                })
            })
            .collect()
    }

    async fn list_all_accounts(&self) -> Result<Vec<Account>> {
        let rows = sqlx::query(
            "SELECT * FROM accounts WHERE enabled = 1 ORDER BY provider_id, priority, label",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.iter().map(account_from_row).collect()
    }

    async fn get_account(&self, id: &str) -> Result<Option<Account>> {
        let row = sqlx::query("SELECT * FROM accounts WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        row.as_ref().map(account_from_row).transpose()
    }

    async fn set_account_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let result = sqlx::query("UPDATE accounts SET enabled = ?, updated_at = ? WHERE id = ?")
            .bind(enabled as i64)
            .bind(utc(Utc::now()))
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound(format!("account {id}")));
        }
        Ok(())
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
        let result = sqlx::query(
            "UPDATE accounts SET status = ?, plan = COALESCE(?, plan),
                    external_id = COALESCE(?, external_id),
                    expires_at = COALESCE(?, expires_at),
                    last_error = ?, last_validated_at = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(status.as_str())
        .bind(plan)
        .bind(external_id)
        .bind(expires_at.map(utc))
        .bind(error)
        .bind(utc(Utc::now()))
        .bind(utc(Utc::now()))
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound(format!("account {id}")));
        }
        Ok(())
    }

    async fn delete_account(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM accounts WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(())
    }

    async fn put_credential(&self, credential: &StoredCredential) -> Result<()> {
        let mut connection = self.pool.acquire().await.map_err(db_err)?;
        insert_credential(&mut connection, credential).await
    }

    async fn get_credential(&self, account_id: &str) -> Result<Option<StoredCredential>> {
        let row = sqlx::query(
            "SELECT account_id, scheme, ciphertext, aad, key_version, updated_at
             FROM credentials WHERE account_id = ?",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;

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
        sqlx::query(
            "INSERT INTO quota_snapshots (id, account_id, model_id, kind, total, remaining, used,
                                          unit, resets_at, source, available, captured_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&quota.id)
        .bind(&quota.account_id)
        .bind(quota.model_id.as_deref())
        .bind(quota.kind.as_str())
        .bind(quota.total)
        .bind(quota.remaining)
        .bind(quota.used)
        .bind(quota.unit.as_deref())
        .bind(quota.resets_at.map(utc))
        .bind(&quota.source)
        .bind(quota.available as i64)
        .bind(utc(quota.captured_at))
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn latest_quota(&self, account_id: &str) -> Result<Option<QuotaSnapshot>> {
        let row = sqlx::query(
            "SELECT * FROM quota_snapshots WHERE account_id = ? ORDER BY captured_at DESC LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        row.as_ref().map(quota_from_row).transpose()
    }

    // ---- catalogue, keys and telemetry -----------------------------------
    //
    // These live as inherent methods next to their SQL in `catalog.rs`,
    // `keys.rs` and `telemetry.rs`. Multiple trait impl blocks for one type are
    // not allowed in Rust, so this single impl block is the storage port's only
    // surface and forwards to them.

    async fn upsert_models(&self, models: &[puzzle_core::domain::ModelSpec]) -> Result<()> {
        self.db_upsert_models(models).await
    }

    async fn list_models(
        &self,
        provider_id: Option<&str>,
    ) -> Result<Vec<puzzle_core::domain::ModelSpec>> {
        self.db_list_models(provider_id).await
    }

    async fn set_model_available(&self, id: &str, available: bool) -> Result<()> {
        self.db_set_model_available(id, available).await
    }

    async fn list_chains(&self, user_id: &str) -> Result<Vec<puzzle_core::domain::ModelChain>> {
        self.db_list_chains(user_id).await
    }

    async fn upsert_chain(&self, chain: &puzzle_core::domain::ModelChain) -> Result<()> {
        self.db_upsert_chain(chain).await
    }

    async fn delete_chain(&self, user_id: &str, alias: &str) -> Result<()> {
        self.db_delete_chain(user_id, alias).await
    }

    async fn create_api_key(
        &self,
        key: puzzle_core::domain::NewApiKey,
    ) -> Result<puzzle_core::domain::ApiKeyRecord> {
        self.db_create_api_key(key).await
    }

    async fn find_api_key_by_hash(
        &self,
        hash: &str,
    ) -> Result<Option<puzzle_core::domain::ApiKeyRecord>> {
        self.db_find_api_key_by_hash(hash).await
    }

    async fn list_api_keys(&self, user_id: &str) -> Result<Vec<puzzle_core::domain::ApiKeyRecord>> {
        self.db_list_api_keys(user_id).await
    }

    async fn revoke_api_key(&self, id: &str) -> Result<()> {
        self.db_revoke_api_key(id).await
    }

    async fn add_api_key_usage(&self, id: &str, tokens: i64) -> Result<()> {
        self.db_add_api_key_usage(id, tokens).await
    }

    async fn insert_request_log(&self, entry: &puzzle_core::domain::RequestLogEntry) -> Result<()> {
        self.db_insert_request_log(entry).await
    }

    async fn list_request_logs(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<puzzle_core::domain::RequestLogEntry>> {
        self.db_list_request_logs(user_id, limit).await
    }

    async fn record_usage(
        &self,
        day: &str,
        entry: &puzzle_core::domain::RequestLogEntry,
    ) -> Result<()> {
        self.db_record_usage(day, entry).await
    }

    async fn usage_series(
        &self,
        user_id: &str,
        days: i64,
    ) -> Result<Vec<puzzle_core::domain::UsageAggregate>> {
        self.db_usage_series(user_id, days).await
    }

    async fn overview(&self, user_id: &str) -> Result<puzzle_core::domain::OverviewStats> {
        self.db_overview(user_id).await
    }
}
