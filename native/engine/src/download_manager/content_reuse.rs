//! 认领任务目标路径上的已有文件：选了「跳过」且文件内容与任务的校验和一致时，不再下载。
//! 只看任务自己的目标路径。内容相同但名称或目录不同的下载各自保留成品，不改用户选的名称和位置。

use crate::path_guard::paths_overlap;
use crate::publication::is_linked_path;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::db::EDIT_JOURNAL_PREFIX;
use crate::file_exists::ExistsDecision;
use crate::file_hash::VerifiedFile;
use crate::path_guard::TEMP_EXT;
use crate::path_guard::task_target_path;
use crate::task_edit::storage::MovePlan;

use super::{DownloadManager, TaskDone, TaskDonePhase, send_task_done};

const BT_STAGING_PREFIX: &str = ".bt_stage_";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ReusedOutput {
    pub(super) size: i64,
    pub(super) save_dir: String,
    pub(super) file_name: String,
}

type ReuseReply = Result<Option<ReusedOutput>, crate::error::DbError>;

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
        checksum,
        expected_decision: decision,
        size,
        observed: Arc::new(ObservedFile {
            file: version,
            claimed: AtomicBool::new(false),
        }),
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
            tracing::debug!(%error, "existing file adoption responder closed");
            Ok(None)
        }
    }
}

/// The checked file at the task's own target, pending association by the actor.
#[derive(Debug)]
pub struct ReuseCandidate {
    save_dir: String,
    file_name: String,
    /// 已核对的 `algo=hex`，认领后记为文件哈希。
    checksum: String,
    expected_decision: ExistsDecision,
    size: i64,
    observed: Arc<ObservedFile>,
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
                tracing::debug!("existing file adoption receiver closed");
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
        // Do not stall the actor: without the lock the task simply downloads its own copy.
        let Some(_gate) = self.db.try_lock_reuse_publication() else {
            return Ok(None);
        };
        if output_in_flux(&self.db, &path).await? {
            return Ok(None);
        }
        // A DASH worker may have published its completed track (and already
        // paused) at this path before the candidate arrived.
        for (dir, name) in self.db.unfinished_dash_paths().await? {
            if let Some(track) = task_target_path(&dir, &name)
                && paths_overlap(&track, &path).await
            {
                return Ok(None);
            }
        }
        let reserved = super::reserved_snapshot(&self.reserved_temp_paths);
        for temp in reserved {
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
        let linked = self
            .db
            .complete_reused_file(
                task_id,
                (&candidate.save_dir, &candidate.file_name),
                candidate.size,
                &candidate.checksum,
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
    use crate::download_manager::DownloadManagerConfig;
    use crate::download_manager::run_registry::ActiveRun;
    use crate::file_hash::{HashAlgorithm, hash_spec, hash_verified_file};
    use futures_util::FutureExt as _;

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
            checksum: hash_spec(HashAlgorithm::Sha256, &digest),
            expected_decision: ExistsDecision::None,
            size: i64::try_from(file.len()).unwrap(),
            observed: Arc::new(ObservedFile {
                file,
                claimed: AtomicBool::new(false),
            }),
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
    async fn busy_file_mover_does_not_block_reuse_publication() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let mut mgr = test_manager(db.clone(), &std::env::temp_dir());
        let cancel = activate(&mut mgr, "reuse");
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let (reply, response) = tokio::sync::oneshot::channel();
        let done = crate::download_manager::TaskDone {
            task_id: "reuse".into(),
            generation: 1,
            phase: crate::download_manager::TaskDonePhase::ReuseCandidate(Box::new(
                ReuseCandidate {
                    cancel,
                    reply: Mutex::new(Some(reply)),
                    ..candidate_at(&path)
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
    async fn cancelled_worker_keeps_only_an_already_committed_adoption() {
        let root = std::env::temp_dir().join(format!("reuse-cancel-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("existing.bin");
        fs::write(&path, b"data").unwrap();
        let (db, mgr, active) = reuse_fixture(&root).await;
        let (done_tx, mut done_rx) = mpsc::channel(1);
        for cancel_before_commit in [true, false] {
            let worker = active.child_token();
            let (reply, rx) = oneshot::channel();
            let candidate = ReuseCandidate {
                cancel: worker.clone(),
                reply: Mutex::new(Some(reply)),
                ..candidate_at(&path)
            };
            let mut attempt =
                std::pin::pin!(publish_candidate(&done_tx, 1, "reuse", candidate, rx));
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
    async fn bt_staging_files_cannot_be_adopted() {
        let root = std::env::temp_dir().join(format!("reuse-bt-staging-{}", uuid::Uuid::new_v4()));
        let stage = root.join(".bt_stage_active/payload");
        fs::create_dir_all(&stage).unwrap();
        let path = stage.join("existing.bin");
        fs::write(&path, b"staged data").unwrap();
        let (_db, mgr, _) = reuse_fixture(&root).await;
        let candidate = candidate_at(&path);
        assert_eq!(
            mgr.commit_content_reuse("reuse", 1, &candidate)
                .await
                .unwrap(),
            None
        );
        drop(candidate);
        fs::remove_dir_all(root).unwrap();
    }
}
