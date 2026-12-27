//! HLS 检查点与片段证据。

use super::Db;
use crate::error::DbError;

impl Db {
    pub(crate) async fn has_hls_source_evidence(&self, id: &str) -> Result<bool, DbError> {
        // DASH shares the config namespace but never has a numeric fragment index.
        let found: i32 = sqlx::query_scalar(
            "SELECT CASE WHEN source_changed = 2 OR EXISTS (
                 SELECT 1 FROM config WHERE key IN ('hls_resume_' || $1, 'hls_audio_resume_' || $1)
                   AND substr(value, 1, 1) BETWEEN '0' AND '9'
             ) THEN 1 ELSE 0 END FROM tasks WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?;
        Ok(found != 0)
    }

    pub(crate) async fn confirm_hls_source(
        &self,
        id: &str,
        retained_bytes: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET hls_hint = 1, source_changed = 0, downloaded_bytes = $1, total_bytes = 0
             WHERE id = $2 AND source_changed = 2",
        )
        .bind(retained_bytes)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
