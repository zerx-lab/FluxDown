//! Reuse is based on the current bytes, never a name, length or cached digest.

use std::collections::HashSet;
use std::fs::{self, Metadata, ReadDir};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use reqwest::{StatusCode, header};

use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::downloader::TEMP_EXT;
use crate::file_hash::{FileHashError, HashAlgorithm, hash_file, same_file_version};

use super::{
    DownloadManager, TaskDone, TaskDonePhase, is_safe_file_name, send_task_done, task_target_path,
};

type ReuseReply = Result<Option<i64>, crate::db::DbError>;

pub(super) fn expected_sha256(checksum: &str) -> Option<&str> {
    let hex = checksum.strip_prefix("sha256=")?;
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hex)
}

/// Only HTTP GET transfers managed by the download actor receive this context.
#[derive(Debug)]
pub(crate) struct ReuseSession {
    pub(super) default_dir: String,
    pub(super) gate: Arc<Semaphore>,
    pub(super) done_tx: mpsc::Sender<TaskDone>,
    pub(super) generation: u64,
    pub(super) reservation: Option<PathBuf>,
    pub(super) checked_header: AtomicBool,
    pub(crate) record_sha256: bool,
}

impl ReuseSession {
    pub(crate) async fn try_reuse(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        digest: &str,
        size: Option<u64>,
    ) -> Result<Option<(i64, String)>, crate::db::DbError> {
        let (tx, rx) = oneshot::channel();
        let Some(mut candidate) = find(
            db,
            self.default_dir.clone(),
            task_id,
            digest,
            size,
            self.gate.clone(),
            cancel.clone(),
            tx,
        )
        .await
        else {
            return Ok(None);
        };
        candidate.reservation.clone_from(&self.reservation);
        let name = candidate.file_name.clone();
        let done = TaskDone {
            task_id: task_id.to_owned(),
            generation: self.generation,
            phase: TaskDonePhase::ReuseCandidate(Box::new(candidate)),
        };
        if !send_task_done(&self.done_tx, done).await {
            return Ok(None);
        }
        tokio::select! {
            biased;
            result = rx => match result {
                Ok(result) => Ok(result?.map(|size| (size, name))),
                Err(error) => {
                    tracing::debug!(%error, "content reuse responder closed");
                    Ok(None)
                }
            },
            () = cancel.cancelled() => Ok(None),
        }
    }

    pub(crate) async fn check_probe(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        info: &crate::downloader::FileInfo,
    ) -> Result<(), crate::downloader::DownloadError> {
        if let Some(digest) = info.sha256.as_deref()
            && !self.checked_header.swap(true, Ordering::Relaxed)
            && let Some((size, name)) = self
                .try_reuse(
                    db,
                    task_id,
                    cancel,
                    digest,
                    u64::try_from(info.total_bytes)
                        .ok()
                        .filter(|&size| size > 0),
                )
                .await?
        {
            return Err(crate::downloader::DownloadError::ReusedFile {
                size,
                name,
                after_transfer: false,
            });
        }
        Ok(())
    }

    pub(crate) async fn check_response(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        response: &reqwest::Response,
    ) -> Result<(), crate::downloader::DownloadError> {
        if !self.checked_header.load(Ordering::Relaxed)
            && let Some(digest) = response_sha256(response.status(), response.headers(), false)
            && !self.checked_header.swap(true, Ordering::Relaxed)
            && let Some((size, name)) = self
                .try_reuse(
                    db,
                    task_id,
                    cancel,
                    &digest,
                    if response.status() == StatusCode::OK {
                        response.content_length()
                    } else {
                        crate::downloader::parse_content_range_total(response.headers())
                            .and_then(|size| u64::try_from(size).ok())
                    },
                )
                .await?
        {
            return Err(crate::downloader::DownloadError::ReusedFile {
                size,
                name,
                after_transfer: false,
            });
        }
        Ok(())
    }

    pub(crate) async fn hash_staged(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<String, crate::downloader::DownloadError> {
        use crate::downloader::DownloadError;
        let permit = tokio::select! {
            () = cancel.cancelled() => return Err(DownloadError::Cancelled),
            permit = self.gate.clone().acquire_owned() => permit.map_err(|e| DownloadError::Other(e.to_string()))?,
        };
        let path = path.to_owned();
        let cancel = cancel.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            hash_file(&path, HashAlgorithm::Sha256, || cancel.is_cancelled())
        })
        .await
        .map_err(|e| DownloadError::Other(format!("staged SHA-256 worker: {e}")))?;
        match result {
            Ok(digest) => Ok(digest),
            Err(FileHashError::Cancelled) => Err(DownloadError::Cancelled),
            Err(error) => Err(DownloadError::Other(format!("hash staged file: {error}"))),
        }
    }
}

/// RFC 9530: Repr-Digest hashes the full representation; Content-Digest only
/// hashes this message, so use it exclusively for a whole, identity GET.
pub(crate) fn response_sha256(
    status: StatusCode,
    headers: &header::HeaderMap,
    head: bool,
) -> Option<String> {
    if (status != StatusCode::OK && (head || status != StatusCode::PARTIAL_CONTENT))
        || headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|value| {
                !value
                    .to_str()
                    .is_ok_and(|value| value.trim().eq_ignore_ascii_case("identity"))
            })
    {
        return None;
    }
    let repr = digest_header(headers, "repr-digest")?;
    let content =
        if !head && status == StatusCode::OK && !headers.contains_key(header::CONTENT_RANGE) {
            digest_header(headers, "content-digest")?
        } else {
            None
        };
    match (repr, content) {
        (Some(a), Some(b)) if a != b => None,
        (Some(digest), _) | (_, Some(digest)) => Some(hex::encode(digest)),
        (None, None) => None,
    }
}

// Outer None means malformed or ambiguous, not merely absent.
fn digest_header(headers: &header::HeaderMap, name: &'static str) -> Option<Option<[u8; 32]>> {
    let mut result = None;
    for value in headers.get_all(name).iter() {
        for member in value.to_str().ok()?.split(',') {
            let (key, value) = member.trim().split_once('=')?;
            if key != "sha-256" {
                continue;
            }
            if result.is_some() {
                return None;
            }
            let encoded = value
                .split(';')
                .next()?
                .strip_prefix(':')?
                .strip_suffix(':')?;
            let mut bytes = [0; 33];
            let count = base64::engine::general_purpose::STANDARD
                .decode_slice(encoded, &mut bytes)
                .ok()?;
            result = Some(bytes.get(..count)?.try_into().ok()?);
        }
    }
    Some(result)
}

/// A matching file observed by the hashing worker, pending association by the actor.
#[derive(Debug)]
pub struct ReuseCandidate {
    save_dir: String,
    file_name: String,
    digest: String,
    size: i64,
    observed: Metadata,
    reservation: Option<PathBuf>,
    reply: Mutex<Option<oneshot::Sender<ReuseReply>>>,
}

impl ReuseCandidate {
    pub(super) fn respond(&self, result: ReuseReply) {
        if let Some(reply) = self.reply.lock().unwrap_or_else(|e| e.into_inner()).take()
            && reply.send(result).is_err()
        {
            tracing::debug!("content reuse receiver closed");
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn find(
    db: &Db,
    default_dir: String,
    task_id: &str,
    digest: &str,
    size_hint: Option<u64>,
    gate: Arc<Semaphore>,
    cancel: CancellationToken,
    reply: oneshot::Sender<ReuseReply>,
) -> Option<ReuseCandidate> {
    let history = match db.reuse_candidate_paths(task_id, digest).await {
        Ok(paths) => paths,
        Err(error) => {
            tracing::warn!(%error, "could not load candidate download paths for SHA-256 reuse");
            return None;
        }
    };
    let permit = tokio::select! {
        biased;
        () = cancel.cancelled() => return None,
        permit = gate.acquire_owned() => permit.ok()?,
    };
    let digest = digest.to_owned();
    let worker_cancel = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let (save_dir, file_name, observed) =
            search(history, &default_dir, &digest, size_hint, &worker_cancel)?;
        let size = i64::try_from(observed.len()).ok()?;
        Some(ReuseCandidate {
            save_dir,
            file_name,
            digest,
            size,
            observed,
            reservation: None,
            reply: Mutex::new(Some(reply)),
        })
    });
    tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        result = worker => match result {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(%error, "SHA-256 reuse worker failed");
                None
            }
        },
    }
}

fn search(
    history: Vec<(String, String)>,
    default_dir: &str,
    digest: &str,
    size_hint: Option<u64>,
    cancel: &CancellationToken,
) -> Option<(String, String, Metadata)> {
    // Prefer recorded paths so existing tasks keep exactly the same path spelling.
    let mut checked = HashSet::new();
    for (dir, name) in history {
        if cancel.is_cancelled() {
            return None;
        }
        if !eligible_name(&name) {
            continue;
        }
        let path = Path::new(&dir).join(&name);
        if !checked.contains(&path)
            && let Some(observed) = check_file(&path, digest, size_hint, cancel)
        {
            return Some((dir, name, observed));
        }
        checked.insert(path);
    }
    if default_dir.is_empty() {
        return None;
    }
    let mut dirs = vec![read_dir(Path::new(default_dir))?];
    while let Some(dir) = dirs.last_mut() {
        if cancel.is_cancelled() {
            return None;
        }
        let Some(entry) = dir.next() else {
            dirs.pop();
            continue;
        };
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::debug!(%error, "could not read download directory entry for SHA-256 reuse");
                continue;
            }
        };
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                tracing::debug!(%error, "could not inspect download directory entry for SHA-256 reuse");
                continue;
            }
        };
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !eligible_name(name) {
            continue;
        }
        if file_type.is_dir() {
            if let Some(children) = read_dir(&path) {
                dirs.push(children);
            }
        } else if file_type.is_file()
            && !checked.contains(&path)
            && !name.ends_with(".audio.m4a")
            && let Some(dir) = path.parent().and_then(Path::to_str)
            && let Some(observed) = check_file(&path, digest, size_hint, cancel)
        {
            return Some((dir.to_owned(), name.to_owned(), observed));
        }
    }
    None
}

fn eligible_name(name: &str) -> bool {
    is_safe_file_name(name)
        && !name.starts_with(".bt_stage_")
        && !name.starts_with(".fluxdown-restart-")
        && !name.ends_with(TEMP_EXT)
        && !name.ends_with(".mp4.tmp")
        && !name.ends_with(".part")
        && !name.ends_with(".fdmoving")
}

fn read_dir(path: &Path) -> Option<ReadDir> {
    match fs::read_dir(path) {
        Ok(entries) => Some(entries),
        Err(error) => {
            tracing::debug!(%error, "could not read download directory for SHA-256 reuse");
            None
        }
    }
}

fn check_file(
    path: &Path,
    digest: &str,
    size_hint: Option<u64>,
    cancel: &CancellationToken,
) -> Option<Metadata> {
    let before = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && size_hint.is_none_or(|size| size == meta.len()) => meta,
        Ok(_) => return None,
        Err(error) => {
            tracing::trace!(%error, "could not inspect candidate for SHA-256 reuse");
            return None;
        }
    };
    match hash_file(path, HashAlgorithm::Sha256, || cancel.is_cancelled()) {
        Ok(actual) if actual == digest => Some(before),
        Ok(_)
        | Err(FileHashError::Cancelled | FileHashError::NotEligible | FileHashError::Stale) => None,
        Err(error) => {
            tracing::debug!(%error, "could not read candidate for SHA-256 reuse");
            None
        }
    }
}

impl DownloadManager {
    pub(super) async fn commit_content_reuse(
        &self,
        task_id: &str,
        generation: u64,
        candidate: &ReuseCandidate,
    ) -> Result<Option<i64>, crate::db::DbError> {
        let Some(active) = self.active_tasks.get(task_id) else {
            return Ok(None);
        };
        if active.generation != generation || active.token.is_cancelled() {
            return Ok(None);
        }
        let Some(path) = task_target_path(&candidate.save_dir, &candidate.file_name) else {
            return Ok(None);
        };
        let _gate = self.db.lock_reuse_publication().await;
        let reserved = super::reserved_snapshot(&self.reserved_temp_paths);
        for temp in reserved {
            if candidate.reservation.as_ref() == Some(&temp) {
                continue;
            }
            let Some(name) = temp
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(TEMP_EXT))
            else {
                continue;
            };
            if paths_overlap(&temp.with_file_name(name), &path).await {
                return Ok(None);
            }
        }
        // Do not attach to a source an in-flight edit has already planned to move.
        let edited = self.edit_jobs.running_ids();
        #[cfg(feature = "bt")]
        let edited = {
            let mut ids = edited;
            ids.extend(self.bt_moves.running_ids());
            ids
        };
        for task in self.db.load_tasks_by_ids(&edited).await? {
            if let Some(other) = task_target_path(&task.save_dir, &task.file_name)
                && paths_overlap(&other, &path).await
            {
                return Ok(None);
            }
            for name in self.db.load_task_artifacts(&task.task_id).await? {
                if let Some(other) = task_target_path(&task.save_dir, &name)
                    && paths_overlap(&other, &path).await
                {
                    return Ok(None);
                }
            }
        }
        if !tokio::fs::symlink_metadata(&path)
            .await
            .is_ok_and(|now| same_file_version(&candidate.observed, &now))
        {
            return Ok(None);
        }
        let linked = self
            .db
            .complete_reused_file(
                task_id,
                &candidate.save_dir,
                &candidate.file_name,
                candidate.size,
                &candidate.digest,
            )
            .await?;
        Ok(linked.then_some(candidate.size))
    }
}

/// `root` can be the containing directory of a reused file (e.g. a BT artifact).
async fn paths_overlap(root: &Path, file: &Path) -> bool {
    if root == file || file.starts_with(root) {
        return true;
    }
    let Ok(root) = tokio::fs::canonicalize(root).await else {
        return false;
    };
    tokio::fs::canonicalize(file)
        .await
        .is_ok_and(|file| file.starts_with(root))
}

/// Fail closed for destructive operations. Compare on the actual file system
/// so a linked path cannot be removed through another spelling or its parent.
pub(crate) async fn is_linked_path(db: &Db, path: &Path, exclude: &[String]) -> bool {
    let links = match db.reused_file_paths().await {
        Ok(links) => links,
        Err(error) => {
            tracing::warn!(%error, "could not check for references to an existing download");
            return true;
        }
    };
    linked_path_in(&links, path, exclude).await
}

pub(super) async fn linked_path_in(
    links: &[(String, String, String)],
    path: &Path,
    exclude: &[String],
) -> bool {
    for (id, dir, name) in links {
        if !exclude.contains(id)
            && let Some(link) = task_target_path(dir, name)
            && paths_overlap(path, &link).await
        {
            return true;
        }
    }
    false
}

pub(super) async fn task_has_linked_artifacts(db: &Db, task: &crate::model::TaskInfo) -> bool {
    let names = match db.load_task_artifacts(&task.task_id).await {
        Ok(names) => names,
        Err(error) => {
            tracing::warn!(%error, "could not check task artifact references");
            return true;
        }
    };
    for name in names {
        if let Some(path) = task_target_path(&task.save_dir, &name)
            && is_linked_path(db, &path, &[]).await
        {
            return true;
        }
    }
    false
}

pub(crate) async fn remove_unlinked_file(db: &Db, path: &Path) -> std::io::Result<()> {
    let _gate = db.lock_reuse_publication().await;
    if is_linked_path(db, path, &[]).await {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "file is used by a completed download",
        ));
    }
    tokio::fs::remove_file(path).await
}

#[cfg(test)]
mod tests {
    use super::response_sha256;
    use reqwest::{
        StatusCode,
        header::{self, HeaderMap, HeaderValue},
    };

    #[test]
    fn never_uses_range_content_or_encoded_digest_as_the_file_hash() {
        let value =
            HeaderValue::from_static("sha-256=:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=:");
        let mut headers = HeaderMap::new();
        headers.insert("content-digest", value.clone());
        assert_eq!(
            response_sha256(StatusCode::PARTIAL_CONTENT, &headers, false),
            None
        );
        assert_eq!(response_sha256(StatusCode::OK, &headers, true), None);
        assert_eq!(
            response_sha256(StatusCode::OK, &headers, false),
            Some("0".repeat(64))
        );
        headers.insert("repr-digest", value.clone());
        assert_eq!(
            response_sha256(StatusCode::PARTIAL_CONTENT, &headers, false),
            Some("0".repeat(64))
        );
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert_eq!(response_sha256(StatusCode::OK, &headers, false), None);
        headers.remove(header::CONTENT_ENCODING);
        headers.append("repr-digest", value);
        assert_eq!(response_sha256(StatusCode::OK, &headers, false), None);
    }
}
