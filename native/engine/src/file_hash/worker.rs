use crate::{
    db::{Db, DbError},
    download_manager::task_target_path,
    file_hash::output_version,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

type Output = (String, String, (String, u64));

impl Db {
    pub(crate) async fn file_output(&self, id: &str) -> Result<Option<Output>, DbError> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT save_dir,file_name FROM tasks t
             WHERE id=$1 AND is_directory=0 AND file_missing=0
               AND NOT EXISTS (SELECT 1 FROM task_artifacts a
                               WHERE a.task_id=t.id AND a.file_name<>t.file_name)",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        let Some((dir, name)) = row else {
            return Ok(None);
        };
        let Some(path) = task_target_path(&dir, &name) else {
            return Ok(None);
        };
        match tokio::task::spawn_blocking(move || output_version(&path))
            .await
            .map_err(std::io::Error::other)?
        {
            Ok(version) => Ok(Some((dir, name, version))),
            Err(error) => {
                tracing::debug!(task = id, reason = ?std::mem::discriminant(&error), "file output not eligible");
                Ok(None)
            }
        }
    }

    pub(crate) fn start_file_hashes(
        &self,
        gate: Arc<Semaphore>,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let db = self.clone();
        tokio::spawn(async move {
            let mut failures = 0;
            loop {
                let permit = tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    permit = gate.clone().acquire_owned() => match permit {
                        Ok(permit) => permit,
                        Err(_) => break,
                    },
                };
                // Do not drop an in-flight blocking read on shutdown: the read
                // checks the same token between chunks and leaves its row pending.
                match db.process_file_hash(permit, &cancel).await {
                    Ok(true) => {
                        failures = 0;
                        continue;
                    }
                    Ok(false) => failures = 0,
                    Err(error) => {
                        tracing::warn!(%error, "file hash queue unavailable");
                        let delay = Duration::from_secs(2 << failures);
                        failures = (failures + 1).min(5);
                        tokio::select! {
                            () = cancel.cancelled() => break,
                            () = tokio::time::sleep(delay) => continue,
                            () = db.file_hash_ready.notified() => continue,
                        }
                    }
                }
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = db.file_hash_ready.notified() => {}
                }
            }
        })
    }
}
