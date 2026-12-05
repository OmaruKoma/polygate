//! Persisted gateway API keys.
//!
//! Only the SHA-256 hash is stored. The plaintext is handed back once by the
//! admin handler and never persisted, logged or echoed by the storage layer.

use chrono::{DateTime, Utc};
use sqlx::{Row, SqlitePool};

use crate::error::GatewayError;

use super::{decode_ts, encode_ts, storage_error};

#[derive(Debug, Clone)]
pub struct ApiKeyRow {
    pub id: String,
    pub name: String,
    pub key_hash: String,
    pub prefix: String,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct ApiKeyStats {
    pub id: String,
    pub requests: i64,
    pub failures: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
pub struct ApiKeyUnattributed {
    pub requests: i64,
    pub failures: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Clone)]
pub struct ApiKeyRepo {
    pool: SqlitePool,
}

impl ApiKeyRepo {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn list(&self) -> Result<Vec<ApiKeyRow>, GatewayError> {
        let rows = sqlx::query(
            "SELECT id, name, key_hash, prefix, enabled, created_at, last_used_at \
             FROM api_keys ORDER BY created_at, name",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(storage_error)?;
        rows.into_iter().map(map_row).collect()
    }

    pub async fn find(&self, id: &str) -> Result<Option<ApiKeyRow>, GatewayError> {
        let row = sqlx::query(
            "SELECT id, name, key_hash, prefix, enabled, created_at, last_used_at \
             FROM api_keys WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_error)?;
        row.map(map_row).transpose()
    }

    /// Hash the plaintext before it reaches the storage layer.
    pub async fn insert(
        &self,
        name: &str,
        key_hash: &str,
        prefix: &str,
    ) -> Result<ApiKeyRow, GatewayError> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now();
        sqlx::query(
            "INSERT INTO api_keys (id, name, key_hash, prefix, enabled, created_at) \
             VALUES (?, ?, ?, ?, 1, ?)",
        )
        .bind(&id)
        .bind(name)
        .bind(key_hash)
        .bind(prefix)
        .bind(encode_ts(now))
        .execute(&self.pool)
        .await
        .map_err(storage_error)?;
        self.find(&id)
            .await?
            .ok_or_else(|| GatewayError::internal("api key vanished after insert"))
    }

    /// Enable/disable a key. A disabled key stops verifying immediately.
    pub async fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<Option<ApiKeyRow>, GatewayError> {
        let result = sqlx::query("UPDATE api_keys SET enabled = ? WHERE id = ?")
            .bind(i64::from(enabled))
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(storage_error)?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        self.find(id).await
    }

    pub async fn delete(&self, id: &str) -> Result<bool, GatewayError> {
        let result = sqlx::query("DELETE FROM api_keys WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(storage_error)?;
        Ok(result.rows_affected() == 1)
    }

    /// Accepted hashes of enabled rows, used while rebuilding auth.
    pub async fn enabled_hashes(&self) -> Result<Vec<String>, GatewayError> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT key_hash FROM api_keys WHERE enabled = 1 ORDER BY created_at",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(storage_error)?;
        Ok(rows)
    }

    /// Stamp `last_used_at`. The stats query also derives it from request logs,
    /// so this is only needed when a caller wants the row itself fresh.
    pub async fn touch_used(&self, id: &str) -> Result<(), GatewayError> {
        let now = encode_ts(Utc::now());
        sqlx::query("UPDATE api_keys SET last_used_at = ? WHERE id = ?")
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(storage_error)?;
        Ok(())
    }

    /// Per-key usage over the whole log retention window. A key with no rows
    /// reports zero activity.
    pub async fn stats(&self) -> Result<Vec<ApiKeyStats>, GatewayError> {
        let rows = sqlx::query(
            "SELECT k.id, COUNT(l.id) AS requests, \
             COALESCE(SUM(CASE WHEN l.http_status >= 400 THEN 1 ELSE 0 END), 0) AS failures, \
             COALESCE(SUM(l.input_tokens), 0) AS input_tokens, \
             COALESCE(SUM(l.output_tokens), 0) AS output_tokens, \
             COALESCE(MAX(l.created_at), k.last_used_at) AS last_used_at \
             FROM api_keys AS k LEFT JOIN request_logs AS l ON l.api_key_id = k.id \
             GROUP BY k.id ORDER BY requests DESC, k.created_at",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(storage_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(ApiKeyStats {
                id: row.try_get("id").map_err(storage_error)?,
                requests: row.try_get("requests").map_err(storage_error)?,
                failures: row.try_get("failures").map_err(storage_error)?,
                input_tokens: row.try_get("input_tokens").map_err(storage_error)?,
                output_tokens: row.try_get("output_tokens").map_err(storage_error)?,
                last_used_at: row
                    .try_get::<Option<String>, _>("last_used_at")
                    .map_err(storage_error)?
                    .as_deref()
                    .and_then(|raw| decode_ts(raw).ok()),
            });
        }
        Ok(out)
    }

    /// Requests that carry no managed key id: config/env keys and logs written
    /// before the migration. Reported together rather than invented per key.
    pub async fn unattributed(&self) -> Result<ApiKeyUnattributed, GatewayError> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS requests, \
             COALESCE(SUM(CASE WHEN http_status >= 400 THEN 1 ELSE 0 END), 0) AS failures, \
             COALESCE(SUM(input_tokens), 0) AS input_tokens, \
             COALESCE(SUM(output_tokens), 0) AS output_tokens, \
             MAX(created_at) AS last_used_at \
             FROM request_logs WHERE api_key_id IS NULL",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(storage_error)?;
        Ok(ApiKeyUnattributed {
            requests: row.try_get("requests").map_err(storage_error)?,
            failures: row.try_get("failures").map_err(storage_error)?,
            input_tokens: row.try_get("input_tokens").map_err(storage_error)?,
            output_tokens: row.try_get("output_tokens").map_err(storage_error)?,
            last_used_at: row
                .try_get::<Option<String>, _>("last_used_at")
                .map_err(storage_error)?
                .as_deref()
                .and_then(|raw| decode_ts(raw).ok()),
        })
    }
}

fn map_row(row: sqlx::sqlite::SqliteRow) -> Result<ApiKeyRow, GatewayError> {
    Ok(ApiKeyRow {
        id: row.try_get("id").map_err(storage_error)?,
        name: row.try_get("name").map_err(storage_error)?,
        key_hash: row.try_get("key_hash").map_err(storage_error)?,
        prefix: row.try_get("prefix").map_err(storage_error)?,
        enabled: row.try_get::<i64, _>("enabled").map_err(storage_error)? == 1,
        created_at: decode_ts(
            &row.try_get::<String, _>("created_at")
                .map_err(storage_error)?,
        )?,
        last_used_at: row
            .try_get::<Option<String>, _>("last_used_at")
            .map_err(storage_error)?
            .as_deref()
            .and_then(|raw| decode_ts(raw).ok()),
    })
}
