//! eD2K 分块与来源。

use super::Db;
use crate::error::DbError;
use sqlx::AssertSqlSafe;
use sqlx::Row;

impl Db {
    // -----------------------------------------------------------------------
    // ED2K blocks / hashset
    // -----------------------------------------------------------------------

    /// Initialise missing block rows in bounded batches without overwriting resume state.
    pub async fn init_ed2k_blocks(&self, task_id: &str, block_count: u64) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        let mut first = 0_u64;
        while first < block_count {
            let end = first.saturating_add(256).min(block_count);
            let values = (0..end - first)
                .map(|i| format!("(${}, ${}, 0, 0, 0)", i * 2 + 1, i * 2 + 2))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "INSERT INTO ed2k_blocks (task_id, block_index, state, downloaded_bytes, retry_count) VALUES {values}
                 ON CONFLICT (task_id, block_index) DO NOTHING"
            );
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for i in first..end {
                query = query.bind(task_id).bind(i as i64);
            }
            query.execute(&mut *tx).await?;
            first = end;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Invalidated temp data must not retain verified block markers.
    pub async fn reset_ed2k_blocks(&self, task_id: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE ed2k_blocks SET state = 0, downloaded_bytes = 0 WHERE task_id = $1")
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Load all block rows for an ed2k task, ordered by block_index.
    /// Returns `(block_index, state, downloaded_bytes, retry_count)`.
    pub async fn load_ed2k_blocks(
        &self,
        task_id: &str,
    ) -> Result<Vec<(u64, i64, i64, i64)>, DbError> {
        let rows = sqlx::query(
            "SELECT block_index, state, downloaded_bytes, retry_count
             FROM ed2k_blocks WHERE task_id = $1 ORDER BY block_index",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let idx: i64 = row.try_get("block_index")?;
            out.push((
                idx as u64,
                row.try_get("state")?,
                row.try_get("downloaded_bytes")?,
                row.try_get("retry_count")?,
            ));
        }
        Ok(out)
    }

    /// Update one block's state (+ optionally bump retry_count).
    /// `bump_retry` increments retry_count atomically when true.
    pub async fn update_ed2k_block(
        &self,
        task_id: &str,
        block_index: u64,
        state: i64,
        downloaded_bytes: i64,
        bump_retry: bool,
    ) -> Result<(), DbError> {
        self.update_ed2k_blocks(
            task_id,
            &[(block_index, state, downloaded_bytes, bump_retry)],
        )
        .await
    }

    /// Commit changed blocks together; retry increments apply once per supplied row.
    pub async fn update_ed2k_blocks(
        &self,
        task_id: &str,
        blocks: &[(u64, i64, i64, bool)],
    ) -> Result<(), DbError> {
        if blocks.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for chunk in blocks.chunks(128) {
            let values = (0..chunk.len())
                .map(|i| {
                    let p = i * 5;
                    format!(
                        "(${}, ${}, ${}, ${}, ${})",
                        p + 1,
                        p + 2,
                        p + 3,
                        p + 4,
                        p + 5
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "INSERT INTO ed2k_blocks (task_id, block_index, state, downloaded_bytes, retry_count) VALUES {values}
                 ON CONFLICT (task_id, block_index) DO UPDATE SET state = excluded.state,
                 downloaded_bytes = excluded.downloaded_bytes,
                 retry_count = ed2k_blocks.retry_count + excluded.retry_count"
            );
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for &(index, state, bytes, bump_retry) in chunk {
                query = query
                    .bind(task_id)
                    .bind(index as i64)
                    .bind(state)
                    .bind(bytes)
                    .bind(i64::from(bump_retry));
            }
            query.execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Persist the verified hashset blob (concatenated 16B * part_count block
    /// hashes, network order, no phantom-tail append). Idempotent (upsert).
    pub async fn save_ed2k_hashset(&self, task_id: &str, hashes: &[u8]) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO ed2k_hashset (task_id, hashes) VALUES ($1, $2)
             ON CONFLICT (task_id) DO UPDATE SET hashes = excluded.hashes",
        )
        .bind(task_id)
        .bind(hashes)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Load the persisted hashset blob, if any.
    pub async fn load_ed2k_hashset(&self, task_id: &str) -> Result<Option<Vec<u8>>, DbError> {
        let bytes: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT hashes FROM ed2k_hashset WHERE task_id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(bytes)
    }
}
