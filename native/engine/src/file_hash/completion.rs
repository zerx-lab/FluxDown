//! Hold completion receipts until all writers have released the final output.
use crate::db::{Db, DbError};

impl Db {
    pub(crate) async fn stage_verified_output(
        &self,
        id: &str,
        digest: &str,
        version: (String, u64),
    ) -> Result<(), DbError> {
        let Some(digest) = super::index::strong_digest(digest) else {
            return Ok(());
        };
        let size = i64::try_from(version.1)
            .map_err(|_| DbError::InvalidConfig("file too large".into()))?;
        sqlx::query("INSERT INTO file_hash_index(task_id,completed_at,save_dir,file_name,output_version,size_bytes,digest,finishing)
            SELECT id,'',save_dir,file_name,$2,$3,$4,1 FROM tasks WHERE id=$1 AND completed_at=''
            ON CONFLICT(task_id) DO UPDATE SET completed_at='',output_version=excluded.output_version,
                size_bytes=excluded.size_bytes,digest=excluded.digest,finishing=1")
            .bind(id).bind(version.0).bind(size).bind(digest).execute(self.pool()).await?;
        Ok(())
    }

    pub(crate) async fn recover_file_outputs(&self) -> Result<(), DbError> {
        let pending: Vec<(String, String)> =
            sqlx::query_as("SELECT task_id,completed_at FROM file_hash_index WHERE finishing=1")
                .fetch_all(self.pool())
                .await?;
        for (id, completed) in pending {
            self.publish_file_output(&id, &completed, true).await?;
        }
        Ok(())
    }

    pub(crate) async fn finish_file_output(
        &self,
        id: &str,
        completed: &str,
    ) -> Result<(), DbError> {
        self.publish_file_output(id, completed, false).await
    }

    async fn publish_file_output(
        &self,
        id: &str,
        completed: &str,
        recovering: bool,
    ) -> Result<(), DbError> {
        #[cfg(feature = "plugins")]
        if let Some(task) = self.load_task_by_id(id).await?
            && let Some(path) =
                crate::download_manager::task_target_path(&task.save_dir, &task.file_name)
        {
            self.completion_hook_outputs.wait_for(&path).await;
        }
        // Registration changes no files. Holding the publication lock here would
        // make an immediate delete or second adoption fail its actor try-lock.
        let output = if completed.is_empty() {
            None
        } else {
            self.file_output(id).await?
        };
        let mut tx = self.begin_write().await?;
        let mut wake = false;
        if let Some((dir, name, version)) = output {
            let digest:Option<String> = sqlx::query_scalar("SELECT digest FROM file_hash_index WHERE task_id=$1 AND completed_at=$2 AND output_version=$3 AND save_dir=$4 AND file_name=$5")
                .bind(id).bind(completed).bind(&version.0).bind(&dir).bind(&name).fetch_optional(&mut *tx).await?;
            if !recovering || digest.is_some() {
                wake = self
                    .register_file_hash(
                        &mut tx,
                        id,
                        completed,
                        (&dir, &name),
                        &version,
                        digest.as_deref(),
                    )
                    .await?;
            }
        }
        sqlx::query(
            "DELETE FROM file_hash_index WHERE task_id=$1 AND completed_at=$2 AND finishing=1",
        )
        .bind(id)
        .bind(completed)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if wake {
            self.file_hash_ready.notify_one();
        }
        Ok(())
    }
}
