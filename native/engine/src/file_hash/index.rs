//! Completion-bound content index. A blank digest is a durable pending job;
//! finishing rows still belong to completion writers and cannot be consumed.

use crate::{
    db::{Db, DbError},
    download_manager::{content_reuse::safe_index_candidate, task_target_path},
    file_hash::{FileHashError, HashAlgorithm, VerifiedFile, hash_spec, output_version},
    task_edit::TaskProperties,
};
use futures_util::TryStreamExt;
use sqlx::{Any, Transaction};
use std::path::{Path, PathBuf};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;

const MAX_AUTO_BYTES: u64 = 1 << 30;

pub(super) fn strong_digest(spec: &str) -> Option<String> {
    let (name, hex) = spec.split_once('=')?;
    let algorithm = HashAlgorithm::parse(name)?;
    if !matches!(algorithm, HashAlgorithm::Sha256 | HashAlgorithm::Sha512)
        || hex.len() != algorithm.hex_len()
        || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let mut spec = hash_spec(algorithm, hex);
    spec.make_ascii_lowercase();
    Some(spec)
}

macro_rules! eligible {
    () => {
        "t.status=3 AND t.completed_at<>'' AND t.file_missing=0 AND t.is_directory=0
         AND NOT EXISTS (SELECT 1 FROM task_artifacts a
                         WHERE a.task_id=t.id AND a.file_name<>t.file_name)"
    };
}

macro_rules! current_output {
    () => {
        concat!(
            eligible!(),
            " AND h.finishing=0 AND t.completed_at=h.completed_at AND t.save_dir=h.save_dir
              AND t.file_name=h.file_name AND h.output_version<>''"
        )
    };
}

macro_rules! public_candidates {
    () => {
        concat!(
            "SELECT h.task_id,h.file_name,h.output_version,h.size_bytes,t.url,t.edit_properties
             FROM file_hash_index h JOIN tasks t ON t.id=h.task_id
             WHERE h.save_dir=$1 AND h.digest<>'' AND t.cookies=''
               AND t.request_method='' AND t.resolver_item='' AND t.resolver_plugin_id='' AND t.origin_url=''
               AND t.extra_headers IN ('','{}','[]') AND t.offline_delivery=''
               AND NOT EXISTS (SELECT 1 FROM subscription_tasks s
                               WHERE s.task_id=t.id AND s.credential_ref<>'') AND ",
            current_output!()
        )
    };
}

#[derive(sqlx::FromRow)]
struct Candidate {
    task_id: String,
    file_name: String,
    output_version: String,
    size_bytes: i64,
    url: String,
    edit_properties: String,
}

impl Candidate {
    fn is_public(&self) -> bool {
        // Query strings can carry opaque access tokens even on otherwise public URLs.
        url::Url::parse(&self.url).is_ok_and(|url| {
            url.username().is_empty() && url.password().is_none() && url.query().is_none()
        }) && serde_json::from_str::<TaskProperties>(&self.edit_properties)
            .is_ok_and(|props| props.auth_ref.is_empty() && props.credential_ref.is_empty())
    }
}

#[derive(sqlx::FromRow)]
struct Pending {
    task_id: String,
    completed_at: String,
    save_dir: String,
    file_name: String,
    output_version: String,
    size_bytes: i64,
    current_task: i32,
}

impl Pending {
    fn compute(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<(String, VerifiedFile), FileHashError> {
        let file = VerifiedFile::capture(path)?;
        let (version, len) = file.output_version()?;
        if len > MAX_AUTO_BYTES
            || version != self.output_version
            || i64::try_from(len) != Ok(self.size_bytes)
        {
            return Err(FileHashError::Stale);
        }
        let hex = file.output_sha256(|| cancel.is_cancelled())?;
        file.recheck(path)?;
        Ok((hash_spec(HashAlgorithm::Sha256, &hex), file))
    }
}

impl Db {
    /// Called in the transaction completing the task or recording a locally verified
    /// digest. A network hint or an unbound legacy `tasks.file_hash` is not proof.
    /// Wake the single worker only after committing a `true` result.
    pub(crate) async fn register_file_hash(
        &self,
        tx: &mut Transaction<'_, Any>,
        id: &str,
        completed_at: &str,
        (save_dir, file_name): (&str, &str),
        version: &(String, u64),
        verified_digest: Option<&str>,
    ) -> Result<bool, DbError> {
        let digest = verified_digest.and_then(strong_digest).unwrap_or_default();
        if version.0.is_empty()
            || (digest.is_empty() && version.1 > MAX_AUTO_BYTES)
            || task_target_path(save_dir, file_name).is_none()
        {
            return Ok(false);
        }
        let size = i64::try_from(version.1)
            .map_err(|_| DbError::InvalidConfig("output size exceeds database range".into()))?;
        let pending: Option<i32> = sqlx::query_scalar(concat!(
            "INSERT INTO file_hash_index
                (task_id,completed_at,save_dir,file_name,output_version,size_bytes,digest)
             SELECT $1,$2,$3,$4,$5,$6,$7 FROM tasks t
             WHERE t.id=$1 AND t.completed_at=$2 AND t.save_dir=$3 AND t.file_name=$4 AND ",
            eligible!(),
            " ON CONFLICT(task_id) DO UPDATE SET
               completed_at=excluded.completed_at, save_dir=excluded.save_dir,
               file_name=excluded.file_name, output_version=excluded.output_version,
               size_bytes=excluded.size_bytes, finishing=0,
               digest=CASE WHEN excluded.digest='' AND file_hash_index.output_version=excluded.output_version
                                AND file_hash_index.size_bytes=excluded.size_bytes
                           THEN file_hash_index.digest ELSE excluded.digest END
             WHERE file_hash_index.completed_at<>excluded.completed_at
                OR file_hash_index.save_dir<>excluded.save_dir
                OR file_hash_index.file_name<>excluded.file_name
                OR file_hash_index.output_version<>excluded.output_version
                OR file_hash_index.size_bytes<>excluded.size_bytes
                OR file_hash_index.finishing<>0
                OR (file_hash_index.digest='' AND excluded.digest<>'')
             RETURNING CASE WHEN digest='' THEN 1 ELSE 0 END"
        ))
        .bind(id)
        .bind(completed_at)
        .bind(save_dir)
        .bind(file_name)
        .bind(&version.0)
        .bind(size)
        .bind(&digest)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(pending == Some(1))
    }

    /// Narrow ordinary reuse to completed tasks without trusting legacy file_hash values.
    /// The publisher must still check the version and safety under its publication lock.
    pub(crate) async fn indexed_paths(&self, digest: &str) -> Result<Vec<PathBuf>, DbError> {
        let mut rows = sqlx::query_as::<_, (String, String)>(concat!(
            "SELECT DISTINCT h.save_dir,h.file_name FROM file_hash_index h JOIN tasks t ON t.id=h.task_id
             WHERE h.digest=$1 AND h.digest<>'' AND ",
            current_output!(),
            " ORDER BY h.save_dir,h.file_name"
        ))
        .bind(digest)
        .fetch(self.pool());
        let mut paths = Vec::new();
        while let Some((dir, name)) = rows.try_next().await? {
            if let Some(path) = task_target_path(&dir, &name) {
                paths.push(path);
            }
        }
        Ok(paths)
    }

    pub(crate) async fn indexed_version(
        &self,
        path: &Path,
        digest: &str,
    ) -> Result<Option<(String, u64)>, DbError> {
        // Compare paths as paths: save_dir may include a trailing separator
        // and the stored file_name can include a relative subdirectory.
        let mut rows = sqlx::query_as::<_, (String, String, String, i64)>(concat!(
            "SELECT h.save_dir,h.file_name,h.output_version,h.size_bytes FROM file_hash_index h
             JOIN tasks t ON t.id=h.task_id WHERE h.digest=$1 AND h.digest<>'' AND ",
            current_output!(),
            " ORDER BY h.completed_at DESC,h.task_id"
        ))
        .bind(digest)
        .fetch(self.pool());
        while let Some((dir, name, version, size)) = rows.try_next().await? {
            if task_target_path(&dir, &name).as_deref() == Some(path)
                && let Ok(size) = u64::try_from(size)
            {
                return Ok(Some((version, size)));
            }
        }
        Ok(None)
    }

    /// Only an indexed digest of this very completion and pinned file can
    /// satisfy an automatic hash job queued behind the background worker.
    pub(crate) async fn indexed_digest(
        &self,
        id: &str,
        version: &(String, u64),
    ) -> Result<Option<String>, DbError> {
        let Ok(size) = i64::try_from(version.1) else {
            return Ok(None);
        };
        let digest: Option<String> = sqlx::query_scalar(concat!(
            "SELECT h.digest FROM file_hash_index h JOIN tasks t ON t.id=h.task_id
             WHERE h.task_id=$1 AND h.output_version=$2 AND h.size_bytes=$3 AND h.digest<>'' AND ",
            current_output!()
        ))
        .bind(id)
        .bind(&version.0)
        .bind(size)
        .fetch_optional(self.pool())
        .await?;
        Ok(digest.as_deref().and_then(strong_digest))
    }

    pub(crate) async fn has_public_hashes(&self, save_dir: &str) -> Result<bool, DbError> {
        let mut candidates = sqlx::query_as::<_, Candidate>(public_candidates!())
            .bind(save_dir)
            .fetch(self.pool());
        while let Some(candidate) = candidates.try_next().await? {
            if candidate.is_public() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Hold the reuse publication lock from this check through receipt publication.
    /// Only inspect file identity; never re-read content or trust a naked old digest.
    pub(crate) async fn find_public_hash(
        &self,
        digest: &str,
        save_dir: &str,
    ) -> Result<Option<String>, DbError> {
        let Some(digest) = strong_digest(digest) else {
            return Ok(None);
        };
        // Drop the SQL connection before the safety check needs it again.
        let candidates = sqlx::query_as::<_, Candidate>(concat!(
            public_candidates!(),
            " AND h.digest=$2 ORDER BY h.task_id"
        ))
        .bind(save_dir)
        .bind(digest)
        .fetch_all(self.pool())
        .await?;
        for candidate in candidates {
            if !candidate.is_public() {
                continue;
            }
            let Some(path) = task_target_path(save_dir, &candidate.file_name) else {
                continue;
            };
            if !safe_index_candidate(self, &path).await {
                continue;
            }
            let snapshot = tokio::task::spawn_blocking(move || output_version(&path))
                .await
                .map_err(std::io::Error::other)?;
            if let Ok((version, size)) = snapshot
                && version == candidate.output_version
                && i64::try_from(size) == Ok(candidate.size_bytes)
            {
                return Ok(Some(candidate.task_id));
            }
        }
        Ok(None)
    }

    /// Consume at most one job. The permit follows the blocking read even if the
    /// async worker is cancelled. No SQL transaction or publication lock spans it.
    pub(crate) async fn process_file_hash(
        &self,
        permit: OwnedSemaphorePermit,
        cancel: &CancellationToken,
    ) -> Result<bool, DbError> {
        if cancel.is_cancelled() {
            return Ok(false);
        }
        let Some(job) =
            sqlx::query_as::<_, Pending>(concat!(
            "SELECT h.task_id,h.completed_at,h.save_dir,h.file_name,h.output_version,h.size_bytes,
                    CASE WHEN ", current_output!(), " THEN 1 ELSE 0 END AS current_task
             FROM file_hash_index h LEFT JOIN tasks t ON t.id=h.task_id
             WHERE h.digest='' AND h.finishing=0 ORDER BY h.task_id LIMIT 1"
        ))
            .fetch_optional(self.pool())
            .await?
        else {
            return Ok(false);
        };
        let Some(path) = task_target_path(&job.save_dir, &job.file_name).filter(|_| {
            job.current_task != 0 && (0..=MAX_AUTO_BYTES as i64).contains(&job.size_bytes)
        }) else {
            return self.discard_pending(&job).await;
        };
        #[cfg(feature = "plugins")]
        tokio::select! {
            () = cancel.cancelled() => return Ok(false),
            () = self.completion_hook_outputs.wait_for(&path) => {}
        }
        let token = cancel.clone();
        let (job, path, result, _permit) = tokio::task::spawn_blocking(move || {
            let result = job.compute(&path, &token);
            (job, path, result, permit)
        })
        .await
        .map_err(std::io::Error::other)?;
        if cancel.is_cancelled() {
            return Ok(false);
        }
        let (digest, verified) = match result {
            Ok(result) => result,
            Err(FileHashError::NotEligible | FileHashError::Stale) => {
                return self.discard_pending(&job).await;
            }
            Err(error) => {
                tracing::warn!(task = %job.task_id, reason = ?std::mem::discriminant(&error), "file hash unavailable");
                return self.discard_pending(&job).await;
            }
        };
        // This is a version-bound hint, not a file operation. Readers recheck
        // under the publication lock before adopting; never block user edits.
        if self.is_bt_move_path(&path).await {
            return self.discard_pending(&job).await;
        }
        let verified = tokio::task::spawn_blocking(move || {
            verified.recheck(&path)?;
            Ok::<_, FileHashError>(verified)
        })
        .await
        .map_err(std::io::Error::other)?;
        let Ok(_pinned) = verified else {
            return self.discard_pending(&job).await;
        };
        if cancel.is_cancelled() {
            return Ok(false);
        }
        let result = sqlx::query(concat!(
            "UPDATE file_hash_index AS h SET digest=$1
             WHERE h.task_id=$2 AND h.completed_at=$3 AND h.save_dir=$4 AND h.file_name=$5
               AND h.output_version=$6 AND h.size_bytes=$7 AND h.digest=''
               AND EXISTS (SELECT 1 FROM tasks t WHERE t.id=h.task_id AND ",
            current_output!(),
            ")"
        ))
        .bind(digest)
        .bind(&job.task_id)
        .bind(&job.completed_at)
        .bind(&job.save_dir)
        .bind(&job.file_name)
        .bind(&job.output_version)
        .bind(job.size_bytes)
        .execute(self.pool())
        .await?;
        if result.rows_affected() == 0 {
            return self.discard_pending(&job).await;
        }
        Ok(true)
    }

    async fn discard_pending(&self, job: &Pending) -> Result<bool, DbError> {
        sqlx::query(
            "DELETE FROM file_hash_index WHERE task_id=$1 AND completed_at=$2 AND finishing=0
               AND save_dir=$3 AND file_name=$4 AND output_version=$5 AND size_bytes=$6 AND digest=''",
        )
        .bind(&job.task_id)
        .bind(&job.completed_at)
        .bind(&job.save_dir)
        .bind(&job.file_name)
        .bind(&job.output_version)
        .bind(job.size_bytes)
        .execute(self.pool())
        .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
