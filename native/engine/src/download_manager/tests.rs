mod bt;
mod deletion;
mod failover;
mod forget;
mod hls_naming;
mod hls_session;
mod hls_source_change;
mod launch;
mod naming;
mod progress;
mod queues;
mod redownload;
mod retention;
mod retry_timer;
mod run_control;
mod run_state;
mod seeding;
mod settle;

use super::retry_state::AutoFailoverAttempts;
use super::*;
use crate::auto_proxy::pick_auto_takeoff_weighted;
use crate::bt_seeding::SeedingStopReason;
use crate::download_manager::bt_session::BtSessionHolds;
use crate::download_manager::bt_session::BtSessionKeep;
use crate::download_manager::bt_session::BtSessionVerdict;
use crate::download_manager::bt_session::decide_bt_session_release;
use crate::download_manager::create::dedup_filename_sync;
use crate::download_manager::create::split_relative_file_name;
use crate::download_manager::create::webhook_provisional_file_name;
use crate::download_manager::deletion::await_batch_file_cleanup;
use crate::download_manager::file_state::probe_artifact;
use crate::download_manager::file_state::scan_missing_files;
use crate::download_manager::file_state::spawn_file_clear_worker;
use crate::download_manager::queues::due_schedule_actions;
use crate::download_manager::run_registry::ActiveRun;
use crate::download_manager::run_registry::StopIntent;
use crate::download_manager::seeding::emit_seeding_progress;
use crate::file_exists::OverwritePolicy;
use crate::model::MAIN_QUEUE_ID;
use crate::model::QueueInfo;
use crate::model::TaskRuntime;
use std::time::Duration;
#[cfg(feature = "plugins")]
use tokio::sync::oneshot;
use uuid::Uuid;

// -----------------------------------------------------------------------
// dedup_filename_sync — allow_overwrite（config `file_exists_behavior`
// == "overwrite"）:仅磁盘最终文件存在时保留原名;temp / reserved 命中
// 仍照旧编号改名(与 `downloader::dedup_filename` 语义严格对称)。
// -----------------------------------------------------------------------

fn unique_dedup_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "fluxdown_test_ddsync_{}_{}",
        tag,
        uuid::Uuid::new_v4()
    ))
}

/// resolver 插件 resolve 结果 → QueuedTask 的应用语义（hint / Range 担保）。
#[cfg(feature = "plugins")]
mod resolve_apply {
    use super::*;
    use crate::download_manager::resolve::apply_resolve_to_queued;
    use crate::plugin::ResolveResult;

    fn queued() -> QueuedTask {
        QueuedTask {
            task_id: "t1".into(),
            url: "https://example.com/source".into(),
            save_dir: "/tmp".into(),
            file_name: String::new(),
            segments: 0,
            is_resume: false,
            cookies: String::new(),
            referrer: String::new(),
            hint_file_size: 0,
            hls_hint: false,
            record_flv: false,
            torrent_file_bytes: Vec::new(),
            proxy_url: String::new(),
            user_agent: String::new(),
            initial_captured_user_agent: false,
            queue_id: String::new(),
            checksum: String::new(),
            ignore_tls_errors: false,
            extra_headers: std::collections::HashMap::new(),
            selected_file_indices: Vec::new(),
            method: None,
            body: None,
            audio_url: None,
            resolver_plugin_id: "yt@flux".into(),
            resolved: false,
            range_supported: false,
            resolver_item: String::new(),
            source_url: String::new(),
            resolver_patch: None,
        }
    }

    /// ephemeral + 已知大小 → hint = totalBytes（跳过 probe，大小可信）。
    #[test]
    fn ephemeral_with_size_uses_total_as_hint() {
        let mut q = queued();
        apply_resolve_to_queued(
            &mut q,
            ResolveResult {
                url: "https://cdn.example.com/direct".into(),
                total_bytes: Some(42_000_000),
                ephemeral: true,
                ..Default::default()
            },
        );
        assert_eq!(q.hint_file_size, 42_000_000);
        assert_eq!(q.url, "https://cdn.example.com/direct");
        assert!(!q.range_supported);
    }

    /// 回归：ephemeral 但大小未知 → hint = -1（跳过 probe、大小未知）。
    /// 旧实现落 0 会照常 probe，把一次性签名直链打废。
    #[test]
    fn ephemeral_without_size_skips_probe_with_minus_one() {
        let mut q = queued();
        apply_resolve_to_queued(
            &mut q,
            ResolveResult {
                url: "https://cdn.example.com/direct".into(),
                total_bytes: None,
                ephemeral: true,
                ..Default::default()
            },
        );
        assert_eq!(q.hint_file_size, -1);
    }

    /// 非 ephemeral → hint 归零（正常 probe 取 ETag，保 resume 一致性），
    /// 即使浏览器扩展曾给过 hint。
    #[test]
    fn non_ephemeral_resets_hint_for_probe() {
        let mut q = queued();
        q.hint_file_size = 123;
        apply_resolve_to_queued(
            &mut q,
            ResolveResult {
                url: "https://cdn.example.com/direct".into(),
                ..Default::default()
            },
        );
        assert_eq!(q.hint_file_size, 0);
    }

    /// rangeSupported 担保透传：与 ephemeral hint 组合时，do_start_task 据此
    /// 传 range_verified=true → 跳 probe 且按已验证 Range 多段规划。
    #[test]
    fn range_supported_flag_is_plumbed() {
        let mut q = queued();
        apply_resolve_to_queued(
            &mut q,
            ResolveResult {
                url: "https://cdn.example.com/direct".into(),
                total_bytes: Some(1_000_000_000),
                ephemeral: true,
                range_supported: true,
                ..Default::default()
            },
        );
        assert!(q.range_supported);
        assert_eq!(q.hint_file_size, 1_000_000_000);
    }
}
/// 多变体收敛语义（选择/回退/字段覆盖）。用 NoopSelection（headless）驱动，
/// 覆盖「无选择器 → default_variant_index 回退」与字段覆盖规则。
#[cfg(feature = "plugins")]
mod variant_collapse {

    use crate::NoopSelection;
    use crate::download_manager::resolve::collapse_resolve_variants;
    use crate::plugin::{ResolveResult, ResolveVariant};

    fn variant(label: &str, url: &str) -> ResolveVariant {
        ResolveVariant {
            label: label.into(),
            url: url.into(),
            ..Default::default()
        }
    }

    /// headless（NoopSelection）→ 回退 default_variant_index，选中变体
    /// 覆盖顶层 url，variants 清空。
    #[tokio::test]
    async fn headless_falls_back_to_default_index() {
        let mut res = ResolveResult {
            variants: vec![
                variant("1080p", "https://v.example.com/hi"),
                variant("720p", "https://v.example.com/mid"),
            ],
            default_variant_index: 1,
            ..Default::default()
        };
        assert!(
            collapse_resolve_variants("t1", &mut res, &NoopSelection, false)
                .await
                .is_ok()
        );
        assert_eq!(res.url, "https://v.example.com/mid");
        assert!(res.variants.is_empty());
    }

    /// default_variant_index 越界 → 按 0 处理。
    #[tokio::test]
    async fn out_of_range_default_clamps_to_zero() {
        let mut res = ResolveResult {
            variants: vec![variant("only", "https://v.example.com/a")],
            default_variant_index: 9,
            ..Default::default()
        };
        assert!(
            collapse_resolve_variants("t1", &mut res, &NoopSelection, false)
                .await
                .is_ok()
        );
        assert_eq!(res.url, "https://v.example.com/a");
    }

    /// 选中变体的 Some 字段覆盖顶层；None 字段保留顶层原值。
    #[tokio::test]
    async fn variant_fields_override_only_when_present() {
        let mut res = ResolveResult {
            url: "https://old.example.com".into(),
            file_name: Some("base.mp4".into()),
            total_bytes: Some(1),
            variants: vec![ResolveVariant {
                label: "audio".into(),
                url: "https://v.example.com/audio".into(),
                audio_url: None,
                file_name: None,
                total_bytes: Some(2_000),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(
            collapse_resolve_variants("t1", &mut res, &NoopSelection, false)
                .await
                .is_ok()
        );
        assert_eq!(res.url, "https://v.example.com/audio");
        assert_eq!(res.file_name.as_deref(), Some("base.mp4"));
        assert_eq!(res.total_bytes, Some(2_000));
    }

    /// 用户点关闭/取消（选择器返回 -1）→ collapse 返回 true，且不收敛
    /// variants（顶层 url 不被改写，交由 actor 取消任务）。
    #[tokio::test]
    async fn user_cancel_returns_true_without_collapsing() {
        use crate::selection::{HostSelection, SelectionOutcome};
        struct CancelSelection;
        #[async_trait::async_trait]
        impl HostSelection for CancelSelection {
            async fn select_hls_quality(
                &self,
                _: &str,
                _: &[crate::model::HlsQualityOption],
                _: std::time::Duration,
            ) -> SelectionOutcome<i32> {
                SelectionOutcome::UserChose(0)
            }
            async fn select_bt_files(
                &self,
                _: &str,
                _: &[crate::model::BtFileEntry],
                _: &str,
                _: Option<std::time::Duration>,
            ) -> SelectionOutcome<crate::selection::BtFileChoice> {
                SelectionOutcome::NoSelectorConfigured(crate::selection::BtFileChoice::default())
            }
            async fn select_resolve_variant(
                &self,
                _: &str,
                _: &[crate::model::ResolveVariantOption],
                _: i32,
                _: std::time::Duration,
            ) -> SelectionOutcome<i32> {
                SelectionOutcome::UserChose(-1)
            }
            fn provide_hls_selection(&self, _: &str, _: i32) {}
            fn provide_bt_selection(&self, _: &str, _: Vec<i32>) {}
            fn provide_variant_selection(&self, _: &str, _: i32) {}
        }
        let mut res = ResolveResult {
            url: "https://old.example.com".into(),
            variants: vec![
                variant("1080p", "https://v.example.com/hi"),
                variant("720p", "https://v.example.com/mid"),
            ],
            ..Default::default()
        };
        let selection = collapse_resolve_variants("t1", &mut res, &CancelSelection, false).await;
        assert!(selection.is_err());
        assert_eq!(res.url, "https://old.example.com");
    }
}

/// 构造一个刚以可重试错误失败、已排程自动重试的任务（#947 场景）。
async fn manager_with_retry_pending(ids: &[&str]) -> (DownloadManager, mpsc::Receiver<String>) {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    for id in ids {
        db.insert_task(
            id,
            "https://example.com/a.bin",
            "a.bin",
            "",
            4,
            1024,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert task");
        db.update_task_status(id, 4, "connection reset")
            .await
            .expect("set transport failure");
    }
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: String::new(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    mgr.set_max_auto_retries(3);
    // 延迟为 0 时定时器可能抢在暂停之前到点，断言就看不出它是否被取消。
    mgr.set_auto_retry_delay_secs(60);
    let retry_rx = mgr.take_retry_rx().expect("retry receiver");
    for (generation, id) in (1u64..).zip(ids) {
        mgr.runs.insert_active(
            id.to_string(),
            ActiveRun {
                awaiting_decision: false,
                recording: None,
                token: CancellationToken::new(),
                generation,
                handle: None,
                is_bt: false,
                queue_id: String::new(),
                site_user_agent_rules: None,
                active_identity: None,
            },
        );
        mgr.on_task_done(TaskDone {
            task_id: id.to_string(),
            generation,
            phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
        })
        .await;
        assert!(mgr.retry.is_scheduled(id), "前置：{id} 已排程自动重试");
    }
    (mgr, retry_rx)
}

#[cfg(feature = "plugins")]
#[derive(Clone, Default)]
struct FailureDiagnosticLog(Arc<Mutex<Vec<u8>>>);

#[cfg(feature = "plugins")]
impl std::io::Write for FailureDiagnosticLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(feature = "plugins")]
impl FailureDiagnosticLog {
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        let log = self.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(move || log.clone())
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .with_target(false)
                .without_time()
                .finish(),
        )
    }

    fn text(&self) -> String {
        std::str::from_utf8(&self.0.lock().expect("log buffer"))
            .expect("UTF-8 log")
            .to_owned()
    }
}

#[cfg(feature = "plugins")]
async fn diagnostic_manager(tasks: &[(&str, &str)]) -> (DownloadManager, mpsc::Receiver<String>) {
    let (mgr, retry_rx) = manager_with_retry_pending(&[]).await;
    for &(id, reason) in tasks {
        mgr.db
            .insert_task(
                id,
                "https://example.com/file",
                "file",
                "",
                4,
                1,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert task");
        mgr.db
            .update_task_status(id, 4, reason)
            .await
            .expect("persist failure reason");
    }
    (mgr, retry_rx)
}

#[cfg(feature = "plugins")]
async fn next_diagnostic_event(
    rx: &mut mpsc::UnboundedReceiver<PluginRetryEvent>,
) -> PluginRetryEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("failure observer responded")
        .expect("plugin event")
}

/// 「下载完成后计算哈希」：完成的单文件任务算出哈希并经回流写回、发布任务行；
/// 已有记录（校验和校验通过）的任务与目录产物不计算。
#[tokio::test]
async fn completion_hashes_single_files_without_a_hash_record() {
    let dir = std::env::temp_dir().join(format!("fluxdown-auto-hash-{}", Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("folder")).expect("fixture dir");
    std::fs::write(dir.join("hello.txt"), b"hello").expect("fixture file");
    std::fs::write(dir.join("reused.txt"), b"hello").expect("reused fixture file");
    let save_dir = dir.to_string_lossy().into_owned();
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    for (id, name, url) in [
        ("plain", "hello.txt", "https://example.com/a"),
        ("verified", "reused.txt", "https://example.com/a"),
        ("folder", "folder", "https://example.com/a"),
        ("flat-bt", "hello.txt", "torrent-file://flat.torrent"),
        ("dash-pair", "hello.txt", "https://example.com/clip.mpd"),
    ] {
        db.insert_task(
            id,
            url,
            name,
            &save_dir,
            1,
            5,
            "",
            "",
            if id == "verified" {
                "sha256=2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
            } else {
                ""
            },
            1,
        )
        .await
        .expect("insert task");
    }
    db.set_task_file_hash("verified", "md5=5d41402abc4b2a76b9719d911017c592")
        .await
        .expect("verified hash");
    db.set_exists_decision(
        "verified",
        crate::file_exists::ExistsDecision::Reuse.as_db(),
    )
    .await
    .expect("reused artifacts are not marked again at completion");
    db.add_task_artifact("flat-bt", "missing-sibling.txt")
        .await
        .expect("register second selected BT output");
    db.add_task_artifact("dash-pair", "missing-audio.m4a")
        .await
        .expect("register separate DASH audio");
    for id in ["plain", "verified", "folder", "flat-bt", "dash-pair"] {
        db.update_task_status(id, 3, "").await.expect("complete");
    }
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 3,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.clone(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink.clone(),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    mgr.set_hash_after_download(Some(crate::file_hash::HashAlgorithm::Sha256));
    let mut hashes = mgr.take_file_hash_rx().expect("file hash receiver");
    for (generation, id) in (1u64..).zip(["plain", "verified", "folder", "flat-bt"]) {
        mgr.runs.insert_active(
            id.to_string(),
            ActiveRun {
                awaiting_decision: false,
                recording: None,
                token: CancellationToken::new(),
                generation,
                handle: None,
                is_bt: false,
                queue_id: String::new(),
                site_user_agent_rules: None,
                active_identity: None,
            },
        );
        mgr.on_task_done(TaskDone {
            task_id: id.to_string(),
            generation,
            phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
        })
        .await;
    }

    let completed = mgr
        .db
        .load_task_by_id("plain")
        .await
        .expect("load")
        .expect("completed task");
    assert_eq!(
        sink.events()
            .iter()
            .filter(|event| matches!(
                event, EngineEvent::TaskChanged(task)
                    if task.task_id == "plain" && task.status == 3
                        && !task.completed_at.is_empty()
                        && task.completed_at == completed.completed_at
                        && task.file_hash.is_empty()
            ))
            .count(),
        1,
        "publish the terminal row once before publishing its hash"
    );

    let (outcome, folder) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let first = hashes.recv().await.expect("first hash outcome");
        let second = hashes.recv().await.expect("second hash outcome");
        if first.task_id() == "plain" {
            (first, second)
        } else {
            (second, first)
        }
    })
    .await
    .expect("hash jobs finish");
    assert_eq!(outcome.task_id(), "plain");
    let expected = "sha256=2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let publication = mgr.db.lock_reuse_publication().await;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        mgr.commit_file_hash(outcome),
    )
    .await
    .expect("actor can publish a hash while an unrelated publisher holds the gate")
    .expect("commit");
    drop(publication);
    assert_eq!(result.file_hash, expected);
    assert_eq!(result.matches, None);
    let row = |id: &'static str| {
        let db = mgr.db.clone();
        async move { db.load_task_by_id(id).await.expect("load").expect("row") }
    };
    assert_eq!(row("plain").await.file_hash, expected);
    assert_eq!(
        row("verified").await.file_hash,
        "md5=5d41402abc4b2a76b9719d911017c592"
    );
    assert_eq!(row("folder").await.file_hash, "");
    assert_eq!(row("flat-bt").await.file_hash, "");
    for id in ["flat-bt", "dash-pair"] {
        assert!(
            matches!(
                mgr.file_hash_future(
                    id,
                    crate::file_hash::HashAlgorithm::Sha256,
                    expected.strip_prefix("sha256="),
                )
                .await,
                Err(crate::file_hash::FileHashError::NotEligible)
            ),
            "a matching primary file cannot verify the whole download: {id}"
        );
    }
    assert!(
        sink.events().iter().any(|event| matches!(
            event,
            EngineEvent::TaskChanged(task) if task.task_id == "plain" && task.file_hash == expected
        )),
        "recorded hash must be published with the task row"
    );
    assert!(
        sink.events().iter().any(|event| matches!(
            event,
            EngineEvent::TaskChanged(task)
                if task.task_id == "verified"
                    && task.file_hash == "md5=5d41402abc4b2a76b9719d911017c592"
        )),
        "a hash recorded during download must reach clients on completion"
    );
    let checksum = row("verified").await.checksum;
    let job = mgr
        .file_hash_future(
            "verified",
            crate::file_hash::HashAlgorithm::Md5,
            Some("00000000000000000000000000000000"),
        )
        .await
        .expect("start one-shot verification");
    let result = mgr.commit_file_hash(job.await).await.expect("verify");
    assert_eq!(result.matches, Some(false));
    assert_eq!(row("verified").await.checksum, checksum);

    let verified = row("verified").await;
    let path = dir.join(&verified.file_name);
    let (_, version) = crate::file_hash::hash_verified_file(
        &path,
        crate::file_hash::HashAlgorithm::Sha256,
        || false,
    )
    .expect("hash original file");
    let outcome = FileHashOutcome {
        task_id: verified.task_id,
        completed_at: verified.completed_at,
        save_dir: verified.save_dir,
        file_name: verified.file_name,
        expected_hash: None,
        guard: mgr
            .file_hash_jobs
            .begin("verified")
            .expect("register hash job"),
        result: Err(crate::file_hash::FileHashError::Cancelled),
    };
    std::fs::rename(&path, dir.join("original-artifact")).expect("move original artifact");
    std::fs::write(&path, b"world").expect("replace artifact with a same-size file");
    assert_eq!(
        outcome.persist(&mgr.db, path, expected, version).await,
        Err(crate::file_hash::FileHashError::Stale)
    );
    assert_eq!(row("verified").await.file_hash, verified.file_hash);

    // 目录产物在读盘线程里判定：回流 NotEligible，不写回。
    assert_eq!(folder.task_id(), "folder");
    assert_eq!(
        mgr.commit_file_hash(folder).await,
        Err(crate::file_hash::FileHashError::NotEligible)
    );
    assert!(
        hashes.try_recv().is_err(),
        "tasks with a hash record or multiple outputs are not hashed"
    );
    if let Err(error) = std::fs::remove_dir_all(&dir) {
        eprintln!("cleanup {}: {error}", dir.display());
    }
}

#[cfg(feature = "plugins")]
#[tokio::test]
async fn file_hash_rechecks_companions_after_completion_hook() {
    use crate::file_hash::{FileHashError, HashAlgorithm};

    let dir = FiletrackTestDir::new("hash_after_hook");
    let path = dir.0.join("video.bin");
    std::fs::write(&path, b"video").unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    insert_task_at_status(&db, "video", &dir.0.to_string_lossy(), "video.bin", 3).await;
    let manager = sched_manager(&db, 1);
    let writer = db.completion_hook_outputs.protect(path);
    let check = manager
        .file_hash_future("video", HashAlgorithm::Sha256, None)
        .await
        .unwrap();
    tokio::pin!(check);
    assert!(futures_util::poll!(&mut check).is_pending());
    db.add_task_artifact("video", "captions.srt").await.unwrap();
    drop(writer);
    assert!(matches!(
        check.await.result,
        Err(FileHashError::NotEligible)
    ));
    assert!(
        db.load_task_by_id("video")
            .await
            .unwrap()
            .unwrap()
            .file_hash
            .is_empty()
    );
}

/// 手动计算（`daemon.task.hash`，详情打开即算）与自动计算共用一个闸门：闸门被占用时
/// 不读盘、排队等待；排队期间删除任务即放弃。
#[tokio::test]
async fn manual_file_hash_waits_for_the_shared_gate() {
    let dir = std::env::temp_dir().join(format!("fluxdown-hash-gate-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("fixture dir");
    std::fs::write(dir.join("hello.txt"), b"hello").expect("fixture file");
    let save_dir = dir.to_string_lossy().into_owned();
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    for id in ["a", "b"] {
        db.insert_task(
            id,
            "https://example.com/a",
            "hello.txt",
            &save_dir,
            1,
            5,
            "",
            "",
            "",
            1,
        )
        .await
        .expect("insert task");
        db.update_task_status(id, 3, "").await.expect("complete");
    }
    let mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 3,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.clone(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    let held = mgr
        .file_hash_gate
        .clone()
        .acquire_owned()
        .await
        .expect("gate permit");
    let sha256 = crate::file_hash::HashAlgorithm::Sha256;
    let mut a = Box::pin(
        mgr.file_hash_future("a", sha256, None)
            .await
            .expect("job a"),
    );
    let b = mgr
        .file_hash_future("b", sha256, None)
        .await
        .expect("job b");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), &mut a)
            .await
            .is_err(),
        "a hash must not read the disk while another holds the gate"
    );
    mgr.file_hash_jobs.cancel("b");
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(5), b)
        .await
        .expect("queued job observes cancellation");
    assert!(matches!(
        cancelled.result,
        Err(crate::file_hash::FileHashError::Cancelled)
    ));
    drop(held);
    let done = tokio::time::timeout(std::time::Duration::from_secs(5), a)
        .await
        .expect("hash finishes once the gate frees");
    assert_eq!(
        done.result.as_deref(),
        Ok("sha256=2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
    );
    if let Err(error) = std::fs::remove_dir_all(&dir) {
        eprintln!("cleanup {}: {error}", dir.display());
    }
}

/// #636 回归辅助：构造指定 HTTP 状态码的 reqwest 错误消息（与
/// downloader.rs / segment_coordinator.rs 的同名辅助手法一致）：从合成
/// 响应调用 `error_for_status()` 得到真实 reqwest::Error，再经
/// `DownloadError::Request` 的 Display 得到落库的 `error_message` 原文。
fn make_status_error_message(status: u16) -> String {
    let http_resp = ::reqwest::Response::from(
        ::http::Response::builder()
            .status(status)
            .body("")
            .unwrap_or_else(|_| panic!("failed to build http::Response with status {status}")),
    );
    let err = http_resp.error_for_status().unwrap_err();
    crate::error::DownloadError::Request(err).to_string()
}

#[tokio::test]
async fn preflight_create_checks_active_url_and_actual_draft_folder_independently() {
    let db = Db::connect("sqlite::memory:").await.expect("database");
    let dir = FiletrackTestDir::new("create_preflight");
    let dir = &dir.0;
    let dir_text = dir.to_str().expect("temporary path");
    std::fs::create_dir_all(dir.join("project").join("公告.pdf")).expect("occupied directory");
    db.insert_task(
        "dup",
        "https://example.test/file?token=one#old",
        "公告.pdf",
        dir_text,
        1,
        0,
        "",
        MAIN_QUEUE_ID,
        "",
        2,
    )
    .await
    .expect("paused task");
    let pdf = dir.join("pdf");
    std::fs::create_dir(&pdf).unwrap();
    let route = crate::category_route::CategoryRoute {
        rules: vec![crate::category_route::CategoryRule {
            extensions: vec!["pdf".into()],
            save_dir: pdf.to_str().unwrap().to_owned(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let same = preflight_create(
        &db,
        "https://example.test/file?token=one#new",
        dir_text,
        "project/公告.pdf",
        "",
        Some(&route),
    )
    .await
    .expect("same draft");
    let distinct = preflight_create(
        &db,
        "https://example.test/file?token=two",
        dir_text,
        "公告.pdf",
        "",
        None,
    )
    .await
    .expect("new draft in another folder");
    let unknown = preflight_create(
        &db,
        "https://example.test/file?token=one",
        dir_text,
        "",
        "",
        None,
    )
    .await
    .expect("unnamed draft");
    db.update_task_status("dup", 3, "")
        .await
        .expect("complete existing task");
    let completed = preflight_create(
        &db,
        "https://example.test/file?token=one",
        dir_text,
        "project/公告.pdf",
        "",
        None,
    )
    .await
    .expect("completed task");
    std::fs::write(dir.join("公告.pdf"), b"existing").expect("occupied file");
    let file = preflight_create(
        &db,
        "https://example.test/file",
        dir_text,
        "公告.pdf",
        "",
        None,
    )
    .await
    .expect("file conflict");
    assert_eq!(file, (false, Some(true)));
    assert_eq!(same, (true, Some(true)));
    assert_eq!(distinct, (false, Some(false)));
    assert_eq!(unknown, (true, None));
    assert_eq!(completed, (false, Some(true)));
    let check = || {
        preflight_create(
            &db,
            "https://example.test/file",
            dir_text,
            "公告",
            "scan.pdf",
            Some(&route),
        )
    };
    assert_eq!(check().await.unwrap(), (false, Some(false)));
    std::fs::write(pdf.join("公告.pdf"), b"occupied").unwrap();
    assert_eq!(check().await.unwrap(), (false, Some(true)));
    std::fs::remove_dir(dir.join("project/公告.pdf")).unwrap();
    let nested = preflight_create(
        &db,
        "https://example.test/file",
        dir_text,
        "project/公告.pdf",
        "",
        Some(&route),
    )
    .await
    .unwrap();
    assert_eq!(nested, (false, Some(false)));
}

/// 文件跟踪测试专用的唯一临时目录（防并行测试互相干扰，测后自行清理）。
fn unique_filetrack_test_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "fluxdown_filetrack_test_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

pub(super) struct FiletrackTestDir(pub(super) PathBuf);

impl FiletrackTestDir {
    pub(super) fn new(tag: &str) -> Self {
        let dir = unique_filetrack_test_dir(tag);
        std::fs::create_dir(&dir).expect("create test directory");
        Self(dir)
    }
}

impl Drop for FiletrackTestDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("remove test directory {}: {error}", self.0.display());
        }
    }
}

#[tokio::test]
async fn probe_artifact_reports_existing_regular_file_as_present() {
    let dir = unique_filetrack_test_dir("probe_file");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let file = dir.join("movie.mp4");
    std::fs::write(&file, b"data").expect("write test file");

    assert_eq!(probe_artifact(&file).await, Some((false, false)));

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// BT 单顶层目录任务的目标路径是目录而非文件；目录存在也必须判定为
/// "未丢失"。
#[tokio::test]
async fn probe_artifact_reports_existing_directory_as_present() {
    let dir = unique_filetrack_test_dir("probe_dir");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let target = dir.join("Torrent Folder");
    std::fs::create_dir_all(&target).expect("create target dir");

    assert_eq!(probe_artifact(&target).await, Some((false, true)));

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// 文件跟踪 e2e 测试用的记录型 sink：原样收集每个 `emit` 的事件，供测试
/// 断言 `scan_missing_files` 触发的 `FileMissingChanged` 的内容与次数。
pub(super) struct RecordingSink {
    events: std::sync::Mutex<Vec<EngineEvent>>,
}

impl RecordingSink {
    pub(super) fn new() -> Self {
        Self {
            events: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub(super) fn events(&self) -> Vec<EngineEvent> {
        self.events.lock().expect("sink mutex poisoned").clone()
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: EngineEvent) {
        self.events.lock().expect("sink mutex poisoned").push(event);
    }
}

/// 文件跟踪测试用的空清理通道发送端：`auto_delete = false` 的用例不会
/// 触碰它，只是为了填满 `scan_missing_files` 的形参。
fn noop_cleanup_tx() -> mpsc::Sender<Vec<String>> {
    mpsc::channel(8).0
}

/// 插入一个任务并把状态推进到 `status`：`Db::insert_task` 固定以
/// status=0 落库，文件跟踪测试需要 completed(3)/downloading(1) 等具体
/// 状态。
async fn insert_task_at_status(db: &Db, id: &str, save_dir: &str, file_name: &str, status: i32) {
    db.insert_task(
        id,
        "http://example.com/file.bin",
        file_name,
        save_dir,
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task");
    if status != 0 {
        db.update_task_status(id, status, "")
            .await
            .expect("advance task status");
    }
}

#[cfg(feature = "bt")]
async fn insert_flat_delete_test_task(
    db: &Db,
    id: &str,
    save_dir: &str,
    file_name: &str,
    status: i32,
) {
    db.insert_task(
        id,
        "magnet:?xt=urn:btih:0123456789012345678901234567890123456789",
        file_name,
        save_dir,
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();
    db.update_task_status(id, status, "").await.unwrap();
}

#[tokio::test]
async fn paused_remote_revision_does_not_consume_new_version() -> Result<(), crate::error::DbError>
{
    use crate::model::{RssItemInfo, RssSourceInfo};
    use crate::rss::RssDownloadPlan;
    let db = Db::connect("sqlite::memory:").await?;
    db.set_config("dedup_same_url", "true").await?;
    let save_dir = std::env::temp_dir().to_string_lossy().into_owned();
    let mut manager = retention_test_manager(db.clone(), &save_dir);
    let source = RssSourceInfo {
        source_id: "ftp".into(),
        provider_id: crate::subscription_local::FTP.into(),
        provider_config: "{}".into(),
        url: "ftp://example.org/files/".into(),
        save_dir: save_dir.clone(),
        ..Default::default()
    };
    db.insert_rss_source(&source).await?;
    let mut ids = std::collections::HashSet::new();
    for guid in ["revision-one", "revision-two"] {
        let plan = RssDownloadPlan {
            source_id: source.source_id.clone(),
            guid: guid.into(),
            url: "ftp://example.org/files/report.txt".into(),
            save_dir: save_dir.clone(),
            start_paused: true,
            ..Default::default()
        };
        db.insert_rss_items(&[RssItemInfo {
            source_id: source.source_id.clone(),
            guid: guid.into(),
            enclosure_url: plan.url.clone(),
            ..Default::default()
        }])
        .await?;
        assert!(manager.commit_subscription(&source, &plan, None).await);
        let id: String =
            sqlx::query_scalar("SELECT task_id FROM subscription_tasks WHERE version_id=$1")
                .bind(guid)
                .fetch_one(db.pool())
                .await?;
        assert!(ids.insert(id));
    }
    Ok(())
}

fn retention_test_manager(db: Db, save_dir: &str) -> DownloadManager {
    DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.to_owned(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager")
}

/// 等宿主收到宽限到期的唤醒，再按 actor 的做法清理一次。
async fn await_retention_wake(mgr: &mut DownloadManager, rx: &mut mpsc::Receiver<()>) {
    tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("grace wake arrives")
        .expect("wake channel open");
    mgr.purge_requested_completed_records().await;
}

/// 编译期没有 eD2K 后端：ed2k:// 链接（含 thunder 封装）预检命中、建任务被明确
/// 拒绝且不落库，其余协议不受影响。
#[cfg(not(feature = "ed2k"))]
#[tokio::test]
async fn without_ed2k_backend_rejects_ed2k_tasks() {
    const ED2K: &str = "ed2k://|file|a.bin|1024|0123456789ABCDEF0123456789ABCDEF|/";
    assert!(rejects_unsupported_protocol(ED2K));
    assert!(rejects_unsupported_protocol("  ED2K://|file|a|1|0|/"));
    assert!(!rejects_unsupported_protocol("https://example.com/a.bin"));
    assert!(!rejects_unsupported_protocol(
        "magnet:?xt=urn:btih:da39a3ee5e6b4b0d3255bfef95601890afd80709"
    ));
    assert_eq!(
        CreateRejection::UnsupportedProtocol.to_string(),
        UNSUPPORTED_PROTOCOL_MESSAGE
    );

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let temp_dir = std::env::temp_dir();
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: temp_dir.to_string_lossy().into_owned(),
            app_data_dir: temp_dir.to_string_lossy().into_owned(),
            data_dir: temp_dir.clone(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    let ed2k = NewTaskSpec {
        url: ED2K.to_string(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        start_paused: true,
        ..Default::default()
    };
    assert!(mgr.create_task(ed2k).await.is_none(), "ed2k 任务必须被拒绝");
    assert!(
        mgr.db
            .load_all_tasks()
            .await
            .expect("load tasks")
            .is_empty(),
        "被拒绝的 ed2k 任务不得落库"
    );
}

/// 重建进行中时等旧会话关停并收尾，相当于事件循环处理一次回流。
#[cfg(feature = "bt")]
pub(in crate::download_manager) async fn settle_bt_rebuild(mgr: &mut DownloadManager) {
    if mgr.bt_rebuild.is_none() {
        return;
    }
    let released = mgr
        .bt_released_rx
        .as_mut()
        .expect("rebuild receiver")
        .recv()
        .await
        .expect("old session released");
    mgr.finish_bt_rebuild(released).await;
}

#[cfg(feature = "bt")]
pub(super) fn bt_test_config(port: u16) -> BtConfig {
    BtConfig {
        enabled: true,
        enable_dht: false,
        enable_upnp: false,
        enable_utp: false,
        port_start: port,
        port_end: port,
        ..Default::default()
    }
}

#[cfg(feature = "bt")]
pub(super) fn bt_test_manager(db: Db, work: &std::path::Path, config: BtConfig) -> DownloadManager {
    DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: work.to_string_lossy().into_owned(),
            app_data_dir: work.to_string_lossy().into_owned(),
            data_dir: work.to_path_buf(),
            bt_config: config,
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager")
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn live_bt_download_cap_invalidates_only_download_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    db.insert_task(
        "bt",
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
        "a",
        ".",
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();
    let manager = bt_test_manager(db.clone(), dir.path(), bt_test_config(0));
    let observe = || crate::speed_history::observe(&db, "bt", true, 12, std::time::Instant::now());
    let initial = observe().await;
    assert!(
        manager
            .set_task_bt_limits("bt", None, Some(100))
            .await
            .unwrap()
    );
    assert_eq!(initial, observe().await);
    assert!(
        manager
            .set_task_bt_limits("bt", Some(200), None)
            .await
            .unwrap()
    );
    assert_ne!(initial, observe().await);
}

#[cfg(feature = "bt")]
fn bt_test_dir(tag: &str) -> (std::path::PathBuf, u16) {
    let work = std::env::temp_dir().join(format!(
        "fluxdown_bt_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).expect("create work dir");
    let port = std::net::TcpListener::bind(("0.0.0.0", 0))
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port();
    (work, port)
}

/// 永不答复的 BT 文件选择宿主（等价于 daemon 关闭「自动选择默认项」后的无截止等待）；
/// 记下询问时刻与询问 future 是否被丢弃（daemon 据此撤销待选项）。
#[cfg(feature = "bt")]
#[derive(Default)]
struct NeverAnsweringSelection {
    asked: tokio::sync::Notify,
    withdrawn: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(feature = "bt")]
struct WithdrawOnDrop(Arc<std::sync::atomic::AtomicBool>);

#[cfg(feature = "bt")]
impl Drop for WithdrawOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(feature = "bt")]
#[async_trait::async_trait]
impl crate::selection::HostSelection for NeverAnsweringSelection {
    async fn select_hls_quality(
        &self,
        _: &str,
        _: &[crate::model::HlsQualityOption],
        _: std::time::Duration,
    ) -> crate::selection::SelectionOutcome<i32> {
        panic!("BT fixture must not request HLS selection");
    }

    async fn select_bt_files(
        &self,
        _: &str,
        _: &[crate::model::BtFileEntry],
        _: &str,
        _: Option<std::time::Duration>,
    ) -> crate::selection::SelectionOutcome<crate::selection::BtFileChoice> {
        let _withdraw = WithdrawOnDrop(self.withdrawn.clone());
        self.asked.notify_one();
        std::future::pending().await
    }

    async fn select_resolve_variant(
        &self,
        _: &str,
        _: &[crate::model::ResolveVariantOption],
        _: i32,
        _: std::time::Duration,
    ) -> crate::selection::SelectionOutcome<i32> {
        panic!("BT fixture must not request variant selection");
    }

    fn provide_hls_selection(&self, _: &str, _: i32) {
        panic!("BT fixture does not accept HLS answers");
    }

    fn provide_bt_selection(&self, _: &str, _: Vec<i32>) {
        panic!("BT fixture never receives answers");
    }

    fn provide_variant_selection(&self, _: &str, _: i32) {
        panic!("BT fixture does not accept variant answers");
    }
}

#[cfg(feature = "bt")]
async fn exercise_web_seed_status(fixture: &str, enable_webseed: bool) {
    use crate::bt_config::MAX_WEB_SEEDS;
    use crate::bt_status::WebSeedState;

    let (work, port) = bt_test_dir(fixture);
    let file = work.join("payload.bin");
    std::fs::write(&file, b"web seed fixture").expect("payload");
    let torrent = librqbit::create_torrent(
        &file,
        Default::default(),
        &librqbit::spawn_utils::BlockingSpawner::new(1),
    )
    .await
    .expect("create torrent")
    .as_bytes()
    .expect("torrent bytes");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    // The manager hasn't received metadata; its declared-URL check has no
    // visibility into the sources of the handle that is about to publish.
    let id = "magnet-task";
    db.insert_task(
        id,
        "magnet:?xt=urn:btih:def7006974f228ca39c44c806a0fb839a0469c97",
        "payload.bin",
        &work.to_string_lossy(),
        2,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task");
    let pending = "http://127.0.0.1:1/pending";
    let rejected = "http://127.0.0.1:1/rejected";
    let config = bt_test_config(port);
    let mut mgr = bt_test_manager(
        db,
        &work,
        BtConfig {
            enable_webseed: false,
            ..config.clone()
        },
    );
    mgr.add_bt_web_seed(id, pending)
        .await
        .expect("save source before session creation");
    let status = mgr.bt_status(id).await.expect("disabled status");
    assert!(matches!(
        status.web_seeds.as_slice(),
        [seed] if seed.url == pending && seed.state == WebSeedState::Disabled
    ));
    if enable_webseed {
        mgr.set_bt_config(config.clone());
        let status = mgr.bt_status(id).await.expect("pending status");
        assert!(matches!(
            status.web_seeds.as_slice(),
            [seed] if seed.url == pending && seed.state == WebSeedState::Pending
        ));
    }
    mgr.ensure_bt_session().await.expect("BT session");
    let bt = mgr.bt_session.clone().expect("live session");
    if enable_webseed {
        mgr.add_bt_web_seed(id, pending)
            .await
            .expect("duplicate source in fresh session");
        let mut registered = librqbit::AddTorrentOptions::default();
        bt.apply_task_options(id, &mut registered).await;
        assert!(matches!(
            registered.web_seeds.as_deref(),
            Some([url]) if url == pending
        ));
    }
    let mut opts = librqbit::AddTorrentOptions {
        paused: true,
        output_folder: Some(work.join("download").to_string_lossy().into_owned()),
        web_seeds: enable_webseed.then(|| {
            (0..MAX_WEB_SEEDS)
                .map(|index| format!("http://127.0.0.1:1/source-{index}"))
                .collect()
        }),
        ..Default::default()
    };
    if !enable_webseed {
        mgr.register_bt_web_seeds(&bt, id).await;
        bt.apply_task_options(id, &mut opts).await;
    }
    let response = bt
        .session()
        .add_torrent(librqbit::AddTorrent::from_bytes(torrent), Some(opts))
        .await
        .expect("add torrent to rqbit");
    let librqbit::AddTorrentResponse::Added(_, handle) = response else {
        panic!("expected a fresh torrent");
    };

    if !enable_webseed {
        // rqbit retains the URL but disables its worker. Check the actual
        // handle before publication can replay the saved URL.
        assert!(matches!(
            handle.web_seeds().as_slice(),
            [seed] if seed.url == pending && seed.state == librqbit::WebSeedState::Disabled
        ));
    }
    bt.store_handle(id, handle).await;
    if enable_webseed {
        let error = mgr
            .add_bt_web_seed(id, rejected)
            .await
            .expect_err("full handle must reject a new source");
        assert!(matches!(
            error,
            crate::bt_task_files::BtTaskOpError::InvalidArgument(message)
                if message == format!("a torrent can have at most {MAX_WEB_SEEDS} web seeds")
        ));
        assert_eq!(
            mgr.db.task_web_seeds(id).await.expect("stored sources"),
            [pending]
        );
        let status = mgr.bt_status(id).await.expect("published status");
        assert_eq!(status.web_seeds.len(), MAX_WEB_SEEDS + 1);
        assert!(
            status
                .web_seeds
                .iter()
                .any(|seed| seed.url == pending && seed.state == WebSeedState::Rejected)
        );
        assert!(!status.web_seeds.iter().any(|seed| seed.url == rejected));
    } else {
        for requested_enabled in [false, true] {
            // Changing the requested setting does not rebuild this session.
            mgr.set_bt_config(BtConfig {
                enable_webseed: requested_enabled,
                ..config.clone()
            });
            let status = mgr.bt_status(id).await.expect("published disabled status");
            assert!(matches!(
                status.web_seeds.as_slice(),
                [seed] if seed.url == pending && seed.state == WebSeedState::Disabled
            ));
        }
    }
    mgr.shutdown().await;
    drop(bt);
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT web seed test directory cleanup skipped");
    }
}

/// 调度测试用管理器：全局并发 `max_concurrent`，其余默认。
fn sched_manager(db: &Db, max_concurrent: usize) -> DownloadManager {
    sched_manager_with_sink(db, max_concurrent, Arc::new(RecordingSink::new()))
}

fn sched_manager_with_sink(
    db: &Db,
    max_concurrent: usize,
    sink: Arc<dyn EventSink>,
) -> DownloadManager {
    DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: "/tmp".to_string(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink,
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager")
}

async fn sqlite_fault_fixture(tag: &str) -> (PathBuf, Db, sqlx::SqlitePool) {
    let dir = unique_filetrack_test_dir(tag);
    std::fs::create_dir_all(&dir).expect("create fault test directory");
    let url = crate::db::sqlite_url(&dir.join("tasks.db"));
    let db = Db::connect(&url).await.expect("connect fault database");
    let injector = sqlx::SqlitePool::connect(&url)
        .await
        .expect("connect fault injector");
    (dir, db, injector)
}

#[tokio::test]
async fn task_snapshot_read_failure_does_not_publish_false_empty_snapshot() {
    let (dir, db, injector) = sqlite_fault_fixture("snapshot_read_failure").await;
    insert_task_at_status(&db, "preserved-task", &dir.to_string_lossy(), "file.bin", 2).await;
    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());
    manager.startup_reset_done = true;
    sqlx::query("ALTER TABLE tasks RENAME TO unavailable_tasks")
        .execute(&injector)
        .await
        .expect("install snapshot read failure");

    manager.load_and_send_all_tasks().await;
    assert!(
        !sink
            .events()
            .iter()
            .any(|event| matches!(event, EngineEvent::TasksSnapshot(_))),
        "database failure must not clear the consumer's existing task list"
    );
    sqlx::query("ALTER TABLE unavailable_tasks RENAME TO tasks")
        .execute(&injector)
        .await
        .expect("restore task table");
    manager.load_and_send_all_tasks().await;
    assert!(sink.events().iter().any(|event| {
        match event {
            EngineEvent::TasksSnapshot(tasks) => tasks
                .iter()
                .any(|task| task.task_id == "preserved-task" && task.status == 2),
            _ => false,
        }
    }));

    drop(manager);
    injector.close().await;
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning(
            "download-manager-test",
            "remove snapshot failure fixture",
            &error,
        );
    }
}

#[tokio::test]
async fn create_persist_failure_rolls_back_whole_batch_and_publishes_nothing() {
    let (dir, db, injector) = sqlite_fault_fixture("create_failure").await;
    sqlx::query("CREATE TRIGGER reject_context BEFORE INSERT ON tasks WHEN NEW.cookies = 'session=secret' BEGIN SELECT RAISE(FAIL, 'context write rejected'); END")
            .execute(&injector).await.expect("install context failure");
    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());
    let spec = |name: &str, cookies: &str| NewTaskSpec {
        url: format!("http://127.0.0.1:1/{name}"),
        save_dir: dir.to_string_lossy().into_owned(),
        file_name: name.to_string(),
        cookies: cookies.to_string(),
        start_paused: true,
        ..Default::default()
    };
    let created = manager
        .create_task(spec("file.bin", "session=secret"))
        .await;
    assert!(
        created.is_none(),
        "failed persistence must not create a task"
    );
    let batch = manager
        .create_tasks_batch(
            "failing-batch",
            vec![spec("ok.bin", ""), spec("bad.bin", "session=secret")],
        )
        .await;
    assert!(batch.is_err(), "one failing row fails the whole batch");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
        .fetch_one(&injector)
        .await
        .expect("count tasks");
    assert_eq!(rows, 0, "the batch transaction must roll back every row");
    let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_create_batches")
        .fetch_one(&injector)
        .await
        .expect("count batch records");
    assert_eq!(records, 0, "a failed batch must stay retryable");
    assert!(manager.queue.pending.is_empty());
    assert!(manager.runs.is_idle());
    assert!(!sink.events().iter().any(|event| matches!(
        event,
        EngineEvent::TaskChanged(_)
            | EngineEvent::TasksChanged(_)
            | EngineEvent::TaskProgress { .. }
            | EngineEvent::TaskQueueChanged { .. }
    )));
    drop(manager);
    injector.close().await;
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning(
            "download-manager-test",
            "remove creation failure fixture",
            &error,
        );
    }
}

/// 取出 sink 里收到的全部 `TaskNotice`（按到达顺序）。
fn collected_notices(sink: &RecordingSink) -> Vec<crate::model::TaskNotice> {
    sink.events()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::TaskNotice(notice) => Some(notice),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn task_event_helper_emits_notice_with_unique_ids_and_keeps_webhook_return() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mgr = sched_manager_with_sink(&db, 1, sink.clone());
    insert_task_at_status(&db, "t-done", "/tmp", "done.bin", 3).await;
    insert_task_at_status(&db, "t-fail", "/tmp", "fail.bin", 4).await;
    let done = db
        .load_task_by_id("t-done")
        .await
        .expect("load")
        .expect("task");
    let failed = db
        .load_task_by_id("t-fail")
        .await
        .expect("load")
        .expect("task");
    use crate::model::WebhookEventKind as Kind;
    let before = chrono::Utc::now().timestamp_millis();
    // 没有任何端点订阅时 webhook.emit 返回 0（simulate 依赖该语义），helper 原样透传。
    assert_eq!(
        mgr.emit_task_event(mgr.webhook_event_from_task(Kind::TaskCompleted, &done)),
        0
    );
    assert_eq!(
        mgr.emit_task_event(mgr.webhook_event_from_task(Kind::TaskFailed, &failed)),
        0
    );
    let notices = collected_notices(&sink);
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0].event, "task.completed");
    assert_eq!(notices[1].event, "task.failed");
    assert_ne!(notices[0].delivery_id, notices[1].delivery_id);
    assert!(uuid::Uuid::parse_str(&notices[0].delivery_id).is_ok());
    assert!(notices[0].timestamp_ms >= before);
    let task = notices[0].task.as_ref().expect("task snapshot");
    assert_eq!(task.id, "t-done");
    assert_eq!(task.file_name, "done.bin");
    assert_eq!(task.status, 3);
}

#[tokio::test]
async fn lifecycle_trigger_points_emit_task_notice() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 1, sink.clone());

    // task.created：建任务即发。
    let id = mgr
        .create_task(NewTaskSpec {
            url: "http://127.0.0.1:1/file.bin".to_string(),
            save_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            file_name: "file.bin".to_string(),
            start_paused: true,
            ..Default::default()
        })
        .await
        .expect("create paused task");
    let notices = collected_notices(&sink);
    assert_eq!(notices.len(), 1, "created 应恰好一条");
    assert_eq!(notices[0].event, "task.created");
    assert_eq!(
        notices[0].task.as_ref().map(|t| t.id.as_str()),
        Some(id.as_str())
    );

    // task.paused：读回任务行后发。
    mgr.emit_paused_webhook(&id).await;
    let notices = collected_notices(&sink);
    assert_eq!(
        notices.last().map(|n| n.event.as_str()),
        Some("task.paused")
    );

    // queue.drained：占用 → 空的边沿触发，无任务快照。
    mgr.queue.occupy("default");
    mgr.sync_queue_occupancy();
    let notices = collected_notices(&sink);
    let drained = notices.last().expect("drained notice");
    assert_eq!(drained.event, "queue.drained");
    assert_eq!(drained.queue_id, "default");
    assert!(drained.task.is_none());
}

/// 浏览器独有的链接（blob:）继续时直接失败，不会自动重试：进度帧之后要有最终的任务行与失败通知。
#[tokio::test]
async fn resuming_a_browser_only_task_reports_a_final_failure()
-> Result<(), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 1, sink.clone());
    db.insert_task(
        "blob",
        "blob:https://example.com/1",
        "a.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await?;
    db.update_task_status("blob", 2, "").await?;

    mgr.resume_task("blob").await;

    let reported: Vec<&str> = sink
        .events()
        .iter()
        .filter_map(|event| match event {
            EngineEvent::TaskProgress { status: 4, .. } => Some("progress"),
            EngineEvent::TaskChanged(task) if task.status == 4 => Some("row"),
            EngineEvent::TaskNotice(notice) if notice.event == "task.failed" => Some("notice"),
            _ => None,
        })
        .collect();
    assert_eq!(reported, ["progress", "row", "notice"]);
    Ok(())
}

/// `task.started`（真实建任务即启动）与 `task.completed` / `task.failed`（`on_task_done`
/// 终态点）都经同一个 helper 发出 `TaskNotice`。
#[tokio::test]
async fn started_completed_and_failed_trigger_points_emit_task_notice() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 1, sink.clone());
    mgr.set_max_auto_retries(0);

    // task.started：未暂停的新任务在派发时发出（紧随 task.created）。
    let id = mgr
        .create_task(NewTaskSpec {
            url: "http://127.0.0.1:1/never.bin".to_string(),
            save_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            file_name: "never.bin".to_string(),
            ..Default::default()
        })
        .await
        .expect("create task");
    let kinds: Vec<String> = collected_notices(&sink)
        .into_iter()
        .filter(|n| n.task.as_ref().is_some_and(|t| t.id == id))
        .map(|n| n.event)
        .collect();
    assert_eq!(kinds, ["task.created", "task.started"]);

    // task.completed / task.failed：on_task_done 的终态点（失败仅在放弃重试后发出）。
    for (task_id, status, expected) in [
        ("done-ok", 3, "task.completed"),
        ("done-bad", 4, "task.failed"),
    ] {
        insert_task_at_status(&db, task_id, "/tmp", "x.bin", status).await;
        mgr.runs.insert_active(
            task_id.to_string(),
            ActiveRun {
                awaiting_decision: false,
                site_user_agent_rules: None,
                active_identity: None,
                recording: None,
                token: CancellationToken::new(),
                generation: 3,
                handle: None,
                is_bt: false,
                queue_id: String::new(),
            },
        );
        mgr.on_task_done(TaskDone {
            task_id: task_id.to_string(),
            generation: 3,
            phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
        })
        .await;
        let events = sink.events();
        let (index, notice) = events
            .iter()
            .enumerate()
            .find_map(|(index, event)| match event {
                EngineEvent::TaskNotice(notice)
                    if notice.event == expected
                        && notice.task.as_ref().is_some_and(|t| t.id == task_id) =>
                {
                    Some((index, notice))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{expected} notice for {task_id}"));
        assert_eq!(notice.task.as_ref().map(|t| t.status), Some(status));
        assert!(events[..index].iter().any(|event| matches!(
            event,
            EngineEvent::TaskChanged(row) if row.task_id == task_id && row.status == status
        )));
    }
}

/// 在 `queue_id` 队列上插一条占位活跃任务（只用于驱动占用集，不起真实下载）。
fn insert_placeholder_active(mgr: &mut DownloadManager, task_id: &str, queue_id: &str) {
    mgr.runs.insert_active(
        task_id.to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            recording: None,
            token: CancellationToken::new(),
            generation: 1,
            handle: None,
            is_bt: false,
            queue_id: queue_id.to_string(),
        },
    );
}

/// 在 `queue_id` 队列里插入一个 paused 任务（指向必然拒绝连接的本地端口）。
async fn insert_paused_task_in_queue(db: &Db, id: &str, queue_id: &str) {
    db.insert_task(
        id,
        "http://127.0.0.1:1/file.bin",
        "file.bin",
        "/tmp",
        1,
        0,
        "",
        queue_id,
        "",
        0,
    )
    .await
    .expect("insert task");
    db.update_task_status(id, 2, "").await.expect("pause task");
}

/// 占一个并发槽的假活跃条目（带一个等待取消的 handle，模拟真实 spawn）。
fn occupy_slot(mgr: &mut DownloadManager, id: &str, generation: u64, queue_id: &str, is_bt: bool) {
    let token = CancellationToken::new();
    let waiter = token.clone();
    let handle = tokio::spawn(async move {
        waiter.cancelled().await;
    });
    mgr.runs.insert_active(
        id.to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            recording: None,
            token,
            generation,
            handle: Some(handle),
            is_bt,
            queue_id: queue_id.to_string(),
        },
    );
}

fn cancel_all_active(mgr: &DownloadManager) {
    for entry in mgr.runs.active_runs() {
        entry.token.cancel();
    }
}

#[cfg(feature = "bt")]
async fn assert_rss_duplicate_cleanup(at_startup: bool) {
    use crate::model::{RssItemInfo, RssItemStatus, RssSourceInfo};
    use crate::rss::RssFetchOutcome;
    use crate::subscription::{ParsedFeed, ParsedItem};

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let save_dir = unique_dedup_dir("rss-duplicate-cleanup");
    let save_dir = save_dir.to_str().expect("temporary path is UTF-8");
    insert_task_at_status(&db, "owner", save_dir, "original.bin", 2).await;
    insert_task_at_status(&db, "placeholder", save_dir, "duplicate.bin", 4).await;
    let marker = format!("{}owner", bt_downloader::DUPLICATE_TORRENT_MSG_PREFIX);
    db.update_task_status("placeholder", 4, &marker)
        .await
        .expect("mark duplicate");
    db.insert_rss_source(&RssSourceInfo {
        source_id: "feed".into(),
        seeded: true,
        auto_download: true,
        ..Default::default()
    })
    .await
    .expect("insert source");
    db.insert_rss_items(&[RssItemInfo {
        source_id: "feed".into(),
        guid: "episode".into(),
        status: RssItemStatus::Downloaded,
        task_id: "placeholder".into(),
        ..Default::default()
    }])
    .await
    .expect("insert linked RSS item");

    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());
    manager.rss.load().await;
    if at_startup {
        manager.load_and_send_all_tasks().await;
    } else {
        manager.runs.insert_active(
            "placeholder".into(),
            ActiveRun {
                awaiting_decision: false,
                recording: None,
                token: CancellationToken::new(),
                generation: 7,
                handle: None,
                is_bt: true,
                queue_id: String::new(),
                site_user_agent_rules: None,
                active_identity: None,
            },
        );
        manager
            .on_task_done(TaskDone::finished(
                "placeholder".into(),
                7,
                WorkerOutcome::Duplicate {
                    owner_id: "owner".into(),
                },
            ))
            .await;
    }

    let plans = manager
        .rss
        .apply_fetch(RssFetchOutcome {
            source_id: "feed".into(),
            feed: ParsedFeed {
                items: vec![ParsedItem {
                    guid: "episode".into(),
                    enclosure_url: "https://feed.test/episode.torrent".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            error: String::new(),
        })
        .await;
    assert!(
        plans.is_empty(),
        "next fetch must not redispatch the episode"
    );
    let tasks = db.load_all_tasks().await.expect("load surviving tasks");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].task_id, "owner");
    let item = db
        .rss_item("feed", "episode")
        .await
        .expect("load RSS item")
        .expect("keep RSS item");
    assert_eq!(item.status, RssItemStatus::Ignored);
    assert_eq!(item.reason, "duplicate_torrent");
    assert!(item.task_id.is_empty());
    assert!(sink.events().iter().any(|event| matches!(
        event,
        EngineEvent::RssItemsChanged { source_id, items, .. }
            if source_id == "feed"
                && items.iter().any(|item| item.guid == "episode"
                    && item.status == RssItemStatus::Ignored
                    && item.reason == "duplicate_torrent"
                    && item.task_id.is_empty())
    )));
}

/// 新任务第一条事实携带完整持久化字段，队列筛选不再等待全表补帧。
#[tokio::test]
async fn create_task_emits_complete_fact_before_progress() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: "/tmp".to_string(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink.clone(),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    // 占满唯一并发槽：新任务走排队分支，不触发真实下载。
    mgr.runs.insert_active(
        "occupier".to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            recording: None,
            token: CancellationToken::new(),
            generation: 0,
            handle: None,
            is_bt: false,
            queue_id: String::new(),
        },
    );

    let id = mgr
        .create_task(NewTaskSpec {
            url: "http://example.com/file.bin".to_string(),
            save_dir: "/tmp".to_string(),
            file_name: "file.bin".to_string(),
            hint_file_size: 1,
            ..Default::default()
        })
        .await
        .expect("create task");

    let events = sink.events();
    let EngineEvent::TaskChanged(task) = events.first().expect("created event") else {
        panic!("first creation event must be the complete task fact");
    };
    assert_eq!(task.task_id, id);
    assert_eq!(task.queue_id, MAIN_QUEUE_ID);
    assert_eq!(
        task.as_ref(),
        &mgr.db
            .load_task_by_id(&id)
            .await
            .expect("read task")
            .expect("task exists")
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        EngineEvent::TasksSnapshot(_) | EngineEvent::TaskQueueChanged { .. }
    )));
}

#[tokio::test]
async fn directory_correction_follows_in_flight_task_snapshot() {
    let db = Db::connect("sqlite::memory:").await.expect("database");
    let sink = RecordingSink::new();
    insert_task_at_status(&db, "directory", "/tmp", "folder", 3).await;

    let snapshot_order = db.lock_event_order().await;
    let old_tasks = db.load_all_tasks().await.expect("read in-flight snapshot");
    let updates = db
        .update_tasks_directory(vec![TaskDirectoryUpdate {
            task_id: "directory".to_owned(),
            save_dir: "/tmp".to_owned(),
            file_name: "folder".to_owned(),
            is_directory: true,
        }])
        .await
        .expect("commit directory correction");
    let mut correction = std::pin::pin!(emit_directory_updates(&db, &sink, updates));
    assert!(
        futures_util::poll!(&mut correction).is_pending(),
        "the correction must not overtake the in-flight snapshot",
    );

    sink.emit(EngineEvent::TasksSnapshot(old_tasks));
    drop(snapshot_order);
    correction.await;

    let events = sink.events();
    assert!(matches!(
        events.as_slice(),
        [EngineEvent::TasksSnapshot(tasks), EngineEvent::TaskDirectoriesChanged(changes)]
            if matches!(tasks.as_slice(), [task] if !task.is_directory)
                && matches!(changes.as_slice(), [change]
                    if change.task_id == "directory" && change.is_directory)
    ));
}

async fn redownload_test_server(
    late_hls_conflicts: Option<PathBuf>,
    first_request_gate: Option<tokio::sync::oneshot::Receiver<()>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind redownload server");
    let base = format!("http://{}", listener.local_addr().expect("server address"));
    let server = tokio::spawn(async move {
        let mut first_request_gate = first_request_gate;
        loop {
            let (socket, _) = listener.accept().await.expect("accept request");
            let mut stream = BufReader::new(socket);
            let mut request = String::new();
            stream.read_line(&mut request).await.expect("read request");
            if let Some(gate) = first_request_gate.take() {
                gate.await.expect("release first request");
            }
            let head = request.starts_with("HEAD ");
            const VIDEO: &str = r#"<AdaptationSet contentType="video" mimeType="video/mp4">
                    <Representation id="v" bandwidth="100">
                        <SegmentList><SegmentURL media="video"/></SegmentList>
                    </Representation>
                </AdaptationSet>"#;
            const AUDIO: &str = r#"<AdaptationSet contentType="audio" mimeType="audio/mp4">
                    <Representation id="a" bandwidth="100">
                        <SegmentList><SegmentURL media="audio"/></SegmentList>
                    </Representation>
                </AdaptationSet>"#;
            let path = request.split_whitespace().nth(1).expect("request path");
            let manifest;
            let body: &str = match path {
                "/video.mpd" | "/solo.mpd" => {
                    let audio = if path == "/video.mpd" { AUDIO } else { "" };
                    manifest = format!(
                        r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"
                                mediaPresentationDuration="PT1S" minBufferTime="PT1S">
                                <Period duration="PT1S">{VIDEO}{audio}</Period>
                            </MPD>"#
                    );
                    &manifest
                }
                "/video.m3u8" => {
                    "#EXTM3U\n#EXT-X-VERSION:7\n\
                         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"en\",DEFAULT=YES,URI=\"sound.m3u8\"\n\
                         #EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO=\"aud\"\nstream.m3u8\n"
                }
                "/stream.m3u8" | "/encfile?sign=a%2Fb" => {
                    "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n\
                         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\nhls-video\n#EXT-X-ENDLIST\n"
                }
                "/sound.m3u8" => {
                    "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\naudio\n#EXT-X-ENDLIST\n"
                }
                "/init.mp4" => "init",
                "/audio" => "new audio",
                "/hls-video" => {
                    if let Some(dir) = &late_hls_conflicts {
                        std::fs::write(dir.join("video (1).mp4"), b"late video").unwrap();
                        std::fs::write(dir.join("video (1) (1).audio.m4a"), b"late audio").unwrap();
                    }
                    "new video"
                }
                _ => "new video",
            };
            let mut probe = false;
            loop {
                let mut line = String::new();
                let size = stream.read_line(&mut line).await.expect("read header");
                if size == 0 || line == "\r\n" {
                    break;
                }
                let line = line.to_ascii_lowercase();
                if let Some(range) = line.strip_prefix("range:") {
                    assert!(
                        range.trim().starts_with("bytes=0-"),
                        "redownload requested a nonzero resume offset: {range}"
                    );
                    probe = range.trim() == "bytes=0-0";
                }
            }
            let response = if probe && !head {
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\n\
                         Content-Range: bytes 0-0/{}\r\nContent-Length: 1\r\nConnection: close\r\n\r\nn",
                    body.len()
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    if head { "" } else { body }
                )
            };
            if let Err(error) = stream.get_mut().write_all(response.as_bytes()).await {
                tracing::debug!(%error, "redownload probe closed");
            }
        }
    });
    (base, server)
}

#[tokio::test]
async fn first_captured_ua_rejection_uses_configured_global_and_queue_ua() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    const CAPTURED: &str = crate::http_client::DEFAULT_BROWSER_UA;
    const GLOBAL: &str = "Global-UA/1.0";
    const QUEUE: &str = "Queue-UA/1.0";
    for expected in [GLOBAL, QUEUE] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let server = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(socket);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let head = line.starts_with("HEAD ");
                let mut ua = String::new();
                loop {
                    line.clear();
                    let n = stream.read_line(&mut line).await.unwrap();
                    if n == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("user-agent")
                    {
                        ua = value.trim().to_owned();
                    }
                }
                let accepted = ua == expected;
                log.lock().unwrap().push(ua);
                let response = if accepted {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 4\r\nConnection: close\r\n\r\n{}",
                        if head { "" } else { "data" }
                    )
                } else {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                };
                if let Err(error) = stream.get_mut().write_all(response.as_bytes()).await {
                    tracing::debug!(%error, "UA test probe closed");
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        let mut manager = sched_manager(&db, 1);
        manager.load_queues().await;
        manager.set_user_agent(GLOBAL.to_owned()).unwrap();
        if expected == QUEUE {
            manager
                .update_queue(
                    MAIN_QUEUE_ID.to_owned(),
                    "main".into(),
                    0,
                    0,
                    1,
                    String::new(),
                    1,
                    QUEUE.to_owned(),
                )
                .await;
        }
        assert_eq!(manager.resolved_task_ua("", MAIN_QUEUE_ID), expected);
        let id = manager
            .create_task(NewTaskSpec {
                url: format!("http://{addr}/file.bin"),
                file_name: "file.bin".into(),
                save_dir: dir.path().to_string_lossy().into_owned(),
                segments: 1,
                extra_headers: [("User-Agent".into(), CAPTURED.into())].into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut done_rx = manager.take_done_rx().unwrap();
        let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.task_id, id);
        manager.on_task_done(done).await;
        let task = db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(
            task.status,
            3,
            "{}; UA requests: {:?}",
            task.error_message,
            seen.lock().unwrap()
        );
        assert_eq!(
            std::fs::read(dir.path().join(&task.file_name)).unwrap(),
            b"data"
        );
        let (_, _, persisted) = db.load_task_request_context(&id).await.unwrap().unwrap();
        let headers: std::collections::HashMap<String, String> =
            serde_json::from_str(&persisted).unwrap();
        assert!(crate::http_request::selected_user_agent(&headers).is_none());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.first().map(String::as_str), Some(CAPTURED));
        assert!(seen.iter().any(|ua| ua == expected), "{seen:?}");
        assert!(
            seen.iter().all(|ua| ua == CAPTURED || ua == expected),
            "{seen:?}"
        );
        server.abort();
    }
}

#[tokio::test]
async fn captured_hls_preserves_signed_source_and_downloads_segments_after_restore() {
    let (base, server) = redownload_test_server(None, None).await;
    let url = format!("{base}/encfile?sign=a%2Fb");
    for paused in [false, true] {
        let dir = unique_filetrack_test_dir("captured_hls");
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let mut manager = sched_manager(&db, 1);
        let id = manager
            .create_task(NewTaskSpec {
                url: url.clone(),
                file_name: "clip.mp4".into(),
                save_dir: dir.to_string_lossy().into_owned(),
                hint_file_size: 20487,
                hls_hint: true,
                start_paused: paused,
                unattended_selection: true,
                ..Default::default()
            })
            .await
            .unwrap();
        if paused {
            let saved = db.load_task_by_id(&id).await.unwrap().unwrap();
            assert!(saved.hls_hint);
            assert_eq!(saved.total_bytes, 0);
            drop(manager);
            manager = sched_manager(&db, 1);
            manager.resume_task(&id).await;
        }
        let mut done_rx = manager.take_done_rx().unwrap();
        for redownload in [false, true] {
            if redownload {
                manager.clear_task_file(&id).await.unwrap();
                manager.restart_missing_task_file(&id).await.unwrap();
            }
            let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(done.task_id, id);
            manager.on_task_done(done).await;
            let task = db.load_task_by_id(&id).await.unwrap().unwrap();
            assert_eq!(task.status, 3, "{}", task.error_message);
            assert_eq!(task.url, url);
            assert_eq!(task.file_name, "clip.mp4");
            assert_eq!(
                std::fs::read(dir.join(&task.file_name)).unwrap(),
                b"initnew video"
            );
            assert_eq!(task.total_bytes, 13);
        }
        db.update_task_url(&id, &format!("{base}/other"))
            .await
            .unwrap();
        assert!(!db.load_task_by_id(&id).await.unwrap().unwrap().hls_hint);
        std::fs::remove_dir_all(dir).unwrap();
    }
    server.abort();
}

#[tokio::test]
async fn captured_hls_rejects_non_playlist_without_publishing_a_video() {
    let (base, server) = redownload_test_server(None, None).await;
    let dir = unique_filetrack_test_dir("expired_hls");
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let mut done_rx = manager.take_done_rx().unwrap();
    let id = manager
        .create_task(NewTaskSpec {
            url: format!("{base}/encfile?expired"),
            file_name: "clip.mp4".into(),
            save_dir: dir.to_string_lossy().into_owned(),
            hls_hint: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.task_id, id);
    manager.on_task_done(done).await;
    assert_eq!(db.load_task_by_id(&id).await.unwrap().unwrap().status, 4);
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    server.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn fresh_dash_track_pair_avoids_existing_audio_output() {
    let (base, server) = redownload_test_server(None, None).await;
    let dir = unique_filetrack_test_dir("fresh_dash_audio_conflict");
    std::fs::create_dir_all(&dir).expect("create save directory");
    let existing_audio = dir.join("video.audio.m4a");
    std::fs::write(&existing_audio, b"existing audio").expect("seed audio output");
    // Force the two-file fallback regardless of whether system ffmpeg is installed.
    let unusable_ffmpeg = dir.join("unusable-ffmpeg");
    std::fs::write(&unusable_ffmpeg, b"not an executable").expect("ffmpeg fixture");
    let db = Db::connect("sqlite::memory:").await.expect("test database");
    db.set_config(
        crate::components::CONFIG_FFMPEG_PATH,
        &unusable_ffmpeg.to_string_lossy(),
    )
    .await
    .expect("configure ffmpeg");
    let mut manager = sched_manager(&db, 1);
    let mut done_rx = manager.take_done_rx().expect("done receiver");
    let id = manager
        .create_task(NewTaskSpec {
            url: format!("{base}/video"),
            audio_url: Some(format!("{base}/audio")),
            file_name: "video.mp4".to_owned(),
            save_dir: dir.to_string_lossy().into_owned(),
            hint_file_size: 9,
            ..Default::default()
        })
        .await
        .expect("create track pair");
    let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
        .await
        .expect("download timed out")
        .expect("task done");
    assert_eq!(done.task_id, id);
    manager.on_task_done(done).await;
    let task = db
        .load_task_by_id(&id)
        .await
        .expect("load task")
        .expect("task exists");
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(task.file_name, "video (1).mp4");
    assert_eq!(
        std::fs::read(dir.join(&task.file_name)).unwrap(),
        b"new video"
    );
    assert_eq!(
        std::fs::read(dir.join("video (1).audio.m4a")).unwrap(),
        b"new audio"
    );
    assert_eq!(std::fs::read(existing_audio).unwrap(), b"existing audio");
    assert!(!dir.join("video.mp4").exists());
    server.abort();
    std::fs::remove_dir_all(dir).expect("remove test directory");
}

#[tokio::test]
async fn moving_completed_task_reports_source_removed_after_planning() {
    let dir = FiletrackTestDir::new("move_completed_vanished_after_plan");
    let save_dir = dir.0.to_str().unwrap();
    let source = dir.0.join("done.bin");
    let destination = dir.0.join("destination");
    std::fs::write(&source, b"completed").unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    insert_task_at_status(&db, "done", save_dir, "done.bin", 3).await;
    let mut manager = sched_manager(&db, 1);
    let patch = crate::task_edit::storage_move(&db, "done", destination.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let TaskEditStep::Started(relocate) = manager.begin_task_edit(patch).await.unwrap() else {
        panic!("moving a completed task must relocate its files");
    };
    std::fs::remove_file(source).unwrap();

    assert_eq!(
        manager.finish_task_edit(relocate.await).await,
        Err("missing-source-file".into())
    );
    assert!(!destination.join("done.bin").exists());
    let task = db.load_task_by_id("done").await.unwrap().unwrap();
    assert_eq!(task.save_dir, save_dir);
    assert_eq!(task.file_name, "done.bin");
}

#[tokio::test]
async fn editing_completed_video_rolls_back_audio_when_artifact_write_fails() {
    use crate::task_edit::{EditTask, snapshot};

    let dir = FiletrackTestDir::new("edit_completed_audio_rollback");
    let save_dir = dir.0.to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "done";
    insert_task_at_status(&db, id, save_dir, "movie.mp4", 3).await;
    db.record_audio_output(id, "registered.m4a").await.unwrap();
    db.add_task_artifact(id, "registered.m4a").await.unwrap();
    let video = dir.0.join("movie.mp4");
    let audio = dir.0.join("registered.m4a");
    let new_video = dir.0.join("clip.mp4");
    let new_audio = dir.0.join("clip.audio.m4a");
    std::fs::write(&video, b"video").unwrap();
    std::fs::write(&audio, b"audio").unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_artifact_rename BEFORE UPDATE OF file_name ON task_artifacts \
                     BEGIN SELECT RAISE(FAIL, 'artifact rename rejected'); END",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let patch = EditTask {
        task_id: id.to_owned(),
        expected_revision: snapshot(&db, id).await.unwrap().revision,
        file_name: Some("clip.mp4".to_owned()),
        ..Default::default()
    };
    let mut manager = sched_manager(&db, 1);
    let TaskEditStep::Started(relocate) = manager.begin_task_edit(patch).await.unwrap() else {
        panic!("renaming a completed task must relocate its files");
    };
    let outcome = relocate.await;
    assert_eq!(std::fs::read(&new_audio).unwrap(), b"audio");
    let error = manager.finish_task_edit(outcome).await.unwrap_err();
    assert!(error.contains("artifact rename rejected"), "{error}");

    assert_eq!(std::fs::read(video).unwrap(), b"video");
    assert_eq!(std::fs::read(audio).unwrap(), b"audio");
    assert!(!new_video.exists());
    assert!(!new_audio.exists());
    let owned = db.load_cleanup_task(id).await.unwrap().unwrap();
    assert_eq!(owned.file_name, "movie.mp4");
    assert_eq!(owned.audio_output_name, "registered.m4a");
    assert_eq!(
        db.load_task_artifacts(id).await.unwrap(),
        ["registered.m4a"]
    );
}

#[tokio::test]
async fn task_edit_keeps_both_when_only_metadata_changes() {
    use crate::{
        file_exists::ExistsDecision,
        task_edit::{EditTask, snapshot},
    };

    let dir = FiletrackTestDir::new("edit_keep_both");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let id = "keep-both";
    insert_task_at_status(&db, id, dir.0.to_str().unwrap(), "copy (1).bin", 2).await;
    db.set_exists_decision(id, ExistsDecision::Rename.as_db())
        .await
        .unwrap();

    assert!(matches!(
        manager
            .begin_task_edit(EditTask {
                task_id: id.to_owned(),
                expected_revision: snapshot(&db, id).await.unwrap().revision,
                tags: Some(vec!["reviewed".to_owned()]),
                ..Default::default()
            })
            .await
            .unwrap(),
        TaskEditStep::Applied
    ));
    assert_eq!(
        ExistsDecision::from_db(&db.get_exists_decision(id).await.unwrap()),
        ExistsDecision::Rename
    );
}

#[tokio::test]
async fn moving_completed_task_leaves_unowned_partials_at_the_source() {
    let dir = FiletrackTestDir::new("move_completed_with_foreign_partial");
    let save_dir = dir.0.to_str().unwrap();
    let destination = dir.0.join("destination");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let id = "done";
    let name = "movie.mp4";
    insert_task_at_status(&db, id, save_dir, name, 1).await;
    let primary = dir.0.join(name);
    let stale_partial_name = format!("{name}{}", crate::path_guard::TEMP_EXT);
    db.record_http_partial(id, &stale_partial_name)
        .await
        .unwrap();
    db.update_task_progress(id, 8).await.unwrap();
    db.update_task_status(id, 3, "").await.unwrap();
    db.save_audio_url(id, "https://example.com/audio.m4a")
        .await
        .unwrap();
    let sibling = dir.0.join(&stale_partial_name);
    let foreign_audio_name = format!("movie.audio.m4a{}", crate::path_guard::TEMP_EXT);
    let foreign_audio = dir.0.join(&foreign_audio_name);
    let audio_name = "movie-audio.m4a";
    db.record_audio_output(id, audio_name).await.unwrap();
    std::fs::write(&primary, b"finished").unwrap();
    std::fs::write(&sibling, b"unrelated video partial").unwrap();
    std::fs::write(&foreign_audio, b"unrelated audio partial").unwrap();
    std::fs::write(dir.0.join(audio_name), b"owned audio").unwrap();

    let patch = crate::task_edit::storage_move(&db, id, destination.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let TaskEditStep::Started(relocate) = manager.begin_task_edit(patch).await.unwrap() else {
        panic!("moving a completed task must relocate its registered files");
    };
    manager.finish_task_edit(relocate.await).await.unwrap();

    assert_eq!(std::fs::read(destination.join(name)).unwrap(), b"finished");
    assert_eq!(
        std::fs::read(destination.join(audio_name)).unwrap(),
        b"owned audio"
    );
    assert!(!primary.exists());
    assert!(!dir.0.join(audio_name).exists());
    assert_eq!(std::fs::read(sibling).unwrap(), b"unrelated video partial");
    assert_eq!(
        std::fs::read(foreign_audio).unwrap(),
        b"unrelated audio partial"
    );
    assert!(!destination.join(stale_partial_name).exists());
    assert!(!destination.join(foreign_audio_name).exists());
}

async fn assert_paused_pair_path_edit_preserves_checkpoint(relocate: bool) {
    use crate::task_edit::{EditTask, snapshot};

    let dir = unique_filetrack_test_dir("paused_pair_relocation");
    std::fs::create_dir_all(&dir).unwrap();
    let destination = if relocate {
        dir.join("moved")
    } else {
        dir.clone()
    };
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "paused-pair";
    insert_task_at_status(&db, id, &dir.to_string_lossy(), "old.mp4", 2).await;
    db.save_audio_url(id, "https://example.test/audio")
        .await
        .unwrap();
    let video = dir.join("old.mp4");
    let audio_name = "old.audio.m4a.fdownloading";
    std::fs::write(&video, b"raw video").unwrap();
    std::fs::write(dir.join(audio_name), b"keep partial").unwrap();
    db.record_dash_pair_video_output(id, &video, 9, "")
        .await
        .unwrap();
    db.record_audio_partial(id, audio_name).await.unwrap();
    db.record_http_resume_identity(id, "!", false)
        .await
        .unwrap();
    db.insert_segments(id, &[(0, 0, 59)]).await.unwrap();
    db.update_segment_progress(id, 0, 12).await.unwrap();
    db.update_task_progress(id, 21).await.unwrap();

    let mut manager = sched_manager(&db, 1);
    if relocate {
        let original = snapshot(&db, id).await.unwrap();
        let step = manager
            .begin_task_edit(EditTask {
                task_id: id.into(),
                expected_revision: original.revision,
                save_dir: Some(destination.to_string_lossy().into_owned()),
                file_name: Some("new.mp4".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let super::task_properties::TaskEditStep::Started(publish) = step else {
            panic!("paused pair relocation must start immediately");
        };
        manager.finish_task_edit(publish.await).await.unwrap();
    } else {
        manager.rename_task(id, "new.mp4").await.unwrap();
    }

    let moved_video = destination.join("new.mp4");
    let moved_audio = "new.audio.m4a.fdownloading";
    assert!(!video.exists());
    assert!(!dir.join(audio_name).exists());
    assert_eq!(
        std::fs::read(destination.join(moved_audio)).unwrap(),
        b"keep partial"
    );
    assert_eq!(
        db.validated_pair_video_bytes(id, &moved_video)
            .await
            .unwrap(),
        Some(9)
    );
    assert_eq!(db.audio_partial_name(id).await.unwrap(), moved_audio);
    assert_eq!(db.load_segments(id).await.unwrap()[0].downloaded_bytes, 12);
    assert_eq!(
        db.load_task_by_id(id)
            .await
            .unwrap()
            .unwrap()
            .downloaded_bytes,
        21
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn editing_cleared_history_preserves_reused_outputs() {
    use crate::task_edit;

    let dir = unique_filetrack_test_dir("edit_cleared_reused_outputs");
    std::fs::create_dir_all(&dir).unwrap();
    let save_dir = dir.to_string_lossy();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);

    for (history, replacement, status) in [("rename", "completed", 3), ("move", "paused", 2)] {
        let name = format!("{history}.mp4");
        let source = dir.join(&name);
        let audio = crate::output::build_audio_path(&source);
        let artifact_name = format!("{history}.derived");
        let artifact = dir.join(&artifact_name);
        std::fs::write(&source, b"old video").unwrap();
        insert_task_at_status(&db, history, &save_dir, &name, 3).await;
        db.save_audio_url(history, "http://example.com/audio.m4a")
            .await
            .unwrap();
        db.add_task_artifact(history, &artifact_name).await.unwrap();
        manager.clear_task_file(history).await.unwrap();

        insert_task_at_status(&db, replacement, &save_dir, &name, status).await;
        let partial = |path: &Path| {
            PathBuf::from(format!("{}{}", path.display(), crate::path_guard::TEMP_EXT))
        };
        let (video, audio) = if status == 3 {
            (source, audio)
        } else {
            (partial(&source), partial(&audio))
        };
        std::fs::write(&video, b"replacement video").unwrap();
        std::fs::write(&audio, b"replacement audio").unwrap();
        std::fs::write(&artifact, b"replacement artifact").unwrap();

        let (expected_name, expected_dir) = if status == 3 {
            manager.rename_task(history, "renamed.mp4").await.unwrap();
            assert!(!dir.join("renamed.mp4").exists());
            assert!(!dir.join("renamed.audio.m4a").exists());
            ("renamed.mp4", dir.clone())
        } else {
            let destination = dir.join("relocated");
            let patch = task_edit::storage_move(&db, history, &destination.to_string_lossy())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                manager.begin_task_edit(patch).await.unwrap(),
                super::task_properties::TaskEditStep::Applied
            ));
            assert!(!destination.exists());
            (name.as_str(), destination)
        };

        let task = db.load_task_by_id(history).await.unwrap().unwrap();
        assert_eq!(task.file_name, expected_name);
        assert_eq!(Path::new(&task.save_dir), expected_dir.as_path());
        assert_eq!(task.status, 3);
        assert_eq!(task.file_clear_state, FileClearState::Cleared);
        assert_eq!(std::fs::read(video).unwrap(), b"replacement video");
        assert_eq!(std::fs::read(audio).unwrap(), b"replacement audio");
        assert_eq!(std::fs::read(artifact).unwrap(), b"replacement artifact");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn progress_statuses(sink: &RecordingSink) -> Vec<i32> {
    sink.events()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::TaskProgress { status, .. } => Some(status),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn transfer_baselines_bypass_throttling_and_precede_matching_progress() {
    let (tx, rx) = mpsc::channel(8);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    for baseline in [8_000_000, 0, 64 * 1024] {
        tx.send(ProgressUpdate {
            task_id: "reset".into(),
            status: 1,
            downloaded_bytes: baseline,
            download_baseline: Some(baseline),
            ..Default::default()
        })
        .await
        .expect("enqueue authoritative baseline");
    }
    drop(tx);
    progress_reporter(rx, db, sink.clone()).await;
    let relevant: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::TaskTransferBaseline {
                downloaded_bytes, ..
            } => Some((true, downloaded_bytes)),
            EngineEvent::TaskProgress {
                downloaded_bytes, ..
            } => Some((false, downloaded_bytes)),
            _ => None,
        })
        .collect();
    assert_eq!(
        relevant,
        [
            (true, 8_000_000),
            (false, 8_000_000),
            (true, 0),
            (false, 0),
            (true, 64 * 1024),
            (false, 64 * 1024),
        ]
    );
}

#[tokio::test]
async fn next_transfer_baseline_carries_the_previous_raw_window_end() {
    const MIB: i64 = 1024 * 1024;
    let (tx, rx) = mpsc::channel(8);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    for (downloaded_bytes, baseline) in [
        (MIB, true),
        (17 * MIB, false),
        (17 * MIB, true),
        (33 * MIB, false),
        (33 * MIB, true),
    ] {
        tx.send(ProgressUpdate {
            task_id: "range-windows".into(),
            status: 1,
            downloaded_bytes,
            download_baseline: baseline.then_some(downloaded_bytes),
            ..Default::default()
        })
        .await
        .expect("enqueue range boundary");
    }
    drop(tx);
    progress_reporter(rx, db, sink.clone()).await;
    let baselines: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::TaskTransferBaseline {
                downloaded_bytes,
                previous_downloaded_bytes,
                ..
            } => Some((downloaded_bytes, previous_downloaded_bytes)),
            _ => None,
        })
        .collect();
    assert_eq!(
        baselines,
        [
            (MIB, None),
            (17 * MIB, Some(17 * MIB)),
            (33 * MIB, Some(33 * MIB)),
        ]
    );
}

#[tokio::test]
async fn staged_download_accounts_received_bytes_before_restoring_checkpoint() {
    const CHECKPOINT: i64 = 15 * 1024 * 1024;
    const RECEIVED: i64 = 128 * 1024;
    for terminal_status in [2, 4] {
        let (tx, rx) = mpsc::channel(8);
        let db = Db::connect("sqlite::memory:")
            .await
            .expect("connect mem db");
        let sink = Arc::new(RecordingSink::new());
        for (status, downloaded_bytes, download_baseline, transfer_bytes) in [
            (1, CHECKPOINT, Some(CHECKPOINT), None),
            (1, 0, Some(0), Some(0)),
            (1, RECEIVED / 2, None, Some(RECEIVED)),
            (terminal_status, CHECKPOINT, None, None),
        ] {
            tx.send(ProgressUpdate {
                task_id: "staged".into(),
                status,
                downloaded_bytes,
                download_baseline,
                transfer_bytes,
                staged_download: transfer_bytes.is_some(),
                ..Default::default()
            })
            .await
            .expect("enqueue progress");
        }
        drop(tx);
        progress_reporter(rx, db, sink.clone()).await;

        let accounted: Vec<_> = sink
            .events()
            .into_iter()
            .filter_map(|event| match event {
                EngineEvent::TaskTransferred { bytes, .. } => Some((0, bytes)),
                EngineEvent::TaskTransferBaseline {
                    downloaded_bytes,
                    previous_downloaded_bytes,
                    ..
                } => {
                    if downloaded_bytes == CHECKPOINT {
                        assert_eq!(previous_downloaded_bytes, None);
                    }
                    Some((1, downloaded_bytes))
                }
                EngineEvent::TaskProgress {
                    status,
                    downloaded_bytes,
                    ..
                } if status == terminal_status => Some((status, downloaded_bytes)),
                _ => None,
            })
            .collect();
        assert_eq!(
            accounted,
            [
                (1, CHECKPOINT),
                (1, 0),
                (0, RECEIVED),
                (1, CHECKPOINT),
                (terminal_status, CHECKPOINT),
            ],
        );
    }
}

#[tokio::test]
async fn final_verification_sample_flushes_before_returning_to_written_bytes() {
    let (tx, rx) = mpsc::channel(8);
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let sink = Arc::new(RecordingSink::new());
    let handle = tokio::spawn(progress_reporter(rx, db, sink.clone()));
    for (transfer_bytes, end_transfer_measurement) in [(0, false), (9, true)] {
        tx.send(ProgressUpdate {
            task_id: "dash".into(),
            downloaded_bytes: 12,
            status: 1,
            transfer_bytes: Some(transfer_bytes),
            end_transfer_measurement,
            ..Default::default()
        })
        .await
        .unwrap();
    }
    drop(tx);
    handle.await.unwrap();

    let events = sink.events();
    let handoff = events
        .iter()
        .position(|event| matches!(event, EngineEvent::TaskTransferMeasurementEnded { .. }))
        .expect("verification must hand accounting back to the audio download");
    assert!(matches!(
        &events[..handoff],
        [
            ..,
            EngineEvent::TaskTransferred { bytes: 9, .. },
            EngineEvent::TaskProgress {
                downloaded_bytes: 12,
                ..
            }
        ]
    ));
}

/// 落盘字节按段跳变(HLS 整段缓冲后写盘)时,速度与宿主流量都跟随接收字节:
/// 落盘计数不动,速度照样出现;接收增量全部在对应进度帧之前交给宿主,总量守恒,
/// 整段落盘的跳变不再计一次。
#[tokio::test]
async fn received_bytes_drive_speed_and_host_traffic() {
    let (tx, rx) = mpsc::channel(16);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let handle = tokio::spawn(progress_reporter(rx, db, sink.clone()));
    let received = |downloaded_bytes, transfer| ProgressUpdate {
        task_id: "hls".into(),
        status: 1,
        downloaded_bytes,
        transfer_bytes: Some(transfer),
        ..Default::default()
    };
    for (step, transfer) in [0_i64, 200_000, 400_000, 600_000].into_iter().enumerate() {
        if step > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
        tx.send(received(0, transfer))
            .await
            .expect("enqueue received sample");
    }
    tx.send(received(600_000, 600_000))
        .await
        .expect("enqueue segment write");
    tx.send(ProgressUpdate {
        task_id: "hls".into(),
        status: 3,
        downloaded_bytes: 600_000,
        total_bytes: 600_000,
        ..Default::default()
    })
    .await
    .expect("enqueue completion");
    drop(tx);
    handle.await.expect("reporter task");

    let events = sink.events();
    let transferred: i64 = events
        .iter()
        .filter_map(|event| match event {
            EngineEvent::TaskTransferred { bytes, .. } => Some(*bytes),
            _ => None,
        })
        .sum();
    assert_eq!(transferred, 600_000);
    for pair in events.windows(2) {
        if let EngineEvent::TaskTransferred { task_id, .. } = &pair[0] {
            assert!(
                matches!(&pair[1], EngineEvent::TaskProgress { task_id: id, .. } if id == task_id),
                "received bytes must precede their progress frame"
            );
        }
    }
    // 200 KB / 400 ms = 500 KB/s,而落盘计数在测速期间一直是 0。
    let peak = events
        .iter()
        .filter_map(|event| match event {
            EngineEvent::TaskProgress {
                status: 1,
                downloaded_bytes: 0,
                speed,
                ..
            } => Some(*speed),
            _ => None,
        })
        .max()
        .unwrap_or_default();
    assert!((250_000..=1_000_000).contains(&peak), "peak speed {peak}");
}

/// 在途整表快照期间，终态进度帧必须等快照发出后再发：读库早于落库的旧快照
/// 不得排在该任务完成帧之后，否则已完成的行会被回退成「下载中」。
#[tokio::test]
async fn terminal_progress_waits_for_in_flight_snapshot() {
    let (tx, rx) = mpsc::channel(8);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let handle = tokio::spawn(progress_reporter(rx, db.clone(), sink.clone()));

    let in_flight_snapshot = db.lock_event_order().await;
    tx.send(ProgressUpdate {
        task_id: "late".to_owned(),
        status: 3,
        downloaded_bytes: 10,
        total_bytes: 10,
        ..Default::default()
    })
    .await
    .expect("send terminal update");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        progress_statuses(&sink).is_empty(),
        "terminal frame must not overtake an in-flight snapshot"
    );

    drop(in_flight_snapshot);
    drop(tx);
    handle
        .await
        .expect("reporter task must finish once channel closes");
    assert_eq!(progress_statuses(&sink), [3]);
}

/// 活跃态进度帧不取顺序门：快照持门期间下载进度不得被阻塞。
#[tokio::test]
async fn active_progress_does_not_wait_for_snapshot() {
    let (tx, rx) = mpsc::channel(8);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let handle = tokio::spawn(progress_reporter(rx, db.clone(), sink.clone()));

    let in_flight_snapshot = db.lock_event_order().await;
    tx.send(ProgressUpdate {
        task_id: "live".to_owned(),
        status: 1,
        downloaded_bytes: 5,
        total_bytes: 10,
        ..Default::default()
    })
    .await
    .expect("send active update");
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("active frame must not wait for the snapshot gate")
        .expect("reporter task must finish once channel closes");
    assert_eq!(progress_statuses(&sink), [1]);
    drop(in_flight_snapshot);
}

/// 整表快照「读库 + 发出」必须在持门期间进行，与终态帧互斥。
#[tokio::test]
async fn tasks_snapshot_holds_event_order_gate() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let manager = sched_manager_with_sink(&db, 1, sink.clone());

    let terminal_frame = db.lock_event_order().await;
    let blocked = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        manager.send_tasks_snapshot(),
    )
    .await;
    assert!(blocked.is_err(), "snapshot must wait for the gate holder");
    assert!(sink.events().is_empty());

    drop(terminal_frame);
    manager.send_tasks_snapshot().await;
    assert!(
        sink.events()
            .iter()
            .any(|event| matches!(event, EngineEvent::TasksSnapshot(_)))
    );
}

#[tokio::test]
async fn progress_reporter_terminal_clears_only_observed_activity_and_keeps_ranges() {
    let (tx, rx) = mpsc::channel(8);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let handle = tokio::spawn(progress_reporter(rx, db, sink.clone()));
    let segment = crate::model::TaskSegment {
        index: 0,
        start_byte: 0,
        end_byte: 99,
        downloaded_bytes: 20,
        active: Some(true),
    };
    tx.send(ProgressUpdate {
        task_id: "range".to_owned(),
        status: 1,
        downloaded_bytes: 20,
        total_bytes: 100,
        runtime: Some(TaskRuntime {
            task_id: "range".to_owned(),
            sampled_at_ms: 1,
            sample_sequence: crate::transfer_activity::next_sample_sequence(),
            active_transfers: Some(1),
            connected_peers: None,
            parallelism_limit: Some(8),
            total_bytes: 100,
            segments: vec![segment],
            source_bytes: None,
            recording: None,
            hls_fragments: None,
            ..Default::default()
        }),
        ..Default::default()
    })
    .await
    .expect("send live sample");
    tx.send(ProgressUpdate {
        task_id: "range".to_owned(),
        status: 2,
        downloaded_bytes: 20,
        total_bytes: 100,
        ..Default::default()
    })
    .await
    .expect("send pause");
    drop(tx);
    handle.await.expect("reporter finished");
    let samples: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            EngineEvent::TaskRuntimeChanged(runtime) => Some(runtime),
            _ => None,
        })
        .collect();
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0].active_transfers, Some(1));
    assert_eq!(samples[1].active_transfers, Some(0));
    assert!(samples[1].sample_sequence > samples[0].sample_sequence);
    assert_eq!(samples[1].segments[0].active, Some(false));
    assert_eq!(samples[1].segments[0].downloaded_bytes, 20);
    assert_eq!(
        (
            samples[1].segments[0].start_byte,
            samples[1].segments[0].end_byte
        ),
        (0, 99)
    );
}

// -----------------------------------------------------------------------
// 队列定时调度：HH:MM 解析与边沿判定
// -----------------------------------------------------------------------

fn sched_queue(id: &str, running: bool, start: &str, stop: &str, days: i32) -> QueueInfo {
    QueueInfo {
        queue_id: id.to_string(),
        name: id.to_string(),
        speed_limit_kbps: 0,
        upload_limit_kbps: 0,
        max_concurrent: 0,
        default_save_dir: String::new(),
        position: 0,
        default_segments: 0,
        default_user_agent: String::new(),
        is_running: running,
        schedule_enabled: true,
        schedule_start: start.to_string(),
        schedule_stop: stop.to_string(),
        schedule_days: days,
    }
}

#[test]
fn parse_hhmm_accepts_valid_and_rejects_garbage() {
    assert_eq!(parse_hhmm("00:00"), Some(0));
    assert_eq!(parse_hhmm("8:05"), Some(485));
    assert_eq!(parse_hhmm("23:59"), Some(1439));
    assert_eq!(parse_hhmm("24:00"), None);
    assert_eq!(parse_hhmm("12:60"), None);
    assert_eq!(parse_hhmm(""), None);
    assert_eq!(parse_hhmm("abc"), None);
    assert_eq!(parse_hhmm("12-30"), None);
}

/// 跨午夜窗口（23:00-07:00）：凌晨 01:00 重启/唤醒必须补触发昨日启动边沿，
/// 且记账为昨天——今晚 23:00 的正常启动不能被占掉。
#[test]
fn overnight_window_catches_up_yesterdays_start_after_midnight() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 7, 16).unwrap_or_default();
    let yesterday = today.pred_opt().unwrap_or_default();
    let queues = [sched_queue("q", true, "23:00", "07:00", 0x7f)];
    let mut fired = HashMap::new();

    let (passed, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 60);
    assert_eq!(actions, vec![("q".to_string(), true)]);
    for (k, d) in passed {
        assert_eq!(d, yesterday);
        fired.insert(k, d);
    }

    // 同一凌晨再 tick：不重复触发。
    let (_, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 90);
    assert!(actions.is_empty());

    // 当晚 23:00：今天的启动边沿仍正常触发。
    let (_, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 23 * 60);
    assert_eq!(actions, vec![("q".to_string(), true)]);

    // 昨天不在生效日掩码内（仅 bit1 生效，今天是 bit1）→ 不补触发。
    let only_today = [sched_queue("q", true, "23:00", "07:00", 0b000_0010)];
    let (_, actions) = due_schedule_actions(only_today.iter(), &HashMap::new(), today, 1 << 1, 60);
    assert!(actions.is_empty());
}

// -----------------------------------------------------------------------
// decide_bt_session_release — 暂停任务保活宽限
// -----------------------------------------------------------------------

#[cfg(feature = "bt")]
const GRACE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

#[cfg(feature = "bt")]
fn paused_only() -> BtSessionHolds {
    BtSessionHolds {
        paused_incomplete: true,
        ..BtSessionHolds::default()
    }
}
