use super::{Db, DbError};

pub(crate) enum RecordingChange<'a> {
    Begin {
        next: &'a str,
        video: Option<(&'a str, &'a str)>,
        audio: Option<(&'a str, &'a str)>,
    },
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

pub(super) fn key(id: &str) -> String {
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

    /// During final routing the recording journal still owns its source
    /// tracks. They are not sidecars and will retire at their recorded paths.
    pub(crate) async fn recording_owns_audio_input(
        &self,
        id: &str,
        path: &std::path::Path,
    ) -> Result<bool, crate::error::DownloadError> {
        use crate::recording_state::receipt::{Journal, Phase};

        let Some(raw) = self.recording_journal(id).await? else {
            return Ok(false);
        };
        let record = Journal::decode(id, &raw)?;
        let path = std::path::absolute(path)?;
        Ok(matches!(record.phase, Phase::Intent) && record.audio.is_some_and(|a| a.path == path))
    }

    pub(crate) async fn recording_journal(&self, id: &str) -> Result<Option<String>, DbError> {
        self.get_config(&key(id)).await
    }

    /// The audio path is reserved by the adapter. The primary path is only
    /// registered together with its first, exclusive watermark.
    pub(crate) async fn initialize_recording_track(
        &self,
        id: &str,
        name: &str,
        audio: bool,
        checkpoint: &str,
        value: &str,
    ) -> Result<bool, DbError> {
        let mut write = self.durable_storage_write().await?;
        let result = async {
            let mut tx = write.begin().await?;
            let claimed = if audio {
                self.recording_path_available(&mut tx, id, name, true)
                    .await?
            } else {
                sqlx::query(
                    "UPDATE tasks SET http_partial_name = $1, downloaded_bytes = 0,
                     http_single_resume_bytes = 0, src_cdn_bytes = 0, src_proxy_bytes = 0,
                     src_nic_bytes = 0 WHERE id = $2 AND status <> 3
                     AND http_partial_name = '' AND audio_partial_name <> $1",
                )
                .bind(name)
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                    == 1
            };
            if !claimed
                || sqlx::query(
                    "INSERT INTO config (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING",
                )
                .bind(checkpoint)
                .bind(value)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                    != 1
            {
                tx.rollback().await?;
                return Ok(false);
            }
            tx.commit().await?;
            Ok(true)
        }
        .await;
        write.finish(result).await
    }

    async fn recording_path_available(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        id: &str,
        name: &str,
        audio: bool,
    ) -> Result<bool, sqlx::Error> {
        // Wait out a possibly in-flight COMMIT before checking the watermark
        // in a new statement. SQLite already holds BEGIN IMMEDIATE.
        let query = match self.backend {
            super::Backend::Sqlite => {
                "SELECT http_partial_name, audio_partial_name FROM tasks WHERE id = $1 AND status <> 3"
            }
            super::Backend::Postgres => {
                "SELECT http_partial_name, audio_partial_name FROM tasks WHERE id = $1 AND status <> 3 FOR UPDATE"
            }
        };
        let names: Option<(String, String)> = sqlx::query_as(query)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
        Ok(names.is_some_and(|(primary, secondary)| {
            if audio {
                secondary == name && primary != name
            } else {
                primary.is_empty() && secondary != name
            }
        }))
    }

    pub(crate) async fn recording_track_unclaimed(
        &self,
        id: &str,
        name: &str,
        audio: bool,
        checkpoint: &str,
    ) -> Result<bool, DbError> {
        let mut write = self.durable_storage_write().await?;
        let result = async {
            let mut tx = write.begin().await?;
            let unclaimed = self
                .recording_path_available(&mut tx, id, name, audio)
                .await?
                && sqlx::query("SELECT 1 FROM config WHERE key = $1")
                    .bind(checkpoint)
                    .fetch_optional(&mut *tx)
                    .await?
                    .is_none();
            tx.commit().await?;
            Ok(unclaimed)
        }
        .await;
        write.finish(result).await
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
                RecordingChange::Begin { next, .. } => sqlx::query(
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
            if changed && let RecordingChange::Begin { video, audio, .. } = change {
                for (prefix, refresh) in [("hls_resume_", video), ("hls_audio_resume_", audio)] {
                    let Some((previous, next)) = refresh else {
                        continue;
                    };
                    if sqlx::query("UPDATE config SET value = $1 WHERE key = $2 AND value = $3")
                        .bind(next)
                        .bind(format!("{prefix}{id}"))
                        .bind(previous)
                        .execute(&mut *tx)
                        .await?
                        .rows_affected()
                        != 1
                    {
                        tx.rollback().await?;
                        return Ok(false);
                    }
                }
            }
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

#[cfg(test)]
mod tests {
    use super::RecordingChange::{Begin, Landed, Retire};
    use super::{Db, DbError};
    use crate::recording::fixtures::{Directory, with_pg};

    const DIR: &str = "/recordings";
    const NAME: &str = "episode.ts";
    const INTENT: &str = r#"{"operation":"a","phase":"intent"}"#;
    const RECEIPT: &str = r#"{"operation":"a","phase":"landed"}"#;

    async fn assert_journal_cas(db: &Db) -> Result<(), DbError> {
        let id = uuid::Uuid::new_v4().to_string();
        let video = format!("hls_resume_{id}");
        let audio = format!("hls_audio_resume_{id}");
        let begin = |next| Begin {
            next,
            video: None,
            audio: None,
        };
        let land = Landed {
            previous: INTENT,
            next: RECEIPT,
        };
        assert!(!db.commit_recording_change(&id, begin(INTENT)).await?);
        assert!(db.recording_journal(&id).await?.is_none());
        db.set_config(&super::key(&id), INTENT).await?;
        assert!(!db.commit_recording_change(&id, land).await?);
        assert_eq!(db.recording_journal(&id).await?.as_deref(), Some(INTENT));
        db.delete_config(&super::key(&id)).await?;

        db.insert_task(
            &id,
            "https://example.test/live",
            NAME,
            DIR,
            1,
            0,
            "",
            "",
            "",
            1,
        )
        .await?;
        assert!(
            db.initialize_recording_track(&id, "video.part", false, &video, "video")
                .await?
        );
        db.record_audio_partial(&id, "audio.part").await?;
        assert!(
            db.initialize_recording_track(&id, "audio.part", true, &audio, "audio")
                .await?
        );
        let stale_audio = Begin {
            next: INTENT,
            video: Some(("video", "refreshed")),
            audio: Some(("obsolete", "refreshed")),
        };
        assert!(!db.commit_recording_change(&id, stale_audio).await?);
        assert!(db.recording_journal(&id).await?.is_none());
        assert_eq!(db.get_config(&video).await?.as_deref(), Some("video"));
        assert_eq!(db.get_config(&audio).await?.as_deref(), Some("audio"));
        assert!(db.commit_recording_change(&id, begin(INTENT)).await?);
        assert!(!db.commit_recording_change(&id, begin("other")).await?);
        // Same operation, different serialized state: UUID alone is not a CAS.
        let stale = Landed {
            previous: RECEIPT,
            next: "other",
        };
        assert!(!db.commit_recording_change(&id, stale).await?);
        assert_eq!(db.recording_journal(&id).await?.as_deref(), Some(INTENT));
        let land = Landed {
            previous: INTENT,
            next: RECEIPT,
        };
        assert!(db.commit_recording_change(&id, land).await?);

        let retire = || Retire {
            previous: RECEIPT,
            dir: DIR,
            name: NAME,
        };
        assert!(!db.commit_recording_change(&id, retire()).await?);
        db.update_task_status(&id, 3, "").await?;
        let late = Landed {
            previous: RECEIPT,
            next: "other",
        };
        assert!(!db.commit_recording_change(&id, late).await?);
        for (previous, dir, name) in [
            (INTENT, DIR, NAME),
            (RECEIPT, "/elsewhere", NAME),
            (RECEIPT, DIR, "other.ts"),
        ] {
            let change = Retire {
                previous,
                dir,
                name,
            };
            assert!(!db.commit_recording_change(&id, change).await?);
            assert_eq!(db.recording_journal(&id).await?.as_deref(), Some(RECEIPT));
            assert_eq!(db.get_config(&video).await?.as_deref(), Some("video"));
            assert_eq!(db.get_config(&audio).await?.as_deref(), Some("audio"));
            let row = db.load_cleanup_task(&id).await?.expect("completed task");
            assert_eq!(row.http_partial_name, "video.part");
            assert_eq!(row.audio_partial_name, "audio.part");
        }

        assert!(db.commit_recording_change(&id, retire()).await?);
        assert!(!db.commit_recording_change(&id, retire()).await?);
        assert!(!db.commit_recording_change(&id, begin(INTENT)).await?);
        assert!(db.recording_journal(&id).await?.is_none());
        assert!(db.get_config(&video).await?.is_none());
        assert!(db.get_config(&audio).await?.is_none());
        let row = db.load_cleanup_task(&id).await?.expect("completed task");
        assert!(row.http_partial_name.is_empty() && row.audio_partial_name.is_empty());
        db.delete_task(&id).await?;
        Ok(())
    }

    #[tokio::test]
    async fn sqlite_recording_journal_cas() -> Result<(), DbError> {
        use futures_util::FutureExt as _;

        let dir = Directory::new().expect("create private SQLite directory");
        let db = Db::open(&dir.0).await?;
        let result = std::panic::AssertUnwindSafe(assert_journal_cas(&db))
            .catch_unwind()
            .await;
        db.close().await;
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database (set PG_TEST_URL)"]
    async fn pg_recording_journal_cas() -> Result<(), DbError> {
        with_pg(async |url| {
            let db = Db::connect(&url).await?;
            let result = assert_journal_cas(&db).await;
            db.close().await;
            result
        })
        .await
    }
}
