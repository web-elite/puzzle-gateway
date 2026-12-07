//! API key persistence. Only hashes are stored; plaintext exists once, in the
//! HTTP response that created the key.

use chrono::Utc;
use puzzle_core::domain::{ApiKeyKind, ApiKeyRecord, NewApiKey};
use puzzle_core::{Error, Result};

use crate::{
    bool_col, db_err, dt_col, i64_col, opt_dt_col, opt_i64_col, str_col, utc, SqliteRepository,
};

fn key_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ApiKeyRecord> {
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
        requests_per_minute: opt_i64_col(row, "requests_per_minute")?.map(|v| v as u32),
        token_budget: opt_i64_col(row, "token_budget")?,
        tokens_used: i64_col(row, "tokens_used")?,
        created_at: dt_col(row, "created_at")?,
        last_used_at: opt_dt_col(row, "last_used_at")?,
    })
}

impl SqliteRepository {
    pub(crate) async fn db_create_api_key(&self, key: NewApiKey) -> Result<ApiKeyRecord> {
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

        sqlx::query(
            "INSERT INTO api_keys (id, user_id, name, prefix, hash, kind, enabled, expires_at,
                                   allowed_models, allowed_providers, requests_per_minute,
                                   token_budget, tokens_used, created_at, last_used_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&record.id)
        .bind(&record.user_id)
        .bind(&record.name)
        .bind(&record.prefix)
        .bind(&record.hash)
        .bind(record.kind.as_str())
        .bind(record.enabled as i64)
        .bind(record.expires_at.map(utc))
        .bind(serde_json::to_string(&record.allowed_models).unwrap_or_else(|_| "[]".into()))
        .bind(serde_json::to_string(&record.allowed_providers).unwrap_or_else(|_| "[]".into()))
        .bind(record.requests_per_minute.map(|v| v as i64))
        .bind(record.token_budget)
        .bind(record.tokens_used)
        .bind(utc(record.created_at))
        .bind(Option::<String>::None)
        .execute(self.pool())
        .await
        .map_err(db_err)?;

        Ok(record)
    }

    pub(crate) async fn db_find_api_key_by_hash(&self, hash: &str) -> Result<Option<ApiKeyRecord>> {
        let row = sqlx::query("SELECT * FROM api_keys WHERE hash = ?")
            .bind(hash)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;

        if let Some(row) = &row {
            sqlx::query("UPDATE api_keys SET last_used_at = ? WHERE id = ?")
                .bind(utc(Utc::now()))
                .bind(str_col(row, "id")?)
                .execute(self.pool())
                .await
                .map_err(db_err)?;
        }
        row.as_ref().map(key_from_row).transpose()
    }

    pub(crate) async fn db_list_api_keys(&self, user_id: &str) -> Result<Vec<ApiKeyRecord>> {
        let rows = sqlx::query("SELECT * FROM api_keys WHERE user_id = ? ORDER BY created_at DESC")
            .bind(user_id)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        rows.iter().map(key_from_row).collect()
    }

    pub(crate) async fn db_revoke_api_key(&self, id: &str) -> Result<()> {
        let result = sqlx::query("UPDATE api_keys SET enabled = 0 WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await
            .map_err(db_err)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound(format!("API key {id}")));
        }
        Ok(())
    }

    pub(crate) async fn db_add_api_key_usage(&self, id: &str, tokens: i64) -> Result<()> {
        sqlx::query("UPDATE api_keys SET tokens_used = tokens_used + ? WHERE id = ?")
            .bind(tokens)
            .bind(id)
            .execute(self.pool())
            .await
            .map_err(db_err)?;
        Ok(())
    }
}
