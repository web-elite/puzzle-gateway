//! Telemetry persistence: request logs, daily aggregates and overview counters.
//!
//! Prompt text and response bodies are deliberately not part of the schema.

use chrono::{Duration, Utc};
use puzzle_core::domain::{OverviewStats, RequestLogEntry, UsageAggregate};
use puzzle_core::Result;

use crate::{
    bool_col, db_err, dt_col, i64_col, opt_i64_col, opt_str_col, str_col, utc, SqliteRepository,
};

fn log_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<RequestLogEntry> {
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

fn dim(value: Option<&str>) -> String {
    value.unwrap_or("").to_string()
}

impl SqliteRepository {
    pub(crate) async fn db_insert_request_log(&self, entry: &RequestLogEntry) -> Result<()> {
        sqlx::query(
            "INSERT INTO request_logs (id, user_id, api_key_id, requested_model, provider_id,
                                       account_id, model_id, status, error_code, duration_ms,
                                       prompt_tokens, completion_tokens, retries, streamed,
                                       routing_reason, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&entry.id)
        .bind(&entry.user_id)
        .bind(entry.api_key_id.as_deref())
        .bind(&entry.requested_model)
        .bind(entry.provider_id.as_deref())
        .bind(entry.account_id.as_deref())
        .bind(entry.model_id.as_deref())
        .bind(entry.status as i64)
        .bind(entry.error_code.as_deref())
        .bind(entry.duration_ms)
        .bind(entry.prompt_tokens)
        .bind(entry.completion_tokens)
        .bind(entry.retries as i64)
        .bind(entry.streamed as i64)
        .bind(entry.routing_reason.as_deref())
        .bind(utc(entry.created_at))
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    pub(crate) async fn db_list_request_logs(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<RequestLogEntry>> {
        let rows = sqlx::query(
            "SELECT * FROM request_logs WHERE user_id = ? ORDER BY created_at DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(limit.clamp(1, 1000))
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        rows.iter().map(log_from_row).collect()
    }

    pub(crate) async fn db_record_usage(&self, day: &str, entry: &RequestLogEntry) -> Result<()> {
        let failed = if entry.status >= 400 { 1i64 } else { 0 };
        sqlx::query(
            "INSERT INTO usage_daily (day, user_id, provider_id, account_id, model_id, requests,
                                      failures, prompt_tokens, completion_tokens)
             VALUES (?, ?, ?, ?, ?, 1, ?, ?, ?)
             ON CONFLICT(day, user_id, provider_id, account_id, model_id) DO UPDATE SET
                requests = usage_daily.requests + 1,
                failures = usage_daily.failures + excluded.failures,
                prompt_tokens = usage_daily.prompt_tokens + excluded.prompt_tokens,
                completion_tokens = usage_daily.completion_tokens + excluded.completion_tokens",
        )
        .bind(day)
        .bind(&entry.user_id)
        .bind(dim(entry.provider_id.as_deref()))
        .bind(dim(entry.account_id.as_deref()))
        .bind(dim(entry.model_id.as_deref()))
        .bind(failed)
        .bind(entry.prompt_tokens.unwrap_or(0))
        .bind(entry.completion_tokens.unwrap_or(0))
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    pub(crate) async fn db_usage_series(
        &self,
        user_id: &str,
        days: i64,
    ) -> Result<Vec<UsageAggregate>> {
        let since = Utc::now() - Duration::days(days.clamp(1, 365));
        let rows = sqlx::query(
            "SELECT day, provider_id, account_id, model_id,
                    SUM(requests) AS requests,
                    SUM(failures) AS failures,
                    SUM(prompt_tokens) AS prompt_tokens,
                    SUM(completion_tokens) AS completion_tokens
             FROM usage_daily
             WHERE user_id = ? AND day >= ?
             GROUP BY day, provider_id, account_id, model_id
             ORDER BY day ASC",
        )
        .bind(user_id)
        .bind(since.format("%Y-%m-%d").to_string())
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;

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

    pub(crate) async fn db_overview(&self, user_id: &str) -> Result<OverviewStats> {
        let cutoff = utc(Utc::now() - Duration::hours(24));

        let providers = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM providers")
            .fetch_one(self.pool())
            .await
            .map_err(db_err)?;
        let accounts =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM accounts WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(self.pool())
                .await
                .map_err(db_err)?;
        let accounts_healthy = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM accounts WHERE user_id = ? AND status = 'active' AND enabled = 1",
        )
        .bind(user_id)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        let accounts_expired = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM accounts WHERE user_id = ? AND status IN ('expired', 'invalid')",
        )
        .bind(user_id)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        let models = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM models")
            .fetch_one(self.pool())
            .await
            .map_err(db_err)?;
        let models_available =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM models WHERE available = 1")
                .fetch_one(self.pool())
                .await
                .map_err(db_err)?;

        let requests_24h = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM request_logs WHERE user_id = ? AND created_at >= ?",
        )
        .bind(user_id)
        .bind(&cutoff)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        let failures_24h = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM request_logs WHERE user_id = ? AND status >= 400 AND created_at >= ?",
        )
        .bind(user_id)
        .bind(&cutoff)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        let prompt_tokens_24h = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(prompt_tokens), 0) FROM request_logs WHERE user_id = ? AND created_at >= ?",
        )
        .bind(user_id)
        .bind(&cutoff)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        let completion_tokens_24h = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(completion_tokens), 0) FROM request_logs WHERE user_id = ? AND created_at >= ?",
        )
        .bind(user_id)
        .bind(&cutoff)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        let avg_latency_ms = sqlx::query_scalar::<_, f64>(
            // CAST keeps the column REAL even when the aggregate is empty:
            // SQLite would otherwise return INTEGER 0 and fail f64 decoding.
            "SELECT CAST(COALESCE(AVG(duration_ms), 0) AS REAL) FROM request_logs
             WHERE user_id = ? AND created_at >= ?",
        )
        .bind(user_id)
        .bind(&cutoff)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;

        let error_rows = sqlx::query(
            "SELECT * FROM request_logs WHERE user_id = ? AND status >= 400
             ORDER BY created_at DESC LIMIT 5",
        )
        .bind(user_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;

        Ok(OverviewStats {
            providers,
            accounts,
            accounts_healthy,
            accounts_expired,
            models,
            models_available,
            requests_24h,
            failures_24h,
            prompt_tokens_24h,
            completion_tokens_24h,
            avg_latency_ms,
            recent_errors: error_rows
                .iter()
                .map(log_from_row)
                .collect::<Result<Vec<_>>>()?,
        })
    }
}
