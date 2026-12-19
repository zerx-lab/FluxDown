use super::{Db, DbError};

pub(crate) enum RecordingChange<'a> {
    Begin(&'a str),
    Landed {
        previous: &'a str,
        next: &'a str,
    },
    Retire {
        previous: &'a str,
        dir: &'a str,
        name: &'a str,
    },
}

fn key(id: &str) -> String {
    format!("recording_seal_{id}")
}

impl Db {
    pub(crate) async fn start_prepared(&self, id: &str) -> Result<bool, DbError> {
        let result = sqlx::query(
            "UPDATE tasks SET status = 1, error_message = '' WHERE id = $1 AND status = 5",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub(crate) async fn recording_journal(&self, id: &str) -> Result<Option<String>, DbError> {
        self.get_config(&key(id)).await
    }

    pub(crate) async fn completed_recording_location(
        &self,
        id: &str,
    ) -> Result<Option<(String, String)>, DbError> {
        Ok(
            sqlx::query_as("SELECT save_dir, file_name FROM tasks WHERE id = $1 AND status = 3")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// Compare the entire previous record (including operation UUID). Retiring
    /// the receipt and its watermarks must survive a crash as one operation.
    pub(crate) async fn commit_recording_change(
        &self,
        id: &str,
        change: RecordingChange<'_>,
    ) -> Result<bool, DbError> {
        let key = key(id);
        let mut write = self.durable_storage_write().await?;
        let result = async {
            let mut tx = write.begin().await?;
            let query = match change {
                RecordingChange::Begin(next) => sqlx::query(
                    "INSERT INTO config (key, value) SELECT $1, $2
                     WHERE EXISTS (SELECT 1 FROM tasks WHERE id = $3 AND status <> 3)
                     ON CONFLICT (key) DO NOTHING",
                )
                .bind(&key)
                .bind(next)
                .bind(id),
                RecordingChange::Landed { previous, next } => sqlx::query(
                    "UPDATE config SET value = $1 WHERE key = $2 AND value = $3
                     AND EXISTS (SELECT 1 FROM tasks WHERE id = $4 AND status <> 3)",
                )
                .bind(next)
                .bind(&key)
                .bind(previous)
                .bind(id),
                RecordingChange::Retire {
                    previous,
                    dir,
                    name,
                } => sqlx::query(
                    "DELETE FROM config WHERE key = $1 AND value = $2
                     AND EXISTS (SELECT 1 FROM tasks WHERE id = $3 AND status = 3
                                 AND save_dir = $4 AND file_name = $5)",
                )
                .bind(&key)
                .bind(previous)
                .bind(id)
                .bind(dir)
                .bind(name),
            };
            let changed = query.execute(&mut *tx).await?.rows_affected() == 1;
            if changed && matches!(change, RecordingChange::Retire { .. }) {
                // These names no longer prove ownership after publication.
                sqlx::query(
                    "UPDATE tasks SET http_partial_name = '', audio_partial_name = '',
                     audio_partial_version = '' WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM config WHERE key IN ($1, $2)")
                    .bind(format!("hls_resume_{id}"))
                    .bind(format!("hls_audio_resume_{id}"))
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            Ok(changed)
        }
        .await;
        write.finish(result).await
    }
}
