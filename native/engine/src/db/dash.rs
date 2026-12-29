//! DASH 双轨的续传检查点与产物。

use super::Db;
use crate::error::DbError;
use crate::model::FileClearState;
use sqlx::Any;
use std::path::Path;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct DashRawVideo {
    pub(crate) bytes: i64,
    pub(crate) last_modified: String,
    version: crate::file_hash::PersistentFileVersion,
}

#[derive(Debug)]
pub(crate) enum DashPairVideoCheckpoint {
    Legacy,
    Unverified(i64),
    Raw(DashRawVideo),
    Finalized,
}

impl DashRawVideo {
    pub(crate) fn encode(&self) -> Result<String, DbError> {
        let value = serde_json::to_string(self)
            .map_err(|error| DbError::InvalidConfig(error.to_string()))?;
        Ok(format!("{}{value}", Db::DASH_PAIR_VIDEO_PREFIX))
    }

    pub(crate) async fn relocated(mut self, source: &Path, target: &Path) -> Result<Self, DbError> {
        if crate::file_hash::PersistentFileVersion::capture(source)
            .await?
            .as_ref()
            != Some(&self.version)
            || crate::path_guard::regular_file_bytes(target).await? != Some(self.bytes)
        {
            return Err(std::io::Error::other("DASH video changed during relocation").into());
        }
        self.version = crate::file_hash::PersistentFileVersion::capture(target)
            .await?
            .ok_or_else(|| std::io::Error::other("relocated DASH video missing"))?;
        Ok(self)
    }

    pub(crate) async fn matches_file(&self, path: &Path) -> std::io::Result<bool> {
        let current = crate::file_hash::PersistentFileVersion::capture(path).await?;
        Ok(current.as_ref() == Some(&self.version))
    }

    pub(crate) async fn renamed(&self, target: &Path) -> Result<Self, DbError> {
        let version = crate::file_hash::PersistentFileVersion::capture(target)
            .await?
            .filter(|version| self.version.same_after_rename(version))
            .ok_or_else(|| std::io::Error::other("DASH video changed during rename"))?;
        Ok(Self {
            bytes: self.bytes,
            last_modified: self.last_modified.clone(),
            version,
        })
    }
}

impl DashPairVideoCheckpoint {
    fn raw_bytes(&self) -> Option<i64> {
        match self {
            Self::Unverified(bytes) => Some(*bytes),
            Self::Raw(video) => Some(video.bytes),
            _ => None,
        }
    }

    pub(crate) async fn validated(self, path: &Path) -> Result<Option<DashRawVideo>, DbError> {
        let Self::Raw(video) = self else {
            return Ok(None);
        };
        Ok(video.matches_file(path).await?.then_some(video))
    }
}

impl Db {
    pub(crate) async fn record_dash_failure(
        &self,
        id: &str,
        error_message: &str,
        failed_audio: bool,
    ) -> Result<(), DbError> {
        self.write_task_status(id, 4, error_message, Some(failed_audio), false)
            .await
            .map(drop)
    }

    pub(crate) async fn record_audio_partial(&self, task: &str, name: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET audio_partial_name = $1, audio_partial_version = '' WHERE id = $2",
        )
        .bind(name)
        .bind(task)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn checkpoint_audio_partial(
        &self,
        task: &str,
        path: &Path,
    ) -> Result<(), DbError> {
        let version = crate::file_hash::PersistentFileVersion::capture(path).await?;
        let encoded = version
            .map(|v| serde_json::to_string(&v))
            .transpose()
            .map_err(|e| DbError::InvalidConfig(e.to_string()))?
            .unwrap_or_default();
        sqlx::query(
            "UPDATE tasks SET audio_partial_version = $1 WHERE id = $2 AND audio_partial_name = $3",
        )
        .bind(encoded)
        .bind(task)
        .bind(crate::path_guard::file_name(path)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn verified_audio_partial(
        &self,
        task: &str,
        path: &Path,
    ) -> Result<Option<crate::file_hash::PersistentFileVersion>, DbError> {
        let raw: Option<String> = sqlx::query_scalar("SELECT audio_partial_version FROM tasks WHERE id = $1 AND audio_partial_name = $2 AND audio_partial_version <> ''")
            .bind(task).bind(crate::path_guard::file_name(path)?).fetch_optional(&self.pool).await?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let expected = serde_json::from_str::<crate::file_hash::PersistentFileVersion>(&raw)
            .map_err(|e| DbError::InvalidConfig(e.to_string()))?;
        Ok(crate::file_hash::PersistentFileVersion::capture(path)
            .await?
            .filter(|v| v == &expected))
    }

    /// Retire the audio layout and its ownership before any video rows are saved.
    pub(crate) async fn discard_dash_audio_checkpoint(&self, task: &str) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(task)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE tasks SET audio_partial_name = '', downloaded_bytes = 0,
                 http_single_resume_bytes = 0, src_cdn_bytes = 0, src_proxy_bytes = 0,
                 src_nic_bytes = 0, src_peer_bytes = 0 WHERE id = $1",
        )
        .bind(task)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn record_audio_output(&self, task: &str, name: &str) -> Result<(), DbError> {
        let result = sqlx::query(
            "UPDATE tasks SET audio_partial_name = '', audio_output_name = $1 WHERE id = $2",
        )
        .bind(name)
        .bind(task)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(sqlx::Error::RowNotFound.into());
        }
        Ok(())
    }

    pub(crate) async fn audio_partial_name(&self, task: &str) -> Result<String, DbError> {
        Ok(
            sqlx::query_scalar("SELECT audio_partial_name FROM tasks WHERE id = $1")
                .bind(task)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub(crate) async fn audio_output_name(&self, task: &str) -> Result<String, DbError> {
        Ok(
            sqlx::query_scalar("SELECT audio_output_name FROM tasks WHERE id = $1")
                .bind(task)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// 持久化音频轨 URL（离散音视频轨对下载）。空串 = 普通单 URL 任务。
    /// 与 `file_name`/`url` 独立，仅轨对任务写入，供重启恢复时重建轨对下载。
    pub async fn save_audio_url(&self, id: &str, audio_url: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET audio_url = $1 WHERE id = $2")
            .bind(audio_url)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 读取音频轨 URL。`None`/空串 = 非轨对任务。
    pub async fn load_audio_url(&self, id: &str) -> Result<Option<String>, DbError> {
        let value: Option<String> = sqlx::query_scalar("SELECT audio_url FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(value.filter(|v| !v.is_empty()))
    }

    pub(crate) async fn record_dash_pair_video_output(
        &self,
        id: &str,
        path: &Path,
        bytes: i64,
        last_modified: &str,
    ) -> Result<(), DbError> {
        let name = crate::path_guard::file_name(path)?;
        let version = crate::file_hash::PersistentFileVersion::capture(path)
            .await?
            .filter(|version| u64::try_from(bytes).ok() == Some(version.len()))
            .ok_or_else(|| {
                std::io::Error::other("published DASH video changed before checkpoint")
            })?;
        let video = DashRawVideo {
            bytes,
            last_modified: last_modified.to_owned(),
            version,
        };
        self.record_dash_video_output(id, name, &video.encode()?)
            .await
    }

    /// Direct pairs use the same task-scoped key as MPD checkpoints, but do not
    /// have a segment-list fingerprint. Both publish the name and checkpoint
    /// in one transaction under the reuse publication lock.
    pub(crate) async fn record_dash_video_output(
        &self,
        id: &str,
        name: &str,
        checkpoint: &str,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query("UPDATE tasks SET file_name = $1 WHERE id = $2")
            .bind(name)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() == 0 {
            return Err(sqlx::Error::RowNotFound.into());
        }
        Self::write_dash_video_checkpoint(&mut tx, id, checkpoint).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn relocate_dash_video_checkpoint(
        tx: &mut sqlx::Transaction<'_, Any>,
        id: &str,
        video: &DashRawVideo,
    ) -> Result<(), DbError> {
        Self::write_dash_video_checkpoint(tx, id, &video.encode()?).await
    }

    async fn write_dash_video_checkpoint(
        tx: &mut sqlx::Transaction<'_, Any>,
        id: &str,
        checkpoint: &str,
    ) -> Result<(), DbError> {
        // The caller commits this alongside the task's destination.
        sqlx::query(
            "INSERT INTO config (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(format!("hls_resume_{id}"))
        .bind(checkpoint)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub(crate) async fn dash_pair_video_bytes(&self, id: &str) -> Result<Option<i64>, DbError> {
        Ok(self.dash_pair_video_checkpoint(id).await?.raw_bytes())
    }

    pub(crate) async fn dash_pair_video_checkpoint(
        &self,
        id: &str,
    ) -> Result<DashPairVideoCheckpoint, DbError> {
        let checkpoint = self.get_config(&format!("hls_resume_{id}")).await?;
        Ok(match checkpoint.as_deref() {
            None => DashPairVideoCheckpoint::Legacy,
            Some(value) => value
                .strip_prefix(Self::DASH_PAIR_VIDEO_PREFIX)
                .and_then(|raw| {
                    serde_json::from_str(raw)
                        .map(DashPairVideoCheckpoint::Raw)
                        .ok()
                        .or_else(|| raw.parse().ok().map(DashPairVideoCheckpoint::Unverified))
                })
                .unwrap_or(DashPairVideoCheckpoint::Finalized),
        })
    }

    /// Publish a remuxed DASH track and retire the original segment checkpoint atomically.
    pub(crate) async fn record_dash_final_output(
        &self,
        id: &str,
        name: &str,
        bytes: i64,
        checkpoint: &str,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE tasks SET file_name = $1, total_bytes = $2, file_hash = '' WHERE id = $3",
        )
        .bind(name)
        .bind(bytes)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(sqlx::Error::RowNotFound.into());
        }
        sqlx::query(
            "INSERT INTO config (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(checkpoint)
        .bind(Self::DASH_FINALIZED_CHECKPOINT)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn unfinished_dash_paths(&self) -> Result<Vec<(String, String)>, DbError> {
        // MPD checkpoints encode the video component first, as `dash1;v=...`.
        // An older direct pair could only register an audio partial or output
        // after publishing its video. A requested name alone is not ownership.
        Ok(sqlx::query_as(
            "WITH unfinished AS (
                SELECT t.save_dir, t.file_name, t.audio_url, t.audio_partial_name,
                       t.audio_output_name, c.value AS checkpoint
                FROM tasks t LEFT JOIN config c ON c.key = 'hls_resume_' || t.id
                WHERE t.status <> 3 AND t.file_missing NOT IN (2, 4)
                  AND (t.audio_url <> '' OR c.value LIKE 'dash1;%')
            )
            SELECT save_dir, file_name FROM unfinished
            WHERE checkpoint LIKE 'dash1;v=done:%'
               OR (audio_url <> '' AND (audio_partial_name <> '' OR audio_output_name <> ''))
            UNION ALL
            SELECT save_dir, audio_output_name FROM unfinished
            WHERE audio_output_name <> ''",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// The failed direct pair can resume from its independently published video.
    pub async fn offline_audio_renewal_base(&self, id: &str) -> Result<Option<i64>, DbError> {
        let Some(task) = self.load_cleanup_task(id).await? else {
            return Ok(None);
        };
        if task.status != 4
            || task.file_clear_state != FileClearState::None
            || task.unowned_path
            || !task.audio_output_name.is_empty()
            || !self.is_task_unattended(id).await?
        {
            return Ok(None);
        }
        let name = Path::new(&task.file_name);
        if name.file_name() != Some(name.as_os_str()) {
            return Ok(None);
        }
        self.validated_pair_video_bytes(id, &Path::new(&task.save_dir).join(name))
            .await
    }

    pub(crate) async fn offline_audio_cleanup(&self, id: &str) -> Result<String, DbError> {
        Ok(
            sqlx::query_scalar("SELECT offline_audio_cleanup FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub(crate) async fn finish_offline_audio_cleanup(
        &self,
        id: &str,
        intent: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET offline_audio_cleanup = '' WHERE id = $1 AND offline_audio_cleanup = $2")
            .bind(id)
            .bind(intent)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
