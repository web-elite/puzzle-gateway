//! Model catalogue and routing-chain persistence.

use puzzle_core::domain::{Capabilities, ModelChain, ModelSpec};
use puzzle_core::{Error, Result};

use crate::{bool_col, db_err, dt_col, opt_f64_col, opt_i64_col, str_col, utc, SqliteRepository};

fn model_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ModelSpec> {
    let capabilities: Capabilities =
        serde_json::from_str(&str_col(row, "capabilities")?).unwrap_or_default();
    Ok(ModelSpec {
        id: str_col(row, "id")?,
        provider_id: str_col(row, "provider_id")?,
        provider_slug: str_col(row, "provider_slug")?,
        upstream_id: str_col(row, "upstream_id")?,
        display_name: str_col(row, "display_name")?,
        context_window: opt_i64_col(row, "context_window")?.map(|v| v as u32),
        max_output_tokens: opt_i64_col(row, "max_output_tokens")?.map(|v| v as u32),
        input_per_mtok: opt_f64_col(row, "input_per_mtok")?,
        output_per_mtok: opt_f64_col(row, "output_per_mtok")?,
        free_tier: opt_i64_col(row, "free_tier")?.map(|v| v != 0),
        capabilities,
        available: bool_col(row, "available")?,
        discovered_at: dt_col(row, "discovered_at")?,
        updated_at: dt_col(row, "updated_at")?,
    })
}

fn chain_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ModelChain> {
    let steps: Vec<String> = serde_json::from_str(&str_col(row, "steps")?).unwrap_or_default();
    Ok(ModelChain {
        id: str_col(row, "id")?,
        user_id: str_col(row, "user_id")?,
        alias: str_col(row, "alias")?,
        steps,
        is_default: bool_col(row, "is_default")?,
        created_at: dt_col(row, "created_at")?,
    })
}

impl SqliteRepository {
    pub(crate) async fn db_upsert_models(&self, models: &[ModelSpec]) -> Result<()> {
        let now = utc(chrono::Utc::now());
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        for model in models {
            sqlx::query(
                "INSERT INTO models (id, provider_id, upstream_id, display_name, context_window,
                                     max_output_tokens, input_per_mtok, output_per_mtok, free_tier,
                                     capabilities, available, discovered_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET
                    upstream_id = excluded.upstream_id,
                    display_name = excluded.display_name,
                    context_window = excluded.context_window,
                    max_output_tokens = excluded.max_output_tokens,
                    input_per_mtok = excluded.input_per_mtok,
                    output_per_mtok = excluded.output_per_mtok,
                    free_tier = COALESCE(excluded.free_tier, models.free_tier),
                    capabilities = excluded.capabilities,
                    available = excluded.available,
                    updated_at = excluded.updated_at",
            )
            .bind(&model.id)
            .bind(&model.provider_id)
            .bind(&model.upstream_id)
            .bind(&model.display_name)
            .bind(model.context_window.map(|v| v as i64))
            .bind(model.max_output_tokens.map(|v| v as i64))
            .bind(model.input_per_mtok)
            .bind(model.output_per_mtok)
            .bind(model.free_tier.map(|v| v as i64))
            .bind(serde_json::to_string(&model.capabilities).unwrap_or_else(|_| "{}".into()))
            .bind(model.available as i64)
            .bind(now.clone())
            .bind(now.clone())
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(())
    }

    pub(crate) async fn db_list_models(&self, provider_id: Option<&str>) -> Result<Vec<ModelSpec>> {
        // `provider_slug` is joined in so callers never need a second lookup.
        let sql = "SELECT m.*, p.slug AS provider_slug
                   FROM models m JOIN providers p ON p.id = m.provider_id
                   WHERE (? IS NULL OR m.provider_id = ?)
                   ORDER BY p.slug, m.id";
        let rows = sqlx::query(sql)
            .bind(provider_id)
            .bind(provider_id)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        rows.iter().map(model_from_row).collect()
    }

    pub(crate) async fn db_set_model_available(&self, id: &str, available: bool) -> Result<()> {
        let result = sqlx::query("UPDATE models SET available = ?, updated_at = ? WHERE id = ?")
            .bind(available as i64)
            .bind(utc(chrono::Utc::now()))
            .bind(id)
            .execute(self.pool())
            .await
            .map_err(db_err)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound(format!("model {id}")));
        }
        Ok(())
    }

    pub(crate) async fn db_list_chains(&self, user_id: &str) -> Result<Vec<ModelChain>> {
        let rows = sqlx::query("SELECT * FROM model_chains WHERE user_id = ? ORDER BY alias")
            .bind(user_id)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        rows.iter().map(chain_from_row).collect()
    }

    pub(crate) async fn db_upsert_chain(&self, chain: &ModelChain) -> Result<()> {
        let steps = serde_json::to_string(&chain.steps)
            .map_err(|e| Error::Internal(format!("cannot serialise chain steps: {e}")))?;
        sqlx::query(
            "INSERT INTO model_chains (id, user_id, alias, steps, is_default, created_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(user_id, alias) DO UPDATE SET
                steps = excluded.steps,
                is_default = excluded.is_default",
        )
        .bind(&chain.id)
        .bind(&chain.user_id)
        .bind(&chain.alias)
        .bind(steps)
        .bind(chain.is_default as i64)
        .bind(utc(chain.created_at))
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    pub(crate) async fn db_delete_chain(&self, user_id: &str, alias: &str) -> Result<()> {
        sqlx::query("DELETE FROM model_chains WHERE user_id = ? AND alias = ?")
            .bind(user_id)
            .bind(alias)
            .execute(self.pool())
            .await
            .map_err(db_err)?;
        Ok(())
    }
}
