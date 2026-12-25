//! Reuse is based on the current bytes, never a name, length or cached digest.

use crate::file_hash::discard_staged_file;
use crate::path_guard::paths_overlap;
use crate::publication::is_linked_path;
use std::collections::HashSet;
use std::fs::{self, ReadDir};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub(crate) use crate::content_reuse::{
    ReuseBackend, ReuseFuture, ReuseReply, ReusedOutput, StagedReuse,
};
use crate::db::Db;
use crate::db::EDIT_JOURNAL_PREFIX;
use crate::error::DownloadError;
use crate::file_exists::ExistsDecision;
use crate::file_hash::{FileHashError, HashAlgorithm, VerifiedFile, hash_verified_file};
use crate::path_guard::TEMP_EXT;
use crate::task_edit::storage::MovePlan;

use super::{DownloadManager, TaskDone, TaskDonePhase, send_task_done};
use crate::path_guard::{is_safe_file_name, task_target_path};

const BT_STAGING_PREFIX: &str = ".bt_stage_";

pub(super) fn expected_sha256(checksum: &str) -> Option<&str> {
    let (algorithm, hex) = crate::downloader::parse_checksum_spec(checksum).ok()?;
    (algorithm == HashAlgorithm::Sha256).then_some(hex)
}

enum ReuseQuery<'a> {
    Expected { digest: &'a str, size: Option<u64> },
    Staged { path: &'a Path, size: u64 },
}

/// Finds a match and lets the download actor commit it.
#[derive(Debug)]
pub(super) struct ActorReuse {
    pub(super) default_dir: String,
    pub(super) gate: Arc<Semaphore>,
    pub(super) done_tx: mpsc::Sender<TaskDone>,
    pub(super) generation: u64,
    pub(super) reservation: Option<PathBuf>,
}

impl ActorReuse {
    async fn publish_expected(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        digest: &str,
        size: Option<u64>,
    ) -> ReuseReply {
        let (tx, rx) = oneshot::channel();
        match find(
            db,
            (&self.default_dir, &self.gate),
            task_id,
            ReuseQuery::Expected { digest, size },
            cancel,
            tx,
        )
        .await
        {
            Some(Ok(ReuseSearch {
                candidate: Some(candidate),
                ..
            })) => self.publish_candidate(task_id, candidate, rx).await,
            _ => Ok(None),
        }
    }

    async fn publish_staged(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        path: &Path,
        size: u64,
        checksum: Option<(&str, &VerifiedFile)>,
    ) -> Result<StagedReuse, DownloadError> {
        let (tx, rx) = oneshot::channel();
        let Some(found) = find(
            db,
            (&self.default_dir, &self.gate),
            task_id,
            ReuseQuery::Staged { path, size },
            cancel,
            tx,
        )
        .await
        else {
            return Ok((None, None));
        };
        let ReuseSearch { candidate, stage } =
            found.map_err(|error| DownloadError::Other(format!("staged SHA-256: {error}")))?;
        // 校验和读过的与这次读到的不是同一版本：不复用。改名前还会按校验和核对一遍内容。
        if let (Some((_, checksum_version)), Some((_, version))) = (checksum, &stage)
            && !checksum_version.same_version(version)?
        {
            return Ok((None, None));
        }
        let reused = if let Some(mut candidate) = candidate {
            candidate.verified_checksum = checksum.map(|(spec, _)| spec.to_owned());
            self.publish_candidate(task_id, candidate, rx).await?
        } else {
            None
        };
        if reused.is_some() {
            if let Some((_, claimed)) = stage {
                discard_staged_file(task_id, path, claimed).await;
            }
            return Ok((reused, None));
        }
        Ok((reused, stage))
    }

    async fn publish_candidate(
        &self,
        task_id: &str,
        mut candidate: ReuseCandidate,
        rx: oneshot::Receiver<ReuseReply>,
    ) -> ReuseReply {
        candidate.reservation.clone_from(&self.reservation);
        publish_candidate(&self.done_tx, self.generation, task_id, candidate, rx).await
    }
}

impl ReuseBackend for ActorReuse {
    fn expected<'a>(
        &'a self,
        db: &'a Db,
        task_id: &'a str,
        cancel: &'a CancellationToken,
        digest: &'a str,
        size: Option<u64>,
    ) -> ReuseFuture<'a, ReuseReply> {
        Box::pin(self.publish_expected(db, task_id, cancel, digest, size))
    }

    fn staged<'a>(
        &'a self,
        db: &'a Db,
        task_id: &'a str,
        cancel: &'a CancellationToken,
        path: &'a Path,
        size: u64,
        checksum: Option<(&'a str, &'a VerifiedFile)>,
    ) -> ReuseFuture<'a, Result<StagedReuse, DownloadError>> {
        Box::pin(self.publish_staged(db, task_id, cancel, path, size, checksum))
    }
}

pub(super) async fn adopt_verified_existing(
    params: &crate::job::DownloadParams,
    version: VerifiedFile,
    checksum: String,
    decision: ExistsDecision,
    completion: (&mpsc::Sender<TaskDone>, u64),
) -> ReuseReply {
    let Ok(size) = i64::try_from(version.len()) else {
        return Ok(None);
    };
    let (reply, rx) = oneshot::channel();
    let candidate = ReuseCandidate {
        save_dir: params.save_dir.clone(),
        file_name: params.file_name.clone(),
        digest: String::new(),
        verified_checksum: Some(checksum),
        expected_decision: decision,
        size,
        observed: Arc::new(ObservedFile {
            file: version,
            claimed: AtomicBool::new(false),
        }),
        reservation: None,
        cancel: params.cancel_token.clone(),
        reply: Mutex::new(Some(reply)),
    };
    publish_candidate(completion.0, completion.1, &params.task_id, candidate, rx).await
}

async fn publish_candidate(
    done_tx: &mpsc::Sender<TaskDone>,
    generation: u64,
    task_id: &str,
    candidate: ReuseCandidate,
    mut rx: oneshot::Receiver<ReuseReply>,
) -> ReuseReply {
    let cancel = candidate.cancel.clone();
    let observed = Arc::clone(&candidate.observed);
    let done = TaskDone {
        task_id: task_id.to_owned(),
        generation,
        phase: TaskDonePhase::ReuseCandidate(Box::new(candidate)),
    };
    let submitted = tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        sent = send_task_done(done_tx, done) => sent,
    };
    if !submitted {
        return Ok(None);
    }
    let result = tokio::select! {
        biased;
        result = &mut rx => result,
        () = cancel.cancelled() => {
            // Leave immediately when we can still withdraw: the actor may
            // itself be waiting for this worker to stop (e.g. deletion).
            if observed.claim() {
                return Ok(None);
            }
            // The actor already owns the decision and may have committed.
            rx.await
        }
    };
    match result {
        Ok(result) => result,
        Err(error) => {
            tracing::debug!(%error, "content reuse responder closed");
            Ok(None)
        }
    }
}

/// A matching file observed by the hashing worker, pending association by the actor.
#[derive(Debug)]
pub struct ReuseCandidate {
    save_dir: String,
    file_name: String,
    digest: String,
    verified_checksum: Option<String>,
    expected_decision: ExistsDecision,
    size: i64,
    observed: Arc<ObservedFile>,
    reservation: Option<PathBuf>,
    cancel: CancellationToken,
    reply: Mutex<Option<oneshot::Sender<ReuseReply>>>,
}

impl ReuseCandidate {
    pub(super) fn respond(&self, result: Result<Option<i64>, crate::error::DbError>) {
        if let Some(reply) = self.reply.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let result = result.map(|size| {
                size.map(|size| ReusedOutput {
                    size,
                    save_dir: self.save_dir.clone(),
                    file_name: self.file_name.clone(),
                })
            });
            if reply.send(result).is_err() {
                tracing::debug!("content reuse receiver closed");
            }
        }
    }
}

#[derive(Debug)]
struct ObservedFile {
    file: VerifiedFile,
    // Exactly one side claims the handoff: the actor to publish, or the
    // cancelling worker to withdraw an in-flight candidate.
    claimed: AtomicBool,
}

impl ObservedFile {
    fn claim(&self) -> bool {
        !self.claimed.swap(true, Ordering::Relaxed)
    }

    fn matches_path(&self, path: &Path) -> bool {
        outside_bt_staging(path) && self.file.recheck_stage(path).is_ok()
    }
}

struct ReuseSearch {
    candidate: Option<ReuseCandidate>,
    stage: Option<(String, VerifiedFile)>,
}

async fn find(
    db: &Db,
    (default_dir, gate): (&str, &Arc<Semaphore>),
    task_id: &str,
    query: ReuseQuery<'_>,
    cancel: &CancellationToken,
    reply: oneshot::Sender<ReuseReply>,
) -> Option<Result<ReuseSearch, FileHashError>> {
    let (expected, staged, size) = match query {
        ReuseQuery::Expected { digest, size } => (Some(digest.to_ascii_lowercase()), None, size),
        ReuseQuery::Staged { path, size } => (None, Some(path), Some(size)),
    };
    let history = match db
        .reuse_candidate_paths(task_id, expected.as_deref(), size)
        .await
    {
        Ok(paths) => paths,
        Err(error) => {
            tracing::warn!(%error, "could not load candidate download paths for SHA-256 reuse");
            return None;
        }
    };
    let default_dir = if size.is_some() { default_dir } else { "" };
    if history.is_empty() && default_dir.is_empty() {
        return None;
    }
    let unfinished = match db.unfinished_dash_paths().await {
        Ok(paths) => paths,
        Err(error) => {
            tracing::warn!(%error, "could not load unfinished DASH paths for SHA-256 reuse");
            return None;
        }
    };
    let permit = tokio::select! {
        biased;
        () = cancel.cancelled() => return None,
        permit = Arc::clone(gate).acquire_owned() => permit.ok()?,
    };
    let default_dir = default_dir.to_owned();
    let staged = staged.map(Path::to_owned);
    let worker_cancel = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let protected: HashSet<_> = unfinished
            .into_iter()
            .filter_map(|(dir, name)| task_target_path(&dir, &name))
            .map(|path| fs::canonicalize(&path).unwrap_or(path))
            .collect();
        let mut claimed_stage = None;
        let matched = match search(history, &default_dir, &worker_cancel, |path| {
            check_file(
                path,
                expected.as_deref(),
                staged.as_deref(),
                &mut claimed_stage,
                size,
                &worker_cancel,
                &protected,
            )
        }) {
            Ok(matched) => matched,
            Err(FileHashError::Cancelled) => return None,
            Err(error) => return Some(Err(error)),
        };
        let candidate = matched.and_then(|(save_dir, file_name, observed)| {
            let size = i64::try_from(observed.file.len()).ok()?;
            let digest =
                expected.or_else(|| claimed_stage.as_ref().map(|(digest, _)| digest.clone()))?;
            Some(ReuseCandidate {
                save_dir,
                file_name,
                digest,
                verified_checksum: None,
                expected_decision: ExistsDecision::None,
                size,
                observed: Arc::new(observed),
                reservation: None,
                cancel: worker_cancel,
                reply: Mutex::new(Some(reply)),
            })
        });
        Some(Ok(ReuseSearch {
            candidate,
            stage: claimed_stage,
        }))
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
    cancel: &CancellationToken,
    mut check: impl FnMut(&Path) -> Result<Option<ObservedFile>, FileHashError>,
) -> Result<Option<(String, String, ObservedFile)>, FileHashError> {
    // Prefer recorded paths so existing tasks keep exactly the same path spelling.
    let mut checked = HashSet::new();
    for (dir, name) in history {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        if !eligible_name(&name) {
            continue;
        }
        let path = Path::new(&dir).join(&name);
        if outside_bt_staging(&path)
            && !checked.contains(&path)
            && let Some(observed) = check(&path)?
        {
            return Ok(Some((dir, name, observed)));
        }
        checked.insert(path);
    }
    let root = Path::new(default_dir);
    let Some(entries) = (!default_dir.is_empty() && outside_bt_staging(root))
        .then(|| read_dir(root))
        .flatten()
    else {
        return Ok(None);
    };
    let mut dirs = vec![entries];
    // Unregistered files have no index. Reuse is opportunistic: a miss must
    // not turn each download into a recursive scan of an entire NAS volume.
    for _ in 0..128 {
        let Some(dir) = dirs.last_mut() else { break };
        if cancel.is_cancelled() {
            return Ok(None);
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
            && let Some(observed) = check(&path)?
        {
            return Ok(Some((dir.to_owned(), name.to_owned(), observed)));
        }
    }
    Ok(None)
}

fn eligible_name(name: &str) -> bool {
    is_safe_file_name(name)
        && !name.starts_with(BT_STAGING_PREFIX)
        && !name.starts_with(".fluxdown-restart-")
        && !name.ends_with(TEMP_EXT)
        && !name.ends_with(".mp4.tmp")
        && !name.ends_with(".part")
        && !name.ends_with(".fdmoving")
        && !name.starts_with(".fdremux-")
}

fn outside_bt_staging(path: &Path) -> bool {
    let is_staging = |path: &Path| {
        path.components().any(|component| {
            component
                .as_os_str()
                .as_encoded_bytes()
                .starts_with(BT_STAGING_PREFIX.as_bytes())
        })
    };
    !is_staging(path) && fs::canonicalize(path).is_ok_and(|canonical| !is_staging(&canonical))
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
    expected: Option<&str>,
    staged: Option<&Path>,
    claimed_stage: &mut Option<(String, VerifiedFile)>,
    size_hint: Option<u64>,
    cancel: &CancellationToken,
    protected: &HashSet<PathBuf>,
) -> Result<Option<ObservedFile>, FileHashError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && size_hint.is_none_or(|size| size == meta.len()) => {}
        Ok(_) => return Ok(None),
        Err(error) => {
            tracing::trace!(%error, "could not inspect candidate for SHA-256 reuse");
            return Ok(None);
        }
    }
    if !protected.is_empty()
        && (protected.contains(path)
            || fs::canonicalize(path).is_ok_and(|path| protected.contains(&path)))
    {
        return Ok(None);
    }
    // Do not read the staged file unless there is a viable same-size candidate.
    if let Some(staged) = staged
        && claimed_stage.is_none()
    {
        *claimed_stage = Some(hash_verified_file(staged, HashAlgorithm::Sha256, || {
            cancel.is_cancelled()
        })?);
    }
    let digest = expected.or_else(|| claimed_stage.as_ref().map(|(digest, _)| digest.as_str()));
    Ok(
        match hash_verified_file(path, HashAlgorithm::Sha256, || cancel.is_cancelled()) {
            Ok((actual, file)) if digest == Some(actual.as_str()) => Some(ObservedFile {
                file,
                claimed: AtomicBool::new(false),
            }),
            Ok(_)
            | Err(FileHashError::Cancelled | FileHashError::NotEligible | FileHashError::Stale) => {
                None
            }
            Err(error) => {
                tracing::debug!(%error, "could not read candidate for SHA-256 reuse");
                None
            }
        },
    )
}

/// 磁盘上的 `path` 是否正被别的任务搬移或收尾：现在认领它，稍后会随那个任务消失。
/// 调用方须持有发布锁。
pub(super) async fn output_in_flux(db: &Db, path: &Path) -> Result<bool, crate::error::DbError> {
    if db.is_bt_move_path(path).await || db.intermediate_outputs.contains(path).await {
        return Ok(true);
    }
    // The move journals are written before any target becomes visible and
    // retained until cleanup ends. A matching target can still be rolled
    // back, and its source can still be removed after the edit commits.
    for (_, raw) in db.list_config_with_prefix(EDIT_JOURNAL_PREFIX).await? {
        let plan: MovePlan = serde_json::from_str(&raw).map_err(|_| {
            crate::error::DbError::InvalidConfig("invalid task relocation journal".into())
        })?;
        for (source, target) in plan.pairs {
            if paths_overlap(&source, path).await || paths_overlap(&target, path).await {
                return Ok(true);
            }
        }
    }
    #[cfg(feature = "bt")]
    for (_, raw) in db
        .list_config_with_prefix(crate::bt_move::JOURNAL_PREFIX)
        .await?
    {
        let journal = crate::bt_move::MoveJournal::parse(&raw).ok_or_else(|| {
            crate::error::DbError::InvalidConfig("invalid BT move journal".into())
        })?;
        for name in journal.names {
            if paths_overlap(&Path::new(&journal.from).join(&name), path).await
                || paths_overlap(&Path::new(&journal.to).join(&name), path).await
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

impl DownloadManager {
    pub(super) async fn commit_content_reuse(
        &self,
        task_id: &str,
        generation: u64,
        candidate: &ReuseCandidate,
    ) -> Result<Option<i64>, crate::error::DbError> {
        let Some(active) = self.runs.active(task_id) else {
            return Ok(None);
        };
        if active.generation != generation
            || active.token.is_cancelled()
            || candidate.cancel.is_cancelled()
        {
            return Ok(None);
        }
        let Some(path) = task_target_path(&candidate.save_dir, &candidate.file_name) else {
            return Ok(None);
        };
        // Do not stall the actor for optional deduplication.
        let Some(_gate) = self.db.try_lock_reuse_publication() else {
            return Ok(None);
        };
        if output_in_flux(&self.db, &path).await? {
            return Ok(None);
        }
        // Search only uses a snapshot. A DASH worker may have published its
        // completed track (and already paused) before this candidate arrived.
        for (dir, name) in self.db.unfinished_dash_paths().await? {
            if let Some(track) = task_target_path(&dir, &name)
                && paths_overlap(&track, &path).await
            {
                return Ok(None);
            }
        }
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
        #[cfg(feature = "plugins")]
        if self.db.completion_hook_outputs.contains(&path).await
            || self.completion_hook_blocks_reuse(task_id, &path).await?
        {
            return Ok(None);
        }
        let observed = Arc::clone(&candidate.observed);
        if !tokio::task::spawn_blocking(move || observed.matches_path(&path))
            .await
            .unwrap_or(false)
        {
            return Ok(None);
        }
        if !candidate.observed.claim() {
            return Ok(None);
        }
        let file_hash = candidate.verified_checksum.as_deref().map_or_else(
            || {
                std::borrow::Cow::Owned(crate::file_hash::hash_spec(
                    HashAlgorithm::Sha256,
                    &candidate.digest,
                ))
            },
            std::borrow::Cow::Borrowed,
        );
        let linked = self
            .db
            .complete_reused_file(
                task_id,
                (&candidate.save_dir, &candidate.file_name),
                candidate.size,
                &file_hash,
                candidate.expected_decision,
                &candidate.cancel,
            )
            .await?;
        Ok(linked.then_some(candidate.size))
    }

    #[cfg(feature = "plugins")]
    async fn completion_hook_blocks_reuse(
        &self,
        task_id: &str,
        path: &Path,
    ) -> Result<bool, crate::error::DbError> {
        let Some(plugins) = &self.plugin_manager else {
            return Ok(false);
        };
        if !plugins.has_completion_writers().await {
            return Ok(false);
        }
        // 暂停后仍可能完成的、等待补写状态 3 的任务同样还没派发 onDone。
        let active_ids: Vec<_> = self
            .runs
            .active_ids()
            .chain(self.runs.stopping_ids())
            .chain(self.uncommitted.keys())
            .cloned()
            .collect();
        for task in self.db.load_tasks_by_ids(&active_ids).await? {
            if task.html_only || !plugins.completion_writer_matches(&task.url).await {
                continue;
            }
            // A reused download does not dispatch onDone. Matching writers need
            // a locally owned output even if the downloaded bytes already exist.
            if task.task_id == task_id {
                return Ok(true);
            }
            // A producer can publish before TaskDone dispatch installs its hook's lease.
            if paths_overlap(Path::new(&task.save_dir), path).await {
                let decision = self.db.get_exists_decision(&task.task_id).await?;
                if !crate::file_exists::ExistsDecision::from_db(&decision).has_unowned_path() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_reuse::ReuseSession;
    use crate::download_manager::DownloadManagerConfig;
    use crate::download_manager::run_registry::ActiveRun;
    use crate::http_resume::response_sha256;
    use futures_util::FutureExt as _;
    use reqwest::{
        StatusCode,
        header::{self, HeaderMap, HeaderValue},
    };

    fn test_manager(db: Db, root: &Path) -> DownloadManager {
        DownloadManager::new(
            db,
            DownloadManagerConfig {
                max_concurrent: 2,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: root.to_string_lossy().into_owned(),
                app_data_dir: String::new(),
                data_dir: root.to_path_buf(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .expect("manager")
    }

    fn activate(mgr: &mut DownloadManager, id: &str) -> CancellationToken {
        let token = CancellationToken::new();
        mgr.runs.insert_active(
            id.into(),
            ActiveRun {
                awaiting_decision: false,
                hls_discard: None,
                token: token.clone(),
                generation: 1,
                handle: None,
                is_bt: false,
                queue_id: String::new(),
                site_user_agent_rules: None,
                active_identity: None,
            },
        );
        token
    }

    fn candidate_at(path: &Path) -> ReuseCandidate {
        let (digest, file) =
            hash_verified_file(path, HashAlgorithm::Sha256, || false).expect("hash candidate");
        ReuseCandidate {
            save_dir: path.parent().unwrap().to_string_lossy().into_owned(),
            file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
            digest,
            verified_checksum: None,
            expected_decision: ExistsDecision::None,
            size: i64::try_from(file.len()).unwrap(),
            observed: Arc::new(ObservedFile {
                file,
                claimed: AtomicBool::new(false),
            }),
            reservation: None,
            cancel: CancellationToken::new(),
            reply: Mutex::new(None),
        }
    }

    async fn reuse_fixture(root: &Path) -> (Db, DownloadManager, CancellationToken) {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        db.insert_task(
            "reuse",
            "https://example.com/incoming.bin",
            "incoming.bin",
            &root.to_string_lossy(),
            1,
            4,
            "",
            "",
            "",
            1,
        )
        .await
        .expect("insert download");
        let mut mgr = test_manager(db.clone(), root);
        let token = activate(&mut mgr, "reuse");
        (db, mgr, token)
    }

    #[tokio::test]
    async fn rejected_staged_reuse_cannot_publish_a_replacement() {
        staged_reuse_with_changed_path(false).await;
    }

    #[tokio::test]
    async fn accepted_staged_reuse_preserves_an_in_place_rewrite() {
        staged_reuse_with_changed_path(true).await;
    }

    async fn staged_reuse_with_changed_path(accept: bool) {
        let root = std::env::temp_dir().join(format!("reuse-stage-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let stage = root.join(format!("incoming.bin{TEMP_EXT}"));
        let existing = root.join("existing.bin");
        fs::write(&stage, b"data").unwrap();
        fs::write(&existing, b"data").unwrap();
        let (db, mgr, cancel) = reuse_fixture(&root).await;
        let (done_tx, mut done_rx) = mpsc::channel(1);
        let session = ReuseSession {
            backend: Box::new(ActorReuse {
                default_dir: root.to_string_lossy().into_owned(),
                gate: Arc::new(Semaphore::new(1)),
                done_tx,
                generation: 1,
                reservation: None,
            }),
            checked_header: AtomicBool::new(false),
            probe_checksum: None,
            record_sha256: true,
        };
        let mut attempt =
            std::pin::pin!(session.try_reuse_staged(&db, "reuse", &cancel, &stage, 4, None));
        let done = tokio::select! {
            done = done_rx.recv() => done.expect("candidate"),
            result = &mut attempt => panic!("worker exited before sending: {result:?}"),
        };
        let TaskDonePhase::ReuseCandidate(candidate) = done.phase else {
            panic!("worker did not submit a candidate");
        };
        if accept {
            // Write to the same inode and force a different version independent
            // of the filesystem's timestamp granularity.
            fs::write(&stage, b"new!").unwrap();
            let changed = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
            fs::OpenOptions::new()
                .write(true)
                .open(&stage)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(changed))
                .unwrap();
        } else {
            fs::rename(&stage, root.join("previous")).unwrap();
            fs::write(&stage, b"new!").unwrap();
            fs::remove_file(&existing).unwrap();
        }
        let committed = mgr
            .commit_content_reuse("reuse", 1, &candidate)
            .await
            .unwrap();
        candidate.respond(Ok(committed));
        let (adopted, stage_hash) = attempt.await.unwrap();
        if accept {
            assert_eq!(adopted.unwrap().file_name, "existing.bin");
        } else {
            assert!(adopted.is_none());
            let mut version = Some(stage_hash.expect("verified staged version").1);
            let destination = root.join("incoming.bin");
            assert!(
                crate::output::claim_rename_checked(&stage, &destination, &mut version)
                    .await
                    .is_err()
            );
            assert!(!destination.exists());
        }
        assert_eq!(fs::read(&stage).unwrap(), b"new!");
        drop(candidate);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn busy_file_mover_does_not_block_reuse_publication() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let mut mgr = test_manager(db.clone(), &std::env::temp_dir());
        let cancel = activate(&mut mgr, "reuse");
        let executable = std::env::current_exe().expect("test binary");
        let executable = VerifiedFile::capture(&executable).expect("open test binary");
        let (reply, response) = tokio::sync::oneshot::channel();
        let done = crate::download_manager::TaskDone {
            task_id: "reuse".into(),
            generation: 1,
            phase: crate::download_manager::TaskDonePhase::ReuseCandidate(Box::new(
                ReuseCandidate {
                    save_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                    file_name: "candidate.bin".into(),
                    digest: "0".repeat(64),
                    verified_checksum: None,
                    expected_decision: ExistsDecision::None,
                    size: i64::try_from(executable.len()).expect("size"),
                    observed: Arc::new(ObservedFile {
                        file: executable,
                        claimed: AtomicBool::new(false),
                    }),
                    reservation: None,
                    cancel,
                    reply: std::sync::Mutex::new(Some(reply)),
                },
            )),
        };
        let guard = db.lock_reuse_publication().await;
        assert!(
            mgr.handle_task_done(done).now_or_never().is_some(),
            "actor waited for a disk worker"
        );
        assert_eq!(response.await.expect("reply").expect("reuse result"), None);
        drop(guard);
    }

    #[tokio::test]
    async fn cancelled_segment_reuse_keeps_only_an_already_committed_adoption() {
        let root = std::env::temp_dir().join(format!("reuse-cancel-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("existing.bin");
        fs::write(&path, b"data").unwrap();
        let digest = candidate_at(&path).digest;
        let (db, mgr, active) = reuse_fixture(&root).await;
        let (done_tx, mut done_rx) = mpsc::channel(1);
        let session = ReuseSession {
            backend: Box::new(ActorReuse {
                default_dir: root.to_string_lossy().into_owned(),
                gate: Arc::new(Semaphore::new(1)),
                done_tx,
                generation: 1,
                reservation: None,
            }),
            checked_header: AtomicBool::new(false),
            probe_checksum: None,
            record_sha256: false,
        };
        for cancel_before_commit in [true, false] {
            let worker = active.child_token();
            let mut attempt =
                std::pin::pin!(session.try_reuse(&db, "reuse", &worker, &digest, Some(4)));
            let done = tokio::select! {
                done = done_rx.recv() => done.expect("candidate"),
                result = &mut attempt => panic!("worker exited before sending: {result:?}"),
            };
            let TaskDonePhase::ReuseCandidate(candidate) = done.phase else {
                panic!("worker did not submit a reuse candidate");
            };
            if cancel_before_commit {
                worker.cancel();
                assert!(matches!(attempt.as_mut().now_or_never(), Some(Ok(None))));
            }
            let committed = mgr
                .commit_content_reuse("reuse", 1, &candidate)
                .await
                .expect("reuse decision");
            if cancel_before_commit {
                assert_eq!(committed, None);
            } else {
                worker.cancel();
                assert!(
                    attempt.as_mut().now_or_never().is_none(),
                    "worker exited before learning whether adoption committed"
                );
                candidate.respond(Ok(committed));
                assert_eq!(
                    attempt.await.unwrap(),
                    Some(ReusedOutput {
                        size: 4,
                        save_dir: root.to_string_lossy().into_owned(),
                        file_name: "existing.bin".to_owned(),
                    })
                );
            }
            let row = db.load_task_by_id("reuse").await.unwrap().unwrap();
            assert_eq!(row.status, if cancel_before_commit { 1 } else { 3 });
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn replaced_reuse_candidate_is_rejected_even_with_matching_size() {
        let root = std::env::temp_dir().join(format!("reuse-identity-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("existing.bin");
        fs::write(&path, b"data").unwrap();
        let (db, mgr, _) = reuse_fixture(&root).await;
        let candidate = candidate_at(&path);
        fs::rename(&path, root.join("previous.bin")).unwrap();
        fs::write(&path, b"fake").unwrap();
        assert_eq!(
            mgr.commit_content_reuse("reuse", 1, &candidate)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            db.load_task_by_id("reuse").await.unwrap().unwrap().status,
            1
        );
        assert_eq!(
            mgr.commit_content_reuse("reuse", 1, &candidate_at(&path))
                .await
                .unwrap(),
            Some(4)
        );
        drop(candidate);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "plugins")]
    #[tokio::test]
    async fn pending_and_running_completion_hooks_block_artifact_reuse() {
        use crate::events::{EngineEvent, EventSink};
        use crate::plugin::quickjs::QuickJsScriptRuntime;
        use crate::plugin::runtime::{
            BridgeHttpRequest, BridgeHttpResponse, FfmpegOutcome, FfmpegSpec,
        };
        use crate::plugin::{PluginBridge, PluginError, PluginLogLevel, PluginManager};
        use std::time::Duration;
        use tokio::sync::Notify;

        #[derive(Default)]
        struct HookBridge {
            started: Notify,
            release: Notify,
            finished: Notify,
        }

        #[async_trait::async_trait]
        impl PluginBridge for HookBridge {
            async fn http_request(
                &self,
                _: &str,
                _: BridgeHttpRequest,
            ) -> Result<BridgeHttpResponse, PluginError> {
                Err(PluginError::Runtime("no network in test".into()))
            }
            async fn storage_get(&self, _: &str, _: &str) -> Option<String> {
                None
            }
            async fn storage_set(&self, _: &str, _: &str, _: String) -> Result<(), PluginError> {
                Ok(())
            }
            fn log(&self, _: &str, _: PluginLogLevel, _: &str) {}
            fn request_retry(&self, _: &str, _: &str, _: u64) {}

            async fn run_ffmpeg(
                &self,
                _: &str,
                jail_root: crate::intercept_port::FileScope,
                spec: FfmpegSpec,
            ) -> Result<FfmpegOutcome, PluginError> {
                let crate::intercept_port::FileScope::Directory(jail_root) = jail_root else {
                    panic!("expected completion jail");
                };
                self.started.notify_one();
                tokio::time::timeout(Duration::from_secs(5), self.release.notified())
                    .await
                    .map_err(|error| PluginError::Runtime(error.to_string()))?;
                fs::write(jail_root.join(&spec.args[0]), b"done").unwrap();
                Ok(FfmpegOutcome {
                    code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    truncated_stdout: false,
                    truncated_stderr: false,
                })
            }
        }

        impl EventSink for HookBridge {
            fn emit(&self, event: EngineEvent) {
                if matches!(
                    event,
                    EngineEvent::PluginHookActivity { running: false, .. }
                ) {
                    self.finished.notify_one();
                }
            }
        }

        let root = std::env::temp_dir().join(format!("reuse-hook-{}", uuid::Uuid::new_v4()));
        let plugin_dir = root.join("plugins").join("test@reuse-hook");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("manifest.json"),
            r#"{
                "identity":"test@reuse-hook","name":"Reuse hook","version":"1.0.0",
                "permissions":["ffmpeg"],"hooks":{
                    "entry":"hooks.js","events":["onDone"],"match":{"urls":["*://example.com/producer.mp4"]}
                }
            }"#,
        )
        .unwrap();
        fs::write(
            plugin_dir.join("hooks.js"),
            "globalThis.onDone = async () => await flux.ffmpeg.run({ args: ['existing.bin'] });",
        )
        .unwrap();
        let path = root.join("existing.bin");
        fs::write(&path, b"data").unwrap();
        fs::write(root.join("producer.mp4"), b"video").unwrap();
        let (db, mut mgr, _) = reuse_fixture(&root).await;
        db.insert_task(
            "producer",
            "https://example.com/producer.mp4",
            "producer.mp4",
            &root.to_string_lossy(),
            1,
            5,
            "",
            "",
            "",
            3,
        )
        .await
        .unwrap();
        db.add_task_artifact("producer", "existing.bin")
            .await
            .unwrap();
        activate(&mut mgr, "producer");

        let hook = Arc::new(HookBridge::default());
        let pm = Arc::new(PluginManager::new(
            Arc::new(QuickJsScriptRuntime::new(2).unwrap()),
            hook.clone(),
            db.clone(),
            root.join("plugins"),
            "1.0.0".into(),
            hook.clone(),
        ));
        pm.load_all().await;
        pm.grant_consent("test@reuse-hook", &["ffmpeg".into()], &[])
            .await
            .unwrap();
        pm.set_enabled("test@reuse-hook", true).await.unwrap();
        mgr.plugin_manager = Some(pm);

        let candidate = candidate_at(&path);
        assert_eq!(
            mgr.commit_content_reuse("reuse", 1, &candidate)
                .await
                .unwrap(),
            None,
            "completion is persisted but its hook has not been dispatched"
        );
        // 状态 3 第一次没写成：运行登记已释放，但 onDone 仍未派发。
        assert!(db.update_task_status("producer", 1, "").await.is_ok());
        let rejected = sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.id = 'producer' BEGIN SELECT RAISE(FAIL, 'rejected'); END")
            .execute(db.pool())
            .await;
        assert!(rejected.is_ok());
        mgr.handle_task_done(TaskDone::finished(
            "producer".into(),
            1,
            crate::downloader::outcome::WorkerOutcome::completed(
                "producer".into(),
                5,
                String::new(),
            ),
        ))
        .await;
        assert!(!mgr.runs.is_active("producer"));
        assert!(
            matches!(
                mgr.commit_content_reuse("reuse", 1, &candidate).await,
                Ok(None)
            ),
            "the hook of an uncommitted completion can still rewrite"
        );
        let restored = sqlx::query("DROP TRIGGER reject_done")
            .execute(db.pool())
            .await;
        assert!(restored.is_ok());
        let retry = mgr.receipts.next().await;
        mgr.handle_task_done(retry).await;
        tokio::time::timeout(Duration::from_secs(2), hook.started.notified())
            .await
            .expect("onDone called the FFmpeg bridge");
        let attempted = mgr.commit_content_reuse("reuse", 1, &candidate).await;
        hook.release.notify_one();
        assert_eq!(
            attempted.unwrap(),
            None,
            "the running hook can still rewrite"
        );
        tokio::time::timeout(Duration::from_secs(2), hook.finished.notified())
            .await
            .expect("onDone finished");
        assert_eq!(fs::read(&path).unwrap(), b"done");
        assert_eq!(
            db.load_task_by_id("reuse").await.unwrap().unwrap().status,
            1
        );
        assert_eq!(
            mgr.commit_content_reuse("reuse", 1, &candidate_at(&path))
                .await
                .unwrap(),
            Some(4),
            "a fresh match is safe after the hook exits"
        );

        db.insert_task(
            "consumer",
            "https://example.com/producer.mp4",
            "consumer.bin",
            &root.to_string_lossy(),
            1,
            4,
            "",
            "",
            "",
            1,
        )
        .await
        .unwrap();
        activate(&mut mgr, "consumer");
        assert_eq!(
            mgr.commit_content_reuse("consumer", 1, &candidate_at(&path))
                .await
                .unwrap(),
            None,
            "an incoming task with a matching writer needs its own output"
        );
        let consumer = db.load_task_by_id("consumer").await.unwrap().unwrap();
        assert_eq!(
            (consumer.status, consumer.file_name.as_str()),
            (1, "consumer.bin")
        );
        drop(candidate);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn unpublished_edit_target_cannot_be_adopted_before_rollback() {
        use crate::download_manager::run_registry::ActiveRun;
        use crate::download_manager::{DownloadManagerConfig, TaskEditStep};
        use crate::task_edit::{EditTask, snapshot};

        let root = std::env::temp_dir().join(format!("reuse-edit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create source directory");
        let target_dir = root.join("relocated");
        let file_name = "payload.bin";
        let content = b"published copy";
        std::fs::write(root.join(file_name), content).expect("write edit source");
        let db = crate::db::Db::connect("sqlite::memory:").await.expect("db");
        for (id, name, status) in [("editing", file_name, 3), ("reuse", "incoming.bin", 1)] {
            db.insert_task(
                id,
                "https://example.com/payload.bin",
                name,
                &root.to_string_lossy(),
                1,
                content.len() as i64,
                "",
                "",
                "",
                status,
            )
            .await
            .expect("insert task");
        }
        let mut mgr = DownloadManager::new(
            db.clone(),
            DownloadManagerConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: target_dir.to_string_lossy().into_owned(),
                app_data_dir: String::new(),
                data_dir: root.clone(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
            },
            std::sync::Arc::new(crate::NoopSink),
            std::sync::Arc::new(crate::NoopSelection),
        )
        .expect("manager");
        mgr.runs.insert_active(
            "reuse".into(),
            ActiveRun {
                awaiting_decision: false,
                hls_discard: None,
                token: tokio_util::sync::CancellationToken::new(),
                generation: 1,
                handle: None,
                is_bt: false,
                queue_id: String::new(),
                site_user_agent_rules: None,
                active_identity: None,
            },
        );
        let edit = mgr
            .begin_task_edit(EditTask {
                task_id: "editing".into(),
                expected_revision: snapshot(&db, "editing").await.expect("snapshot").revision,
                save_dir: Some(target_dir.to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await
            .expect("begin edit");
        let TaskEditStep::Started(publish) = edit else {
            panic!("completed task should relocate without waiting");
        };
        let outcome = publish.await;
        let target = target_dir.join(file_name);
        let candidate = candidate_at(&target);
        assert_eq!(
            mgr.commit_content_reuse("reuse", 1, &candidate)
                .await
                .expect("try reuse"),
            None,
            "a published edit target still belongs to rollback"
        );
        mgr.edit_jobs.cancel("editing");
        assert!(mgr.finish_task_edit(outcome).await.is_err());
        assert!(!target.exists());
        assert_eq!(
            db.load_task_by_id("reuse").await.unwrap().unwrap().status,
            1
        );
        std::fs::remove_dir_all(root).expect("clean test directory");
    }

    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn interrupted_bt_move_excludes_both_sides_and_preserves_existing_links() {
        use crate::bt_move::{MoveJournal, journal_key};
        use crate::download_manager::run_registry::ActiveRun;
        use crate::download_manager::{BtMoveStart, DownloadManagerConfig};

        let db = crate::db::Db::connect("sqlite::memory:").await.expect("db");
        let root = std::env::temp_dir().join(format!("fluxdown-bt-reuse-{}", uuid::Uuid::new_v4()));
        let from = root.join("old");
        let to = root.join("new");
        let name = "payload.bin";
        let digest = "0".repeat(64);
        for (dir, bytes) in [(&from, b"source"), (&to, b"target")] {
            std::fs::create_dir_all(dir.join("torrent")).expect("create torrent directory");
            std::fs::write(dir.join("torrent").join(name), bytes).expect("write data");
        }
        let journal = MoveJournal {
            from: from.to_string_lossy().into_owned(),
            to: to.to_string_lossy().into_owned(),
            names: vec!["torrent".into()],
            reseed: false,
            track_flat: Some(false),
        };
        let key = journal_key("moving");
        db.set_config(&key, &journal.encode())
            .await
            .expect("journal");
        for (id, url, file, status) in [
            (
                "moving",
                "magnet:?xt=urn:btih:0000000000000000000000000000000000000000",
                "torrent",
                3,
            ),
            (
                "reuse",
                "https://example.com/payload.bin",
                "incoming.bin",
                1,
            ),
        ] {
            db.insert_task(id, url, file, &journal.from, 1, 6, "", "", "", status)
                .await
                .expect("insert task");
        }
        let mut mgr = DownloadManager::new(
            db.clone(),
            DownloadManagerConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: journal.to.clone(),
                app_data_dir: String::new(),
                data_dir: root.clone(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
            },
            std::sync::Arc::new(crate::NoopSink),
            std::sync::Arc::new(crate::NoopSelection),
        )
        .expect("manager");
        mgr.runs.insert_active(
            "reuse".into(),
            ActiveRun {
                awaiting_decision: false,
                hls_discard: None,
                token: tokio_util::sync::CancellationToken::new(),
                generation: 1,
                handle: None,
                is_bt: false,
                queue_id: String::new(),
                site_user_agent_rules: None,
                active_identity: None,
            },
        );
        for dir in [&from, &to] {
            let dir = dir.join("torrent");
            let candidate = candidate_at(&dir.join(name));
            assert_eq!(
                mgr.commit_content_reuse("reuse", 1, &candidate)
                    .await
                    .expect("attempt reuse"),
                None,
                "a pending move owns both source and destination"
            );
        }

        // Emulate a destination adopted by a prior version before recovery.
        let destination = to.join("torrent");
        assert!(
            db.complete_reused_file(
                "reuse",
                (&destination.to_string_lossy(), name),
                6,
                &crate::file_hash::hash_spec(HashAlgorithm::Sha256, &digest),
                ExistsDecision::None,
                &CancellationToken::new(),
            )
            .await
            .expect("record old reuse")
        );
        mgr.recover_bt_moves().await;
        assert!(db.get_config(&key).await.expect("load journal").is_some());
        assert_eq!(
            std::fs::read(destination.join(name)).expect("read destination"),
            b"target"
        );
        let BtMoveStart::Started(retry) = mgr
            .begin_bt_move("moving", &journal.to)
            .await
            .expect("begin retry")
        else {
            panic!("pending move should be retried");
        };
        assert!(mgr.finish_bt_move(retry.await).await.is_err());
        assert!(db.get_config(&key).await.expect("load journal").is_some());
        assert_eq!(
            std::fs::read(destination.join(name)).expect("read destination"),
            b"target"
        );
        assert_eq!(
            std::fs::read(from.join("torrent").join(name)).expect("read source"),
            b"source"
        );
        std::fs::remove_dir_all(root).expect("clean test directory");
    }

    #[tokio::test]
    async fn reuse_excludes_bt_staging_ancestors_from_history_and_scan_roots() {
        let root = std::env::temp_dir().join(format!("reuse-bt-staging-{}", uuid::Uuid::new_v4()));
        let stage = root.join(".bt_stage_active/payload");
        fs::create_dir_all(&stage).unwrap();
        let path = stage.join("existing.bin");
        fs::write(&path, b"staged data").unwrap();
        let size = 11;
        let (db, mgr, cancel) = reuse_fixture(&root).await;
        let candidate = candidate_at(&path);
        let gate = Arc::new(Semaphore::new(1));
        let scan = async |dir: &str| {
            let (reply, _) = oneshot::channel();
            find(
                &db,
                (dir, &gate),
                "reuse",
                ReuseQuery::Expected {
                    digest: &candidate.digest,
                    size: Some(size),
                },
                &cancel,
                reply,
            )
            .await
        };
        let dir = stage.to_str().unwrap();
        assert!(scan(dir).await.unwrap().unwrap().candidate.is_none());
        db.insert_task(
            "history",
            "https://example.com/existing.bin",
            "existing.bin",
            dir,
            1,
            size as i64,
            "",
            "",
            "",
            3,
        )
        .await
        .unwrap();
        assert!(
            scan(root.to_str().unwrap())
                .await
                .unwrap()
                .unwrap()
                .candidate
                .is_none(),
            "history must not reintroduce a file excluded from the directory scan"
        );
        #[cfg(unix)]
        {
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&stage, &alias).unwrap();
            assert!(
                scan(alias.to_str().unwrap())
                    .await
                    .unwrap()
                    .unwrap()
                    .candidate
                    .is_none()
            );
        }
        assert_eq!(
            mgr.commit_content_reuse("reuse", 1, &candidate)
                .await
                .unwrap(),
            None
        );
        drop(candidate);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn reuse_history_omits_cleared_primary_and_artifact_paths() {
        let db = crate::db::Db::connect("sqlite::memory:").await.expect("db");
        let digest = "f".repeat(64);
        let hash = crate::file_hash::hash_spec(crate::file_hash::HashAlgorithm::Sha256, &digest);
        for id in ["cleared", "owned"] {
            db.insert_task(
                id,
                "https://example.com/payload.bin",
                "primary.bin",
                id,
                1,
                8,
                "",
                "",
                "",
                3,
            )
            .await
            .expect("insert completed task");
            db.set_task_file_hash(id, &hash)
                .await
                .expect("record digest");
            db.add_task_artifact(id, "artifact.bin")
                .await
                .expect("record artifact");
        }
        assert!(
            db.begin_task_file_clear("cleared")
                .await
                .expect("clear intent")
        );
        db.finish_task_file_clear("cleared", true)
            .await
            .expect("clear outcome");
        let matching = db
            .reuse_candidate_paths("new", Some(&digest), None)
            .await
            .expect("hash query");
        assert_eq!(
            matching,
            vec![("owned".to_owned(), "primary.bin".to_owned())]
        );
        let all = db
            .reuse_candidate_paths("new", Some(&digest), Some(8))
            .await
            .expect("history query");
        assert_eq!(
            all,
            vec![
                ("owned".to_owned(), "primary.bin".to_owned()),
                ("owned".to_owned(), "artifact.bin".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn unique_downloads_do_not_fetch_unrelated_reuse_history() {
        let db = Db::connect("sqlite::memory:").await.unwrap();
        for n in 0..512 {
            db.insert_task(
                &format!("old-{n}"),
                "https://example.com/a",
                "a.bin",
                "history",
                1,
                n + 1,
                "",
                "",
                "",
                3,
            )
            .await
            .unwrap();
        }
        for size in 1024..1040 {
            assert!(
                db.reuse_candidate_paths("new", None, Some(size))
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            db.reuse_candidate_paths("new", None, Some(42))
                .await
                .unwrap(),
            [("history".to_owned(), "a.bin".to_owned())]
        );
    }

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
