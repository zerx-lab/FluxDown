mod completion;
mod deletion;
mod relocation;
mod selection;
mod session;
mod verify;
use super::BtDisplayProgress;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

fn completion_files(paths: &[&str]) -> Vec<crate::bt_downloader::completion::CompletionFileSpec> {
    paths
        .iter()
        .map(
            |path| crate::bt_downloader::completion::CompletionFileSpec {
                relative_path: std::path::PathBuf::from(path),
                len: 1,
            },
        )
        .collect()
}

fn completion_files_with_len(
    paths: &[(&str, u64)],
) -> Vec<crate::bt_downloader::completion::CompletionFileSpec> {
    paths
        .iter()
        .map(
            |(path, len)| crate::bt_downloader::completion::CompletionFileSpec {
                relative_path: std::path::PathBuf::from(path),
                len: *len,
            },
        )
        .collect()
}

/// 私有标记（BEP 27）只认 info 字典里的 `private = 1`；据此决定是否追加会话 tracker。
#[test]
fn private_flag_is_read_from_the_info_dictionary() {
    let torrent = |private: &str| {
        format!(
            "d8:announce22:http://t.example/annou4:infod6:lengthi16384e4:name1:a\
                 12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAA{private}ee"
        )
        .into_bytes()
    };
    assert!(super::torrent_is_private(&torrent("7:privatei1e")));
    assert!(!super::torrent_is_private(&torrent("7:privatei0e")));
    assert!(!super::torrent_is_private(&torrent("")));
    assert!(!super::torrent_is_private(b"not a torrent"));
}
#[test]
fn bt_mse_mode_parses_supported_values_without_allocating() {
    assert_eq!(
        super::BtMseMode::from("disabled"),
        super::BtMseMode::Disabled
    );
    assert_eq!(super::BtMseMode::from(" FORCED "), super::BtMseMode::Forced);
    assert_eq!(super::BtMseMode::from("Enabled"), super::BtMseMode::Enabled);
    assert_eq!(super::BtMseMode::from("invalid"), super::BtMseMode::Enabled);
    assert_eq!(super::BtMseMode::default(), super::BtMseMode::Enabled);
}

// -------------------------------------------------------------------------
// 种子文件路径校验 / 元数据窗口暂停意图。
// -------------------------------------------------------------------------

#[test]
fn torrent_path_guard_rejects_non_normal_components() {
    use std::path::Path;
    assert!(crate::bt_types::torrent_relative_path_is_safe(
        Path::new("a/b.txt"),
        false
    ));
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new("../a"),
        false
    ));
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new("a/../b"),
        false
    ));
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new("/etc/x"),
        false
    ));
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new(""),
        false
    ));
}

#[test]
fn torrent_path_guard_windows_rules_reject_drive_and_reserved() {
    use std::path::Path;
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new("C:evil/x"),
        true
    ));
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new("dir/a:stream"),
        true
    ));
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new("dir/NUL.txt"),
        true
    ));
    assert!(!crate::bt_types::torrent_relative_path_is_safe(
        Path::new("com1"),
        true
    ));
    assert!(crate::bt_types::torrent_relative_path_is_safe(
        Path::new("dir/COM0.txt"),
        true
    ));
    assert!(crate::bt_types::torrent_relative_path_is_safe(
        Path::new("dir/console.txt"),
        true
    ));
    // 非 Windows 上 `:` 是合法文件名字符，不得误杀。
    #[cfg(not(windows))]
    assert!(crate::bt_types::torrent_relative_path_is_safe(
        Path::new("a:b"),
        false
    ));
}

#[test]
fn pause_before_handle_registers_pending_and_resume_invalidates_it() {
    let port = {
        let l = std::net::TcpListener::bind(("0.0.0.0", 0)).expect("ephemeral port");
        l.local_addr().expect("addr").port()
    };
    let work = unique_test_dir("pending_pause");
    std::fs::create_dir_all(&work).expect("test dir");
    let work_string = work.to_string_lossy().into_owned();
    let config = super::BtConfig {
        enable_dht: false,
        enable_upnp: false,
        port_start: port.max(1024),
        port_end: port.max(1024).saturating_add(8),
        ..Default::default()
    };
    let session = crate::bt_downloader::session::SharedBtSession::new(
        &work_string,
        &work_string,
        0,
        0,
        &config,
        None,
        None,
    )
    .expect("BT session");
    session.runtime_handle.block_on(async {
        assert!(session.pause_task("t1").await.is_ok());
        assert!(session.pending_pauses.lock().await.contains_key("t1"));
        // 暂停 → 恢复：意图必须作废，否则新一轮 add 会被误暂停。
        assert!(session.resume_task("t1").await.expect("resume").is_none());
        assert!(!session.pending_pauses.lock().await.contains_key("t1"));
        // 暂停 → 恢复 → 暂停：只有最新一次意图有效。
        assert!(session.pause_task("t1").await.is_ok());
        let epoch = *session
            .pending_pauses
            .lock()
            .await
            .get("t1")
            .expect("pending");
        assert_eq!(
            session.pause_epochs.lock().await.get("t1").copied(),
            Some(epoch)
        );
        // 删除同样作废。
        assert!(
            !session
                .delete_task("t1", false)
                .await
                .expect("delete pending task")
        );
        assert!(!session.pending_pauses.lock().await.contains_key("t1"));
    });
    drop(session);
    if let Err(error) = std::fs::remove_dir_all(work)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

mod selection_save_lifecycle {
    use super::super::{
        BtInnerExit, BtInnerParams, STATUS_DOWNLOADING, TorrentSource, bt_stage_dir,
        build_add_torrent_options, probe_torrent_meta, relocate_restart, stage_dir_has_real_data,
    };
    use crate::bt_downloader::download::bt_download_inner;
    use crate::bt_downloader::selection::BtSelectionStrategy;
    use crate::bt_downloader::session::SharedBtSession;
    use crate::bt_seeding::SeedingManager;
    use crate::bt_types::BtHandle;
    use crate::db::Db;
    use crate::error::DownloadError;
    use crate::events::{EngineEvent, EventSink};
    use crate::job::ProgressUpdate;
    use crate::model::BtFileEntry;
    use crate::selection::BtFileChoice;
    use crate::selection::HostSelection;
    use crate::selection::SelectionOutcome;
    use bytes::Bytes;
    use librqbit::AddTorrent;
    use librqbit::AddTorrentOptions;
    use librqbit::AddTorrentResponse;
    use librqbit::ListenerMode;
    use librqbit::ListenerOptions;
    use librqbit::Session;
    use librqbit::SessionOptions;
    use librqbit::SessionPersistenceConfig;
    use sqlx::Connection;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::net::SocketAddr;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tokio::sync::Mutex;

    #[derive(Clone, Copy)]
    enum DialogExit {
        SaveRejected,
        PausedSaveRejected,
        Cancel,
    }

    struct DialogChoice {
        shared_bt: Arc<SharedBtSession>,
        cancelled: Arc<AtomicBool>,
        pause_on_choice: bool,
        indices: Vec<i32>,
        /// `Some` = 选择窗改了保存目录（可带首尾空白 / 尾部分隔符）。
        save_dir: Option<String>,
        /// `Some` = 选择窗改了名字。
        custom_name: Option<String>,
        seen_save_dir: Mutex<String>,
        observed_handle: Mutex<Option<BtHandle>>,
        /// 模拟用户浏览文件列表的时长：给对话框的后台暂停留出尝试窗口。
        answer_delay: Duration,
        web_seed_db: Option<Db>,
    }

    #[async_trait::async_trait]
    impl HostSelection for DialogChoice {
        async fn select_hls_quality(
            &self,
            _: &str,
            _: &[crate::model::HlsQualityOption],
            _: Duration,
        ) -> SelectionOutcome<i32> {
            panic!("BT fixture must not request HLS selection");
        }

        async fn select_bt_files(
            &self,
            task_id: &str,
            _: &[BtFileEntry],
            save_dir: &str,
            _: Option<Duration>,
        ) -> SelectionOutcome<BtFileChoice> {
            let handle = self
                .shared_bt
                .cached_handle(task_id)
                .await
                .expect("dialog handle");
            // A real answer can arrive while the dialog's background task
            // pauses initial checking; waiting for initialization here
            // would make the selector wait for its own answer to resume it.
            *self.observed_handle.lock().await = Some(handle);
            if let Some(db) = &self.web_seed_db {
                self.shared_bt
                    .save_web_seed(db, task_id, RELOCATE_WEB_SEED, Vec::new())
                    .await
                    .expect("add HTTP source while choosing files");
            }
            *self.seen_save_dir.lock().await = save_dir.to_owned();
            tokio::time::sleep(self.answer_delay).await;
            if self.pause_on_choice {
                self.cancelled.store(true, Ordering::SeqCst);
            }
            SelectionOutcome::UserChose(BtFileChoice {
                indices: self.indices.clone(),
                save_dir: self.save_dir.clone(),
                custom_name: self.custom_name.clone(),
            })
        }

        async fn select_resolve_variant(
            &self,
            _: &str,
            _: &[crate::model::ResolveVariantOption],
            _: i32,
            _: Duration,
        ) -> SelectionOutcome<i32> {
            panic!("BT fixture must not request variant selection");
        }

        fn provide_hls_selection(&self, _: &str, _: i32) {
            panic!("BT fixture does not accept HLS answers");
        }

        fn provide_bt_selection(&self, _: &str, _: Vec<i32>) {
            panic!("BT fixture supplies its answer in select_bt_files");
        }

        fn provide_variant_selection(&self, _: &str, _: i32) {
            panic!("BT fixture does not accept variant answers");
        }
    }

    fn local_session(root: &Path) -> Arc<SharedBtSession> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .expect("fixture runtime");
        let persistence_folder = root.join("bt_session");
        // Same real-session fixture as bt_parts_reseed/bt_sparse_add, with
        // all peer discovery disabled and a kernel-assigned loopback port.
        let session = runtime
            .block_on(Session::new_with_opts(
                root.join("save"),
                SessionOptions {
                    dht: None,
                    disable_trackers: true,
                    connect: None,
                    listen: Some(ListenerOptions {
                        mode: ListenerMode::TcpOnly,
                        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
                        enable_upnp_port_forwarding: false,
                        ipv4_only: true,
                        ..Default::default()
                    }),
                    ipv4_only: true,
                    persistence: Some(SessionPersistenceConfig::Json {
                        folder: Some(persistence_folder.clone()),
                    }),
                    ..Default::default()
                },
            ))
            .expect("local BT session");
        let runtime_handle = runtime.handle().clone();
        Arc::new(SharedBtSession {
            runtime: Some(runtime),
            runtime_handle,
            extra_trackers: std::sync::Mutex::new(Vec::new()),
            closing: tokio_util::sync::CancellationToken::new(),
            reseeding: Arc::new(std::sync::Mutex::new(HashSet::new())),
            session,
            web_seeds_enabled: true,
            handles: Mutex::new(HashMap::new()),
            pending_deletes: Mutex::new(HashMap::new()),
            inflight_adds: AtomicUsize::new(0),
            torrent_ids: Mutex::new(HashMap::new()),
            completion_move_lock: Mutex::new(()),
            seeding: Arc::new(SeedingManager::new()),
            pause_epochs: Mutex::new(HashMap::new()),
            pending_pauses: Mutex::new(HashMap::new()),
            fastresume_tainted: Mutex::new(HashSet::new()),
            verified_staging: Mutex::new(HashMap::new()),
            task_options: Mutex::new(HashMap::new()),
            peer_limit: AtomicUsize::new(crate::bt_config::DEFAULT_BT_PEER_LIMIT as usize),
            file_levels: Mutex::new(HashMap::new()),
            file_renames: Mutex::new(HashMap::new()),
            web_seeds: Mutex::new(HashMap::new()),
            skip_check_once: Mutex::new(HashSet::new()),
            piece_layer_permits: Arc::new(tokio::sync::Semaphore::new(
                crate::bt_downloader::session::DISK_CHECK_CONCURRENCY,
            )),
            file_ops_lock: Mutex::new(()),
            finishing: Arc::new(std::sync::Mutex::new(HashSet::new())),
            persistence_folder,
        })
    }

    async fn local_torrent(root: &Path, name: &str, file_count: usize, file_len: usize) -> Bytes {
        let content = root.join(name);
        std::fs::create_dir_all(&content).expect("torrent content directory");
        for index in 0..file_count {
            let payload: Vec<u8> = (0..file_len)
                .map(|offset| {
                    (offset as u8)
                        .wrapping_mul(31)
                        .wrapping_add(index as u8 + 1)
                })
                .collect();
            std::fs::write(content.join(format!("file-{index}.bin")), payload)
                .expect("torrent source file");
        }
        librqbit::create_torrent(
            &content,
            librqbit::CreateTorrentOptions {
                name: Some(name),
                piece_length: Some(16 * 1024),
                ..Default::default()
            },
            &librqbit::spawn_utils::BlockingSpawner::new(1),
        )
        .await
        .expect("create local torrent")
        .as_bytes()
        .expect("serialize local torrent")
    }

    /// 缺分片层的 v2 种子要按文件计算，名额用完时排队；跳过初检的任务不读文件，不占名额，
    /// 缓存的种子也不会被补上分片层。
    #[test]
    fn computing_piece_layers_is_limited_and_skipped_for_trusted_data() {
        let fixture = tempfile::tempdir().expect("fixture directory");
        let root = fixture.path().to_owned();
        let save = root.join("save");
        std::fs::create_dir_all(&save).expect("save directory");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let mut sources = Vec::new();
            for (name, seed) in [("checked.bin", 1u8), ("trusted.bin", 2)] {
                let path = save.join(name);
                let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8 ^ seed).collect();
                std::fs::write(&path, payload).expect("payload");
                let torrent = librqbit::create_torrent(
                    &path,
                    librqbit::CreateTorrentOptions {
                        piece_length: Some(32 * 1024),
                        version: librqbit::TorrentVersion::V2,
                        ..Default::default()
                    },
                    &librqbit::spawn_utils::BlockingSpawner::new(1),
                )
                .await
                .expect("create torrent")
                .as_bytes()
                .expect("serialize torrent");
                let parsed = librqbit::torrent_from_bytes(&torrent).expect("parse torrent");
                let stripped = [b"d4:info", parsed.info.raw_bytes.as_ref(), b"e"].concat();
                assert!(crate::bt_downloader::piece_layers::is_missing(&stripped));
                sources.push(TorrentSource::TorrentFileBytes(stripped));
            }
            let trusted = sources.pop().expect("trusted source");
            let checked = sources.pop().expect("checked source");
            let folder = save.to_string_lossy().into_owned();
            let cached = |source: &TorrentSource| {
                let hash = source.info_hash_hex().expect("info hash");
                std::fs::read(shared_bt.torrent_path(&hash)).expect("cached torrent")
            };

            let permits = shared_bt
                .piece_layer_permits
                .clone()
                .acquire_many_owned(crate::bt_downloader::session::DISK_CHECK_CONCURRENCY as u32)
                .await
                .expect("take every permit");
            shared_bt.skip_next_check("trusted").await;
            tokio::time::timeout(
                Duration::from_secs(30),
                shared_bt.readd_for_seeding(
                    "trusted",
                    trusted.clone(),
                    folder.clone(),
                    None,
                    0,
                    None,
                ),
            )
            .await
            .expect("trusted data does not wait for a permit")
            .expect("trusted data seeds without its piece layers");
            assert!(crate::bt_downloader::piece_layers::is_missing(&cached(
                &trusted
            )));

            let readd = shared_bt.readd_for_seeding(
                "checked",
                checked.clone(),
                folder.clone(),
                None,
                0,
                None,
            );
            tokio::pin!(readd);
            assert!(
                tokio::time::timeout(Duration::from_millis(500), &mut readd)
                    .await
                    .is_err(),
                "reading the file must wait for a permit"
            );
            drop(permits);
            tokio::time::timeout(Duration::from_secs(30), readd)
                .await
                .expect("a free permit lets the check go on")
                .expect("intact file seeds");
            assert!(!crate::bt_downloader::piece_layers::is_missing(&cached(
                &checked
            )));
            assert_eq!(
                shared_bt.piece_layer_permits.available_permits(),
                crate::bt_downloader::session::DISK_CHECK_CONCURRENCY
            );
        });
    }

    fn inner_params(
        shared_bt: &Arc<SharedBtSession>,
        db: &Db,
        save_dir: &Path,
        torrent: &Bytes,
        cancelled: &Arc<AtomicBool>,
        selector: Arc<dyn HostSelection>,
    ) -> (BtInnerParams, tokio::sync::mpsc::Receiver<ProgressUpdate>) {
        let (progress_tx, progress_rx) = tokio::sync::mpsc::channel(32);
        (
            BtInnerParams {
                selection_ready: None,
                discovery: Default::default(),
                task_id: "selection-task".to_string(),
                torrent_source: TorrentSource::TorrentFileBytes(torrent.to_vec()),
                save_dir: save_dir.to_string_lossy().into_owned(),
                db: db.clone(),
                progress_tx: progress_tx.into(),
                sink: Arc::new(crate::NoopSink),
                cancelled: cancelled.clone(),
                session: shared_bt.session.clone(),
                shared_bt: shared_bt.clone(),
                existing_handle: None,
                pre_selected_indices: Vec::new(),
                skip_file_selection: false,
                custom_name: String::new(),
                selector,
                upload_limit_bps: 0,
                cancel_token: tokio_util::sync::CancellationToken::new(),
            },
            progress_rx,
        )
    }

    #[test]
    fn flat_bt_completion_publishes_even_when_parts_sidecar_cannot_be_written() {
        exercise_flat_bt_completion(FlatRetry::Fresh);
    }

    #[test]
    fn flat_bt_completion_retries_corrupt_destination_from_repaired_staging() {
        exercise_flat_bt_completion(FlatRetry::Corrupt);
    }

    #[test]
    fn flat_bt_completion_retry_does_not_replace_unrelated_file() {
        exercise_flat_bt_completion(FlatRetry::Replaced);
    }

    #[derive(Clone, Copy)]
    enum FlatRetry {
        Fresh,
        Corrupt,
        Replaced,
    }

    fn exercise_flat_bt_completion(retry: FlatRetry) {
        use crate::bt_downloader::flat_paths::FlatCompletionPaths;

        let fixture = tempfile::tempdir().expect("create flat completion fixture");
        let root = fixture.path().to_owned();
        let save_dir = root.join("save");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let db = Db::open(&root).await.expect("fixture DB");
            let task_id = "selection-task";
            db.insert_task(
                task_id,
                "torrent-file://fixture.torrent",
                "selection",
                &save_dir.to_string_lossy(),
                STATUS_DOWNLOADING,
                0,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert BT task");
            db.set_config("bt_seed_enabled", "0")
                .await
                .expect("disable automatic seeding");
            let torrent = local_torrent(&root, "selection", 3, 16_384).await;
            let stage = bt_stage_dir(&save_dir.to_string_lossy(), task_id);
            std::fs::create_dir_all(&stage).expect("staging directory");
            let meta = probe_torrent_meta("fixture".into(), torrent.to_vec());
            for file in &meta.files {
                std::fs::copy(
                    root.join("selection").join(&file.path),
                    stage.join(&file.path),
                )
                .expect("stage verified bytes");
            }
            let unrelated = b"unrelated replacement";
            if !matches!(retry, FlatRetry::Fresh) {
                let name = &meta.files[0].path;
                let info_hash = TorrentSource::TorrentFileBytes(torrent.to_vec())
                    .info_hash_hex()
                    .expect("fixture info hash");
                let dst = save_dir.join(name);
                let mut bytes = std::fs::read(stage.join(name)).unwrap();
                std::fs::write(&dst, &bytes).unwrap();
                let stamp = crate::bt_downloader::flat_paths::FlatFileStamp::read(&dst)
                    .unwrap()
                    .unwrap();
                match retry {
                    FlatRetry::Corrupt => {
                        bytes[0] ^= 1;
                        std::fs::write(&dst, bytes).unwrap();
                    }
                    FlatRetry::Replaced => {
                        std::fs::rename(&dst, root.join("moved-original")).unwrap();
                        std::fs::write(&dst, unrelated).unwrap();
                    }
                    FlatRetry::Fresh => unreachable!(),
                }
                db.set_config(&format!("bt_completion_top_{task_id}"), name)
                    .await
                    .unwrap();
                FlatCompletionPaths {
                    info_hash,
                    names: [(std::path::PathBuf::from(name), name.clone())].into(),
                    published_files: [(name.clone(), stamp)].into(),
                    publishing: Default::default(),
                    direct_storage: None,
                    private_publications: Default::default(),
                    relocation: None,
                    move_batch: None,
                    stage_purge: None,
                    output_retirement: None,
                    rejected: Default::default(),
                }
                .save(&db, task_id)
                .await
                .unwrap();
            }
            // Make the sidecar's temp file impossible to open, even as a privileged user.
            std::fs::create_dir_all(
                shared_bt
                    .parts_sidecar_path(task_id)
                    .with_extension("parts.tmp"),
            )
            .expect("block sidecar creation");
            let cancelled = Arc::new(AtomicBool::new(false));
            let selector = Arc::new(DialogChoice {
                shared_bt: shared_bt.clone(),
                cancelled: cancelled.clone(),
                pause_on_choice: false,
                indices: vec![0, 1],
                save_dir: None,
                custom_name: None,
                seen_save_dir: Mutex::new(String::new()),
                observed_handle: Mutex::new(None),
                answer_delay: Duration::ZERO,
                web_seed_db: None,
            });
            if matches!(retry, FlatRetry::Corrupt) {
                let (mut params, _progress_rx) = inner_params(
                    &shared_bt,
                    &db,
                    &save_dir,
                    &torrent,
                    &cancelled,
                    selector.clone(),
                );
                params.pre_selected_indices = vec![0, 1];
                let error = tokio::time::timeout(Duration::from_secs(8), bt_download_inner(params))
                    .await
                    .expect("verification timed out")
                    .expect_err("corrupt destination must not be reused");
                assert!(error.to_string().contains("piece verification failed"));
                // The actor claims the failed task before starting it again.
                db.update_task_status(task_id, 5, "").await.unwrap();
            }
            let (mut params, _progress_rx) =
                inner_params(&shared_bt, &db, &save_dir, &torrent, &cancelled, selector);
            params.pre_selected_indices = vec![0, 1];
            let exit = tokio::time::timeout(Duration::from_secs(8), bt_download_inner(params))
                .await
                .expect("completion timed out")
                .expect("complete BT task");
            let BtInnerExit::Finished(done) = exit else {
                panic!("completion must finish the task: {exit:?}");
            };
            let (frames, _frames_rx) = tokio::sync::mpsc::channel(1);
            crate::downloader::outcome::WorkerOutcome::Completed(done)
                .commit_standalone(&db, task_id, &frames.clone().into())
                .await;
            let row = db
                .load_task_by_id(task_id)
                .await
                .unwrap()
                .expect("completed task");
            assert_eq!(row.status, super::super::STATUS_COMPLETED);
            if matches!(retry, FlatRetry::Replaced) {
                assert_ne!(row.file_name, meta.files[0].path);
                assert_eq!(
                    std::fs::read(save_dir.join(&meta.files[0].path)).unwrap(),
                    unrelated,
                );
            } else {
                assert_eq!(row.file_name, meta.files[0].path);
            }
            assert_eq!(
                db.load_task_artifacts(task_id).await.unwrap(),
                [meta.files[1].path.clone()]
            );
            for (file, published_name) in meta.files[..2]
                .iter()
                .zip([&row.file_name, &meta.files[1].path])
            {
                assert_eq!(
                    std::fs::read(save_dir.join(published_name)).unwrap(),
                    std::fs::read(root.join("selection").join(&file.path)).unwrap(),
                );
            }
            assert!(!save_dir.join(&meta.files[2].path).exists());
        });
        shared_bt.shutdown();
        drop(shared_bt);
        fixture.close().expect("remove flat completion fixture");
    }

    // Keep rejection and the real resume-cache lookup in the companion's live
    // session so teardown cannot hide an incorrectly retained all-files handle.
    fn exercise_dialog_exit(exit: DialogExit) {
        let root = super::unique_test_dir("selection_save_lifecycle");
        let save_dir = root.join("save");
        std::fs::create_dir_all(&save_dir).expect("fixture save directory");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let db = Db::open(&root).await.expect("fixture DB");
            db.insert_task(
                "selection-task",
                "bt://local-fixture",
                "selection",
                &save_dir.to_string_lossy(),
                STATUS_DOWNLOADING,
                0,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert BT task");
            let mut sqlite = sqlx::SqliteConnection::connect_with(
                &sqlx::sqlite::SqliteConnectOptions::new().filename(root.join("flux_down.db")),
            )
            .await
            .expect("fixture trigger connection");
            sqlx::query(
                "CREATE TRIGGER reject_bt_selection BEFORE UPDATE OF bt_selected_files ON tasks
                     BEGIN SELECT RAISE(FAIL, 'selection write rejected'); END",
            )
            .execute(&mut sqlite)
            .await
            .expect("install selection failure trigger");

            // An independent incomplete, paused torrent keeps the same
            // shared session alive across the rejected choice and resume.
            let companion_torrent = local_torrent(&root, "companion", 1, 16_384).await;
            let companion_dir = root.join("companion-stage");
            std::fs::create_dir_all(&companion_dir).expect("companion staging");
            let mut companion_opts = build_add_torrent_options(
                &BtSelectionStrategy::All,
                companion_dir.to_string_lossy().into_owned(),
                0,
            );
            companion_opts.paused = true;
            let response = shared_bt
                .session
                .add_torrent(
                    AddTorrent::from_bytes(companion_torrent),
                    Some(companion_opts),
                )
                .await
                .expect("add companion torrent");
            let companion = match response {
                AddTorrentResponse::Added(_, handle) => handle,
                _ => panic!("companion must be newly added"),
            };
            tokio::time::timeout(Duration::from_secs(10), companion.wait_until_initialized())
                .await
                .expect("companion initial check timed out")
                .expect("companion initial check");
            shared_bt
                .store_handle("companion-task", companion.clone())
                .await;
            shared_bt
                .register_torrent_id(companion.id(), "companion-task")
                .await;

            let torrent = local_torrent(&root, "selection", 2, 16_384).await;
            let stage = bt_stage_dir(&save_dir.to_string_lossy(), "selection-task");
            std::fs::create_dir_all(&stage).expect("selection staging");
            let metadata = probe_torrent_meta("fixture".to_string(), torrent.to_vec());
            assert!(
                metadata.error.is_empty(),
                "fixture metadata: {}",
                metadata.error
            );
            assert_eq!(metadata.files.len(), 2);
            let staged = stage.join(&metadata.files[0].path);
            std::fs::create_dir_all(staged.parent().expect("staged parent"))
                .expect("staged directories");
            std::fs::write(&staged, [0x55; 1024]).expect("existing partial data");
            assert!(stage_dir_has_real_data(&stage));

            let cancelled = Arc::new(AtomicBool::new(false));
            let selector = Arc::new(DialogChoice {
                shared_bt: shared_bt.clone(),
                cancelled: cancelled.clone(),
                pause_on_choice: matches!(exit, DialogExit::PausedSaveRejected),
                indices: if matches!(exit, DialogExit::Cancel) {
                    vec![-1]
                } else {
                    vec![0]
                },
                save_dir: None,
                custom_name: None,
                seen_save_dir: Mutex::new(String::new()),
                answer_delay: Duration::ZERO,
                web_seed_db: None,
                observed_handle: Mutex::new(None),
            });
            let (params, _progress_rx) = inner_params(
                &shared_bt,
                &db,
                &save_dir,
                &torrent,
                &cancelled,
                selector.clone(),
            );
            let result = tokio::time::timeout(Duration::from_secs(10), bt_download_inner(params))
                .await
                .expect("selection path timed out");
            match exit {
                DialogExit::Cancel => {
                    assert!(matches!(result, Err(DownloadError::SelectionCancelled)))
                }
                DialogExit::SaveRejected | DialogExit::PausedSaveRejected => {
                    let Err(DownloadError::Db(error)) = result else {
                        panic!("selection save must preserve its database error: {result:?}");
                    };
                    assert!(
                        error.to_string().contains("selection write rejected"),
                        "{error}"
                    );
                }
            }
            let rejected_handle = selector
                .observed_handle
                .lock()
                .await
                .clone()
                .expect("observed handle");
            assert_eq!(
                rejected_handle.only_files(),
                None,
                "choice was not applied before saving"
            );
            assert!(shared_bt.cached_handle("selection-task").await.is_none());
            assert!(shared_bt.session.get(rejected_handle.id().into()).is_none());
            assert!(
                shared_bt
                    .task_for_torrent(rejected_handle.id())
                    .await
                    .is_none()
            );
            assert!(
                shared_bt
                    .resume_task("selection-task")
                    .await
                    .expect("resume rejected choice")
                    .is_none()
            );
            assert!(
                shared_bt.has_paused_incomplete().await,
                "companion must keep the session alive"
            );
            assert!(companion.is_paused());
            assert!(shared_bt.session.get(companion.id().into()).is_some());
            assert_eq!(
                db.load_bt_selected_files("selection-task")
                    .await
                    .expect("uncommitted choice"),
                None
            );

            shared_bt
                .delete_task("companion-task", false)
                .await
                .expect("cleanup companion");
            sqlite.close().await.expect("close trigger connection");
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove BT selection fixture");
    }

    #[test]
    fn bt_selection_save_failure_discards_handle_with_live_session() {
        exercise_dialog_exit(DialogExit::SaveRejected);
    }

    #[test]
    fn bt_selection_save_failure_while_paused_discards_handle_with_live_session() {
        exercise_dialog_exit(DialogExit::PausedSaveRejected);
    }

    #[test]
    fn bt_selection_user_cancel_stays_cancelled_with_live_session() {
        exercise_dialog_exit(DialogExit::Cancel);
    }

    // 暂停已落在询问之前（元数据等待循环的检查之间暂停、add 同时完成）：不得再询问，
    // 否则宿主可能为已暂停的任务一直挂着一个对话框；句柄摘掉，恢复时重新询问。
    #[test]
    fn bt_selection_is_not_requested_when_task_already_paused() {
        let root = super::unique_test_dir("selection_after_pause");
        let save_dir = root.join("save");
        std::fs::create_dir_all(&save_dir).expect("fixture save directory");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let db = Db::open(&root).await.expect("fixture DB");
            db.insert_task(
                "selection-task",
                "bt://local-fixture",
                "selection",
                &save_dir.to_string_lossy(),
                STATUS_DOWNLOADING,
                0,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert BT task");
            let torrent = local_torrent(&root, "selection", 2, 16_384).await;
            let stage = bt_stage_dir(&save_dir.to_string_lossy(), "selection-task");
            std::fs::create_dir_all(&stage).expect("selection staging");
            let mut opts = build_add_torrent_options(
                &BtSelectionStrategy::All,
                stage.to_string_lossy().into_owned(),
                0,
            );
            opts.paused = true;
            let handle = match shared_bt
                .session
                .add_torrent(AddTorrent::from_bytes(torrent.clone()), Some(opts))
                .await
                .expect("add torrent")
            {
                AddTorrentResponse::Added(_, handle) => handle,
                _ => panic!("torrent must be newly added"),
            };
            shared_bt
                .store_handle("selection-task", handle.clone())
                .await;
            shared_bt
                .register_torrent_id(handle.id(), "selection-task")
                .await;

            let cancelled = Arc::new(AtomicBool::new(true));
            let selector = Arc::new(DialogChoice {
                shared_bt: shared_bt.clone(),
                cancelled: cancelled.clone(),
                pause_on_choice: false,
                indices: vec![-1],
                save_dir: None,
                custom_name: None,
                seen_save_dir: Mutex::new(String::new()),
                observed_handle: Mutex::new(None),
                answer_delay: Duration::ZERO,
                web_seed_db: None,
            });
            let (mut params, _progress_rx) = inner_params(
                &shared_bt,
                &db,
                &save_dir,
                &torrent,
                &cancelled,
                selector.clone(),
            );
            // 已拿到句柄、选择尚未确认：与「add 与暂停同时完成」后的状态一致。
            params.existing_handle = Some(handle.clone());
            let result = tokio::time::timeout(Duration::from_secs(10), bt_download_inner(params))
                .await
                .expect("paused selection path timed out");
            assert!(
                matches!(result, Err(DownloadError::Cancelled)),
                "{result:?}"
            );
            assert!(
                selector.observed_handle.lock().await.is_none(),
                "file selection must not be requested for a paused task"
            );
            assert!(shared_bt.cached_handle("selection-task").await.is_none());
            assert!(shared_bt.session.get(handle.id().into()).is_none());
            assert_eq!(
                db.load_bt_selected_files("selection-task")
                    .await
                    .expect("selection row"),
                None
            );
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove BT selection fixture");
    }

    // 新建任务的部分选择（或带 padding 文件种子上的「全选」）走 post-add 应用：
    // 对话框期间的后台暂停若落在初检里，会中止初检并让应用选择永远等不到
    // 初检结束——任务卡在「准备中」，只有手动暂停再继续才恢复。
    #[test]
    fn bt_dialog_partial_selection_reaches_downloading() {
        let root = super::unique_test_dir("dialog_partial_selection");
        let save_dir = root.join("save");
        std::fs::create_dir_all(&save_dir).expect("fixture save directory");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let db = Db::open(&root).await.expect("fixture DB");
            db.insert_task(
                "selection-task",
                "bt://local-fixture",
                "selection",
                &save_dir.to_string_lossy(),
                STATUS_DOWNLOADING,
                0,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert BT task");
            // 初检要真实读盘哈希一段时间（staging 已有等长但不匹配的数据），
            // 对话框的后台暂停才会落在初检窗口内，与生产时序一致。
            const FILE_LEN: usize = 16 * 1024 * 1024;
            let torrent = local_torrent(&root, "selection", 2, FILE_LEN).await;
            let stage = bt_stage_dir(&save_dir.to_string_lossy(), "selection-task");
            for file in probe_torrent_meta("fixture".to_string(), torrent.to_vec()).files {
                let staged = stage.join(&file.path);
                std::fs::create_dir_all(staged.parent().expect("staged parent"))
                    .expect("staged directories");
                std::fs::write(&staged, vec![0x55; FILE_LEN]).expect("stale staged data");
            }
            let cancelled = Arc::new(AtomicBool::new(false));
            let selector = Arc::new(DialogChoice {
                shared_bt: shared_bt.clone(),
                cancelled: cancelled.clone(),
                pause_on_choice: false,
                indices: vec![0],
                save_dir: None,
                custom_name: None,
                seen_save_dir: Mutex::new(String::new()),
                observed_handle: Mutex::new(None),
                answer_delay: Duration::from_millis(300),
                web_seed_db: None,
            });
            let (params, mut progress_rx) = inner_params(
                &shared_bt,
                &db,
                &save_dir,
                &torrent,
                &cancelled,
                selector.clone(),
            );
            let download = tokio::spawn(bt_download_inner(params));
            let reached = tokio::time::timeout(Duration::from_secs(10), async {
                while let Some(update) = progress_rx.recv().await {
                    if update.status == STATUS_DOWNLOADING {
                        return true;
                    }
                }
                false
            })
            .await;
            cancelled.store(true, Ordering::SeqCst);
            // 继续排空进度通道，避免下载循环阻塞在已满的 channel 上。
            let drain = tokio::spawn(async move { while progress_rx.recv().await.is_some() {} });
            let result = tokio::time::timeout(Duration::from_secs(10), download)
                .await
                .expect("download loop must exit after cancel")
                .expect("download task panicked");
            drain.abort();
            assert_eq!(
                reached,
                Ok(true),
                "partial dialog selection never reached downloading"
            );
            assert!(
                matches!(result, Err(DownloadError::Cancelled)),
                "{result:?}"
            );
            let handle = selector
                .observed_handle
                .lock()
                .await
                .clone()
                .expect("observed handle");
            assert_eq!(handle.only_files(), Some(vec![0]));
            shared_bt
                .delete_task("selection-task", false)
                .await
                .expect("cleanup task");
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove BT selection fixture");
    }
    struct DirSink(std::sync::Mutex<Vec<String>>);

    impl EventSink for DirSink {
        fn emit(&self, event: EngineEvent) {
            if let EngineEvent::TaskChanged(task) = &event {
                self.0.lock().expect("sink").push(task.save_dir.clone());
            }
        }
    }

    #[tokio::test]
    async fn trailing_separator_is_not_a_different_save_dir() {
        let root = super::unique_test_dir("same_save_dir");
        std::fs::create_dir_all(&root).expect("dir");
        let current = root.to_string_lossy().into_owned();
        assert!(!super::super::save_dirs_differ(&current, &format!("{current}/")).await);
        assert!(!super::super::save_dirs_differ(&current, &format!("  {current}  ")).await);
        assert!(
            super::super::save_dirs_differ(&current, &root.join("other").to_string_lossy()).await
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn bt_dialog_relocate_updates_save_dir_and_drops_old_stage() {
        exercise_dialog_relocate(false);
    }

    // 对话框开着时用户暂停、随后改目录确认：位置与选择照样落库，任务停在取消态，
    // 恢复时在新目录走 Path A，而不是回旧目录再问一遍。
    #[test]
    fn bt_dialog_relocate_while_paused_persists_location() {
        exercise_dialog_relocate(true);
    }

    const RELOCATE_WEB_SEED: &str = "http://127.0.0.1:1/mirror/";

    fn exercise_dialog_relocate(paused: bool) {
        let root = super::unique_test_dir(if paused {
            "dialog_relocate_paused"
        } else {
            "dialog_relocate"
        });
        let save_dir = root.join("save");
        let new_dir = root.join("moved");
        std::fs::create_dir_all(&save_dir).expect("fixture save directory");
        let shared_bt = local_session(&root);
        let published = Arc::new(DirSink(std::sync::Mutex::new(Vec::new())));
        shared_bt.runtime_handle.block_on(async {
            let db = Db::open(&root).await.expect("fixture DB");
            let current = save_dir.to_string_lossy().into_owned();
            db.insert_task(
                "selection-task",
                "bt://local-fixture",
                "selection",
                &current,
                STATUS_DOWNLOADING,
                0,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert BT task");
            let torrent = local_torrent(&root, "selection", 2, 16_384).await;
            let stage = bt_stage_dir(&current, "selection-task");
            std::fs::create_dir_all(&stage).expect("selection staging");
            std::fs::write(stage.join("partial.bin"), [0x55; 1024]).expect("partial data");
            let cancelled = Arc::new(AtomicBool::new(false));
            let requested = format!("  {new_dir}/  ", new_dir = new_dir.display());
            let expected = super::super::normalize_save_dir(&requested);
            let selector = Arc::new(DialogChoice {
                shared_bt: shared_bt.clone(),
                cancelled: cancelled.clone(),
                pause_on_choice: paused,
                indices: vec![0],
                save_dir: Some(requested),
                custom_name: Some("  我的/剧集  ".to_owned()),
                seen_save_dir: Mutex::new(String::new()),
                observed_handle: Mutex::new(None),
                answer_delay: Duration::ZERO,
                web_seed_db: Some(db.clone()),
            });
            let (mut params, _progress_rx) = inner_params(
                &shared_bt,
                &db,
                &save_dir,
                &torrent,
                &cancelled,
                selector.clone(),
            );
            params.sink = published.clone();
            let result = tokio::time::timeout(Duration::from_secs(10), bt_download_inner(params))
                .await
                .expect("relocate path timed out");
            let restart = match result {
                Err(DownloadError::Cancelled) if paused => None,
                Ok(BtInnerExit::Relocate {
                    save_dir,
                    indices,
                    torrent_source,
                }) if !paused => {
                    assert_eq!(save_dir, expected);
                    assert_eq!(indices, vec![0]);
                    Some((relocate_restart(save_dir, indices), torrent_source))
                }
                other => panic!("unexpected relocate result (paused={paused}): {other:?}"),
            };
            assert_eq!(selector.seen_save_dir.lock().await.as_str(), current);
            let task = db
                .load_task_by_id("selection-task")
                .await
                .expect("load task")
                .expect("task row");
            assert_eq!(task.save_dir, expected);
            assert_eq!(task.file_name, "selection");
            assert_eq!(
                db.load_bt_selected_files("selection-task")
                    .await
                    .expect("load selection"),
                Some(vec![0])
            );
            // 选择窗里改的名字清洗后落库，迁目录重跑与恢复都从库里读。
            assert_eq!(
                db.load_bt_custom_name("selection-task")
                    .await
                    .expect("load custom name"),
                "我的_剧集"
            );
            assert!(!stage.exists(), "old staging dir must be removed");
            assert!(
                Path::new(&expected).is_dir(),
                "new save dir must be created"
            );
            assert!(shared_bt.cached_handle("selection-task").await.is_none());
            let handle = selector
                .observed_handle
                .lock()
                .await
                .clone()
                .expect("observed handle");
            assert!(shared_bt.session.get(handle.id().into()).is_none());
            if let Some((restart, source)) = restart {
                // Reattach with the same add-option path as the next inner run,
                // without a manager, DB reload, or restarted session.
                let stage = bt_stage_dir(&restart.save_dir, "selection-task");
                std::fs::create_dir_all(&stage).expect("relocated staging directory");
                let mut opts = AddTorrentOptions {
                    output_folder: Some(stage.to_string_lossy().into_owned()),
                    paused: true,
                    ..Default::default()
                };
                shared_bt
                    .apply_task_options("selection-task", &mut opts)
                    .await;
                let input = shared_bt.add_input(&source, &mut opts);
                let response = shared_bt
                    .session
                    .add_torrent(input, Some(opts))
                    .await
                    .expect("reattach after relocation");
                let AddTorrentResponse::Added(_, new_handle) = response else {
                    panic!("expected a new handle after relocation");
                };
                assert!(
                    new_handle
                        .web_seeds()
                        .iter()
                        .any(|seed| seed.url == RELOCATE_WEB_SEED)
                );
            }
            assert_eq!(
                published.0.lock().expect("sink").last().map(String::as_str),
                Some(expected.as_str())
            );
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove BT relocate fixture");
    }

    #[test]
    fn bt_dialog_same_save_dir_keeps_location() {
        let root = super::unique_test_dir("dialog_same_dir");
        let save_dir = root.join("save");
        std::fs::create_dir_all(&save_dir).expect("fixture save directory");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let db = Db::open(&root).await.expect("fixture DB");
            let current = save_dir.to_string_lossy().into_owned();
            db.insert_task(
                "selection-task",
                "bt://local-fixture",
                "selection",
                &current,
                STATUS_DOWNLOADING,
                0,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert BT task");
            let torrent = local_torrent(&root, "selection", 2, 16_384).await;
            let cancelled = Arc::new(AtomicBool::new(false));
            let selector = Arc::new(DialogChoice {
                shared_bt: shared_bt.clone(),
                cancelled: cancelled.clone(),
                pause_on_choice: false,
                indices: vec![0],
                save_dir: Some(format!("{current}/")),
                custom_name: None,
                seen_save_dir: Mutex::new(String::new()),
                observed_handle: Mutex::new(None),
                answer_delay: Duration::ZERO,
                web_seed_db: None,
            });
            let (params, mut progress_rx) = inner_params(
                &shared_bt,
                &db,
                &save_dir,
                &torrent,
                &cancelled,
                selector.clone(),
            );
            let download = tokio::spawn(bt_download_inner(params));
            let persisted = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if db
                        .load_bt_selected_files("selection-task")
                        .await
                        .expect("load selection")
                        .is_some()
                    {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
            cancelled.store(true, Ordering::SeqCst);
            let drain = tokio::spawn(async move { while progress_rx.recv().await.is_some() {} });
            let result = tokio::time::timeout(Duration::from_secs(10), download)
                .await
                .expect("download loop must exit after cancel")
                .expect("download task panicked");
            drain.abort();
            assert_eq!(persisted, Ok(true), "selection was not persisted in place");
            assert!(
                matches!(result, Err(DownloadError::Cancelled)),
                "unchanged save dir must keep the current path, got {result:?}"
            );
            let task = db
                .load_task_by_id("selection-task")
                .await
                .expect("load task")
                .expect("task row");
            assert_eq!(task.save_dir, current);
            assert_eq!(
                db.load_bt_selected_files("selection-task")
                    .await
                    .expect("load selection"),
                Some(vec![0])
            );
            shared_bt
                .delete_task("selection-task", true)
                .await
                .expect("cleanup task");
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove same-dir fixture");
    }
    #[test]
    fn relocate_restart_maps_all_to_path_s_and_partial_to_path_a() {
        let all = super::super::relocate_restart("/new".to_owned(), Vec::new());
        assert!(all.skip_file_selection);
        assert!(all.pre_selected_indices.is_empty());
        assert_eq!(all.save_dir, "/new");
        assert!(matches!(
            crate::bt_downloader::selection::decide_bt_selection_strategy(
                all.skip_file_selection,
                &all.pre_selected_indices
            ),
            BtSelectionStrategy::All
        ));

        let partial = super::super::relocate_restart("/new".to_owned(), vec![0, 2]);
        assert!(!partial.skip_file_selection);
        assert_eq!(partial.pre_selected_indices, vec![0, 2]);
        assert_eq!(partial.save_dir, "/new");
        assert!(matches!(
            crate::bt_downloader::selection::decide_bt_selection_strategy(
                partial.skip_file_selection,
                &partial.pre_selected_indices
            ),
            BtSelectionStrategy::AtAdd(files) if files == vec![0, 2]
        ));
    }

    async fn parked_stage(
        shared_bt: &Arc<SharedBtSession>,
        root: &Path,
    ) -> (Db, String, std::path::PathBuf) {
        let save_dir = root.join("save");
        std::fs::create_dir_all(&save_dir).expect("fixture save directory");
        let db = Db::open(root).await.expect("fixture DB");
        let current = save_dir.to_string_lossy().into_owned();
        db.insert_task(
            "selection-task",
            "bt://local-fixture",
            "selection",
            &current,
            STATUS_DOWNLOADING,
            0,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert BT task");
        let stage = bt_stage_dir(&current, "selection-task");
        std::fs::create_dir_all(&stage).expect("staging");
        std::fs::write(stage.join("partial.bin"), [0x55; 64]).expect("partial data");
        let torrent = local_torrent(root, "parked", 1, 16_384).await;
        let mut opts = build_add_torrent_options(
            &BtSelectionStrategy::All,
            stage.to_string_lossy().into_owned(),
            0,
        );
        opts.paused = true;
        let response = shared_bt
            .session
            .add_torrent(AddTorrent::from_bytes(torrent), Some(opts))
            .await
            .expect("park torrent");
        let handle = match response {
            AddTorrentResponse::Added(_, handle) => handle,
            _ => panic!("parked torrent must be newly added"),
        };
        shared_bt
            .store_handle("selection-task", handle.clone())
            .await;
        shared_bt
            .register_torrent_id(handle.id(), "selection-task")
            .await;
        (db, current, stage)
    }

    async fn assert_relocate_rejected(
        shared_bt: &Arc<SharedBtSession>,
        db: &Db,
        current: &str,
        stage: &Path,
        requested: &str,
        message: &str,
    ) {
        let error = super::super::relocate_bt_save_dir(
            "selection-task",
            current,
            requested,
            &[0],
            2,
            db,
            &crate::NoopSink,
            shared_bt,
            &shared_bt.session,
            TorrentSource::TorrentFileBytes(vec![1, 2, 3]),
            &AtomicBool::new(false),
        )
        .await
        .expect_err("relocate must fail before dropping data");
        assert!(error.to_string().contains(message), "{error}");
        assert!(
            stage.join("partial.bin").is_file(),
            "old staging must remain when the new directory is rejected"
        );
        assert!(
            shared_bt.cached_handle("selection-task").await.is_some(),
            "session entry must still be registered"
        );
        let task = db
            .load_task_by_id("selection-task")
            .await
            .expect("load")
            .expect("row");
        assert_eq!(task.save_dir, current);
        assert_eq!(
            db.load_bt_selected_files("selection-task")
                .await
                .expect("selection"),
            None
        );
    }

    #[test]
    fn relocate_rejects_save_dir_inside_staging_without_dropping_data() {
        let root = super::unique_test_dir("relocate_inside_stage");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let (db, current, stage) = parked_stage(&shared_bt, &root).await;
            let nested = stage.join("nested");
            assert_relocate_rejected(
                &shared_bt,
                &db,
                &current,
                &stage,
                &nested.to_string_lossy(),
                "temporary staging",
            )
            .await;
            assert!(!nested.exists(), "rejected dir must not be created");
            shared_bt
                .delete_task("selection-task", false)
                .await
                .expect("cleanup");
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove inside-stage fixture");
    }

    #[test]
    fn relocate_create_failure_keeps_old_staging() {
        let root = super::unique_test_dir("relocate_bad_dir");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let (db, current, stage) = parked_stage(&shared_bt, &root).await;
            let blocked = root.join("not-a-dir");
            std::fs::write(&blocked, b"file").expect("blocking file");
            assert_relocate_rejected(
                &shared_bt,
                &db,
                &current,
                &stage,
                &blocked.to_string_lossy(),
                "failed to create save directory",
            )
            .await;
            assert!(blocked.is_file(), "blocking file must remain");
            shared_bt
                .delete_task("selection-task", false)
                .await
                .expect("cleanup");
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove bad-dir fixture");
    }

    /// 选片方式以宿主登记为准：入册时按登记重设句柄（盖掉 add 选项或 librqbit 自持久化
    /// 里的旧值），改选项立即作用于已入册句柄，内部删除（改保存目录重挂载）不丢登记。
    #[test]
    fn registered_piece_picking_drives_stored_and_live_handles() {
        use librqbit::PiecePicking;
        let root = super::unique_test_dir("piece_picking");
        let shared_bt = local_session(&root);
        shared_bt.runtime_handle.block_on(async {
            let sequential = PiecePicking {
                sequential: true,
                ..Default::default()
            };
            shared_bt
                .set_task_piece_picking("selection-task", sequential)
                .await;
            parked_stage(&shared_bt, &root).await;
            let handle = shared_bt
                .cached_handle("selection-task")
                .await
                .expect("stored handle");
            assert_eq!(handle.piece_picking(), sequential, "applied on store");

            let first_last = PiecePicking {
                first_last_pieces_first: true,
                ..Default::default()
            };
            shared_bt
                .set_task_piece_picking("selection-task", first_last)
                .await;
            assert_eq!(handle.piece_picking(), first_last, "applied while stored");

            shared_bt
                .set_task_piece_picking("selection-task", PiecePicking::default())
                .await;
            // A stale value the handle came back with (librqbit's own persistence).
            handle.set_piece_picking(sequential);
            shared_bt
                .store_handle("selection-task", handle.clone())
                .await;
            assert_eq!(handle.piece_picking(), PiecePicking::default());

            // The internal delete of a save-directory move re-adds within the same
            // download round, without the manager registering again: the choice stays.
            shared_bt
                .set_task_piece_picking("selection-task", sequential)
                .await;
            shared_bt
                .delete_task("selection-task", false)
                .await
                .expect("cleanup");
            assert_eq!(
                shared_bt.task_piece_picking("selection-task").await,
                sequential,
                "an internal delete keeps the registered picking"
            );
        });
        shared_bt.shutdown();
        drop(shared_bt);
        std::fs::remove_dir_all(root).expect("remove piece picking fixture");
    }
}

// -------------------------------------------------------------------------
// urlencoding_decode — literal multi-byte UTF-8 must not be mangled (F052).
// -------------------------------------------------------------------------

#[test]
fn urlencoding_decode_literal_utf8_not_mangled() {
    // Raw (unencoded) UTF-8 in dn= is common; it must round-trip intact
    // rather than being decoded per-byte as Latin-1.
    assert_eq!(
        crate::bt_downloader::magnet::urlencoding_decode("中文电影"),
        "中文电影"
    );
}

#[test]
fn urlencoding_decode_percent_encoded_utf8() {
    // "中" = E4 B8 AD percent-encoded.
    assert_eq!(
        crate::bt_downloader::magnet::urlencoding_decode("%E4%B8%AD"),
        "中"
    );
}

#[test]
fn urlencoding_decode_mixed_literal_and_encoded() {
    // Literal "中" followed by percent-encoded "文".
    assert_eq!(
        crate::bt_downloader::magnet::urlencoding_decode("中%E6%96%87"),
        "中文"
    );
}

#[test]
fn urlencoding_decode_plus_is_space() {
    assert_eq!(
        crate::bt_downloader::magnet::urlencoding_decode("a+b"),
        "a b"
    );
}

#[test]
fn urlencoding_decode_invalid_hex_keeps_percent() {
    // `%zz` is not a valid escape — `%` is preserved as a literal.
    assert_eq!(
        crate::bt_downloader::magnet::urlencoding_decode("%zz"),
        "%zz"
    );
}

// -------------------------------------------------------------------------
// magnet_display_name — decode + sanitize, None on empty (F049).
// -------------------------------------------------------------------------

#[test]
fn magnet_display_name_sanitizes_illegal_chars() {
    // `/` in the decoded dn must be sanitized to `_`, matching meta_prober.
    let name =
        crate::bt_downloader::magnet::magnet_display_name("magnet:?xt=urn:btih:abc&dn=a%2Fb");
    assert_eq!(name.as_deref(), Some("a_b"));
}

#[test]
fn magnet_display_name_literal_utf8() {
    let name =
        crate::bt_downloader::magnet::magnet_display_name("magnet:?xt=urn:btih:abc&dn=中文电影");
    assert_eq!(name.as_deref(), Some("中文电影"));
}

#[test]
fn magnet_display_name_none_when_no_dn() {
    assert!(crate::bt_downloader::magnet::magnet_display_name("magnet:?xt=urn:btih:abc").is_none());
}

#[test]
fn magnet_display_name_none_when_dn_empty() {
    // Empty dn value decodes to empty → None (caller falls back to a
    // generated name rather than the "download" placeholder).
    assert!(
        crate::bt_downloader::magnet::magnet_display_name("magnet:?xt=urn:btih:abc&dn=").is_none()
    );
}

#[cfg(unix)]
fn delete_files_with_modeled_rename(
    paths: crate::bt_downloader::flat_paths::FlatCompletionPaths,
    save_dir: &std::path::Path,
    stage_dir: &std::path::Path,
    modeled_fat: bool,
    save: impl FnMut(&crate::bt_downloader::flat_paths::FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let previous = super::flat_paths::MODEL_FAT_DELETION.replace(modeled_fat);
    let result = paths.delete_flat_files(
        save_dir,
        stage_dir,
        crate::bt_downloader::flat_paths::FlatDeletionDisposition::Files(
            ["public.bin".into()].into(),
        ),
        save,
    );
    super::flat_paths::MODEL_FAT_DELETION.set(previous);
    result
}

struct FlatMoveFixture {
    _root: tempfile::TempDir,
    from: PathBuf,
    to: PathBuf,
    names: Vec<String>,
    journal: crate::bt_downloader::flat_paths::FlatCompletionPaths,
}

impl FlatMoveFixture {
    fn new(names: &[&str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        std::fs::create_dir(&from).unwrap();
        std::fs::create_dir(&to).unwrap();
        let mut journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        for name in names {
            let path = from.join(name);
            std::fs::write(&path, name.as_bytes()).unwrap();
            journal.published_files.insert(
                (*name).to_owned(),
                crate::bt_downloader::flat_paths::FlatFileStamp::read(&path)
                    .unwrap()
                    .unwrap(),
            );
        }
        Self {
            _root: root,
            from,
            to,
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            journal,
        }
    }

    fn uses_local_ntfs(&self) -> bool {
        #[cfg(windows)]
        {
            crate::bt_durability::require_local_ntfs(&self.to).is_ok()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn run(
        &mut self,
        resume: bool,
        save: &dyn Fn(
            &crate::bt_downloader::flat_paths::FlatCompletionPaths,
        ) -> std::io::Result<()>,
    ) -> Result<usize, crate::bt_move::MoveError> {
        crate::bt_move::move_entries_with_flat_journal(
            &self.from,
            &self.to,
            &self.names,
            resume,
            None,
            Some(crate::bt_move::FlatMove {
                paths: &mut self.journal,
                stage: &self.from.join(".stage"),
                save,
                force_copy: true,
            }),
            &tokio_util::sync::CancellationToken::new(),
        )
    }
}

fn change_flat_identity(identity: &mut (u64, u64)) {
    // exFAT can change the volume and file IDs across a remount.
    identity.0 ^= 1;
    identity.1 ^= 1;
}

fn change_flat_directory_identities(
    directories: &mut crate::bt_downloader::flat_paths::FlatMoveDirs,
) {
    change_flat_identity(&mut directories.source.identity);
    change_flat_identity(&mut directories.destination.identity);
}

// -------------------------------------------------------------------------
// stage_dir_has_real_data — recursive, fail-safe (BUG-BT-PHANTOM-PIECES).
// -------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn set_hidden_rejects_nul_without_changing_prefix() {
    use std::os::windows::fs::MetadataExt;
    let dir = unique_test_dir("hidden_nul");
    std::fs::create_dir_all(&dir).expect("create staging directory");
    let before = std::fs::symlink_metadata(&dir).unwrap().file_attributes();
    let mut invalid = dir.clone().into_os_string();
    invalid.push("\0suffix");
    super::set_hidden(std::path::Path::new(&invalid));
    assert_eq!(
        std::fs::symlink_metadata(&dir).unwrap().file_attributes(),
        before
    );
    super::set_hidden(&dir);
    assert_eq!(
        std::fs::symlink_metadata(&dir).unwrap().file_attributes(),
        before | super::FILE_ATTRIBUTE_HIDDEN
    );
    std::fs::remove_dir_all(&dir).expect("remove staging directory");
}

fn unique_test_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "fluxdown_bt_stage_test_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

// -------------------------------------------------------------------------
// verify_pieces_core — completion-time piece re-hash
// (BUG-BT-PHANTOM-PIECES regression).
// -------------------------------------------------------------------------

fn sha1_of(data: &[u8]) -> [u8; 20] {
    use sha1::Digest;
    let mut h = sha1::Sha1::new();
    h.update(data);
    h.finalize().into()
}

/// Whole-piece SHA1 against `expected` (`None` = any bytes pass).
struct Sha1Check {
    hasher: sha1::Sha1,
    expected: Option<[u8; 20]>,
}

impl crate::bt_downloader::verify::PieceCheck for Sha1Check {
    fn update(&mut self, data: &[u8]) {
        sha1::Digest::update(&mut self.hasher, data);
    }

    fn finish(self) -> bool {
        let digest: [u8; 20] = sha1::Digest::finalize(self.hasher).into();
        self.expected.is_none_or(|expected| expected == digest)
    }
}

fn sha1_check(expected: Option<[u8; 20]>) -> Sha1Check {
    Sha1Check {
        hasher: sha1::Sha1::default(),
        expected,
    }
}

/// Checker of each piece from its SHA1 in `hashes` (missing = hash unknown).
fn sha1_checks(
    hashes: &[[u8; 20]],
) -> impl FnMut(librqbit::ValidPieceIndex) -> Option<Sha1Check> + '_ {
    |piece| hashes.get(piece.get_usize()).map(|h| sha1_check(Some(*h)))
}

/// Geometry of a v1 torrent of `total` bytes with 4-byte pieces.
fn contiguous(total: u64) -> librqbit::Lengths {
    librqbit::Lengths::new(total, 4).expect("lengths")
}

/// info_hash_hex derives the hash from magnet URLs (used to address the
/// {hash}.bitv fastresume file before add_torrent).
#[test]
fn torrent_source_info_hash_from_magnet() {
    let src = super::TorrentSource::Magnet(
        "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&dn=x".to_string(),
    );
    assert_eq!(
        src.info_hash_hex().as_deref(),
        Some("d5146f69f1bb6b9d95c8270769ebca7f82c2936a")
    );
    let bad = super::TorrentSource::Magnet("magnet:?dn=nohash".to_string());
    assert_eq!(bad.info_hash_hex(), None);
    // 纯 v2 磁力：会话标识 = SHA-256 截断到 20 字节；同时带 btih（混合）时取 btih。
    let v2 = "ab".repeat(16) + &"cd".repeat(16);
    let src = super::TorrentSource::Magnet(format!("magnet:?xt=urn:btmh:1220{v2}&dn=x"));
    assert_eq!(src.info_hash_hex().as_deref(), v2.get(..40));
    let src = super::TorrentSource::Magnet(format!(
        "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&xt=urn:btmh:1220{v2}"
    ));
    assert_eq!(
        src.info_hash_hex().as_deref(),
        Some("d5146f69f1bb6b9d95c8270769ebca7f82c2936a")
    );
}

const NORM_HASH: &str = "d5146f69f1bb6b9d95c8270769ebca7f82c2936a";

fn parsed_hash(url: &str) -> Option<String> {
    librqbit::Magnet::parse(&crate::bt_downloader::magnet::normalize_magnet(url))
        .ok()?
        .as_id20()
        .map(|id| id.as_string())
}

/// 已规范的磁力（含混合 v1/v2、tracker、大写 hex）不得被改写：逐字节原样借出。
#[test]
fn normalize_magnet_keeps_canonical_links_untouched() {
    for url in [
        "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&dn=a%20b&tr=udp%3A%2F%2Ft%3A1",
        "magnet:?xt=urn:btih:D5146F69F1BB6B9D95C8270769EBCA7F82C2936A",
        "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&xt=urn:btmh:1220aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "https://example.com/a?xt=urn:sha1:abc",
        "magnet:?dn=nohash",
    ] {
        assert!(
            matches!(crate::bt_downloader::magnet::normalize_magnet(url), std::borrow::Cow::Borrowed(same) if same == url),
            "{url}"
        );
    }
}

/// 没有任何 BT `xt` 的磁力原样交给 librqbit（行为与规范化前一致）。
#[test]
fn normalize_magnet_without_bt_hash_is_unchanged() {
    let url = "magnet:?xt=urn:ed2k:31d6cfe0d16ae931b73c59d7e0c089c0&dn=x";
    assert_eq!(crate::bt_downloader::magnet::normalize_magnet(url), url);
    assert_eq!(parsed_hash(url), None);
}

/// 多协议磁力（BT 与 ed2k / sha1 / aich 等并列，任意顺序）去掉非 BT `xt` 后可解析，
/// 其余参数原样保留。
#[test]
fn normalize_magnet_drops_foreign_exact_topics() {
    let before = format!(
        "magnet:?xt=urn:sha1:3I42H3S6NNFQ2MSVX7XZKYAYSCX5QBYJ&xt=urn:btih:{NORM_HASH}&dn=sample&tr=udp%3A%2F%2Ft%3A1"
    );
    let after = format!(
        "magnet:?xt=urn:btih:{NORM_HASH}&xt=urn:ed2k:31d6cfe0d16ae931b73c59d7e0c089c0&xt=urn:aich:abc&xt=urn:btmh:1114abcd"
    );
    assert_eq!(
        crate::bt_downloader::magnet::normalize_magnet(&before),
        format!("magnet:?xt=urn:btih:{NORM_HASH}&dn=sample&tr=udp%3A%2F%2Ft%3A1")
    );
    for url in [&before, &after] {
        assert!(
            librqbit::Magnet::parse(url).is_err(),
            "librqbit rejects raw {url}"
        );
        assert_eq!(parsed_hash(url).as_deref(), Some(NORM_HASH), "{url}");
    }
    let parsed = librqbit::Magnet::parse(&crate::bt_downloader::magnet::normalize_magnet(&before))
        .expect("parse");
    assert_eq!(parsed.name.as_deref(), Some("sample"));
    assert_eq!(parsed.trackers, ["udp://t:1"]);
}

/// 大写前缀 / 键 / 协议头、小写 base32、百分号编码的 `xt` 都规范到 librqbit 可解析。
#[test]
fn normalize_magnet_fixes_case_and_encoding() {
    for url in [
        format!("magnet:?xt=urn:BTIH:{NORM_HASH}"),
        format!("magnet:?XT=URN:BTIH:{NORM_HASH}&dn=x"),
        format!("MAGNET:?xt=urn:btih:{NORM_HASH}"),
        format!("magnet:?xt=urn%3Abtih%3A{NORM_HASH}"),
        "magnet:?xt=urn:btih:2ukg62prxnvz3foie4dwt26kp6bmfe3k".to_owned(),
    ] {
        assert_eq!(parsed_hash(&url).as_deref(), Some(NORM_HASH), "{url}");
    }
    let source = super::TorrentSource::Magnet(format!(
        "magnet:?xt=urn:ed2k:31d6cfe0d16ae931b73c59d7e0c089c0&xt=urn:BTIH:{NORM_HASH}"
    ));
    assert_eq!(source.info_hash_hex().as_deref(), Some(NORM_HASH));
}

// -------------------------------------------------------------------------
// move_path 三级降级链 + 完成幂等哨兵 (BUG-BT-DIR-RENAME-2X)。
// -------------------------------------------------------------------------

/// 核心回归守卫(Windows):目录内存在打开的子文件句柄(FULL share =
/// Rust/librqbit 默认)时,目录 rename 失败,move_path 必须经逐文件
/// rename 降级成功——且是 rename(零拷贝)而非 copy。
/// 判别法:move 后经原句柄写入,dst 文件长度反映写入 ⟹ 同一底层文件。
#[cfg(windows)]
#[test]
fn move_path_dir_falls_back_per_file_with_open_handle() {
    use std::io::{Seek, Write};
    let base = unique_test_dir("fallback");
    let src_top = base.join("src").join("Torrent");
    std::fs::create_dir_all(src_top.join("sub"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let file_path = src_top.join("sub").join("file.bin");
    std::fs::write(&file_path, vec![0x55u8; 4096]).expect("write held-file fixture");
    std::fs::write(src_top.join("a.bin"), b"aaaa")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let dst_top = base.join("dst").join("Torrent");
    std::fs::create_dir_all(base.join("dst"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    // FULL-share 打开(read+write:只读句柄无法用于写入判别)。
    let mut handle = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&file_path)
    {
        Ok(h) => h,
        Err(e) => panic!("open handle: {e}"),
    };

    let result = crate::bt_downloader::completion::move_path(&src_top, &dst_top);
    assert!(result.is_ok(), "move_path failed: {result:?}");
    // dst 结构完整。
    assert!(dst_top.join("sub").join("file.bin").exists());
    assert!(dst_top.join("a.bin").exists());
    // src 骨架消失。
    assert!(!src_top.exists(), "src skeleton should be removed");

    // rename/copy 判别:句柄开于 pos=0,先 seek 到末尾再追加 4096 字节
    // → 若 dst 是同一底层文件(rename),其长度增长;copy 快照不受影响。
    handle
        .seek(std::io::SeekFrom::End(0))
        .expect("seek held file");
    handle.write_all(&[0xAAu8; 4096]).expect("write held file");
    handle.flush().expect("flush held file");
    drop(handle);
    let dst_len = std::fs::metadata(dst_top.join("sub").join("file.bin"))
        .map(|m| m.len())
        .unwrap_or(0);
    assert_eq!(
        dst_len, 8192,
        "dst must be the SAME underlying file (rename), not a copy snapshot"
    );

    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 瞬时独占锁(share_mode(0),AV 风格)释放后,move_file 在重试预算内
/// 以 rename 成功。判别法:share=0 与任何第二句柄互斥,不能用句柄写入
/// 法——改用 creation time(rename 保留、copy 产生新文件不保留)。
#[cfg(windows)]
#[test]
fn move_file_retries_transient_lock() {
    use std::os::windows::fs::OpenOptionsExt;
    let base = unique_test_dir("retry");
    std::fs::create_dir_all(&base)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = base.join("locked.bin");
    std::fs::write(&src, vec![1u8; 1024]).expect("write locked-file fixture");
    let src_created = std::fs::metadata(&src)
        .and_then(|m| m.created())
        .expect("source creation time");

    let src_clone = src.clone();
    let locker = std::thread::spawn(move || {
        // share_mode(0):完全独占——rename 期间报 ERROR_SHARING_VIOLATION。
        let f = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&src_clone);
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(f);
    });
    // 让 locker 先拿到句柄。
    std::thread::sleep(std::time::Duration::from_millis(50));

    let dst = base.join("moved.bin");
    let mut budget = super::RETRY_SLEEP_BUDGET;
    // replace=true(容器 merge 子文件语义):本测试判别 rename vs copy 用
    // creation time,claim 占位(replace=false)会因 NTFS tunneling 污染
    // 判别;瞬时锁重试逻辑与占名协议正交。
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_file(&src, &dst, &mut budget, true, &cancel);
    locker.join().expect("lock holder must not panic");

    assert!(result.is_ok(), "move_file failed: {result:?}");
    assert!(dst.exists() && !src.exists());
    // creation time 一致 ⟹ rename(同一文件);copy 会新建文件。
    let dst_created = std::fs::metadata(&dst)
        .and_then(|m| m.created())
        .expect("destination creation time");
    assert_eq!(
        src_created, dst_created,
        "creation time must survive (rename), copy would mint a new one"
    );
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// copy 成功但 remove_file(src) 被第三方句柄(可读不可删)阻塞时,
/// move_file 必须返回 Ok(dst 已是完整副本)——防"伪失败"把整次
/// completion 标 ERROR 触发无谓重验重下。
#[cfg(windows)]
#[test]
fn move_file_copy_succeeds_remove_blocked_returns_ok() {
    use std::os::windows::fs::OpenOptionsExt;
    let base = unique_test_dir("copyok");
    std::fs::create_dir_all(&base)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = base.join("held.bin");
    std::fs::write(&src, vec![7u8; 2048]).expect("write readable-file fixture");

    // share = READ only(无 DELETE):rename 报 32、copy 可读、remove 失败。
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(&src);
    assert!(holder.is_ok());

    let dst = base.join("copied.bin");
    let mut budget = 0u32; // 预算清零:立即走 copy 兜底
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_file(&src, &dst, &mut budget, false, &cancel);
    assert!(result.is_ok(), "copy-succeeded case must be Ok: {result:?}");
    assert_eq!(
        std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0),
        2048,
        "dst must be a complete copy"
    );
    // src 残留(由 staging 清理兜底)——行为符合设计。
    assert!(src.exists());
    drop(holder);
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// dst 不可达(父目录缺失)时 move_file 干净失败:返回 Err、src 完整
/// 可重试、无任何 dst 残留。
///
/// 注:本测试中 copy 在创建目标文件之前即失败(NotFound),不产生
/// 半成品——`move_file` 内清理行(copy 中途失败删 dst)针对的是
/// ENOSPC/覆盖写失败等真正的中途失败,单测无法可靠构造(需磁盘满),
/// 该防线由代码审查与 saturating 语义保证。
#[test]
fn move_file_fails_cleanly_when_dst_unreachable() {
    let base = unique_test_dir("cleanup");
    std::fs::create_dir_all(&base)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = base.join("data.bin");
    std::fs::write(&src, vec![3u8; 512]).expect("write move-failure fixture");
    // dst 指向不存在的父目录深处 → rename 与 copy 双双失败。
    let dst = base.join("no_such_parent").join("data.bin");

    let mut budget = 0u32;
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_file(&src, &dst, &mut budget, false, &cancel);
    assert!(result.is_err(), "must fail when dst parent missing");
    assert!(!dst.exists(), "no partial dst may remain");
    assert!(src.exists(), "src must stay intact for retry");
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

// -------------------------------------------------------------------------
// move_file — replace=false claim semantics + replace=true merge overwrite
// (atomic claim protocol closing the REPLACE rename TOCTOU window).
// -------------------------------------------------------------------------

#[test]
fn move_file_replace_false_dst_exists_fails_preserves_both() {
    let base = unique_test_dir("claim_exists");
    std::fs::create_dir_all(&base)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = base.join("src.bin");
    let dst = base.join("dst.bin");
    std::fs::write(&src, b"incoming")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&dst, b"original")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let mut budget = 0u32;
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_file(&src, &dst, &mut budget, false, &cancel);
    match result {
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists),
        Ok(()) => panic!("replace=false must not overwrite an occupied dst"),
    }
    assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"original");
    assert_eq!(std::fs::read(&src).unwrap_or_default(), b"incoming");
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn move_file_replace_false_dst_free_succeeds() {
    let base = unique_test_dir("claim_free");
    std::fs::create_dir_all(&base)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = base.join("src.bin");
    let dst = base.join("dst.bin");
    std::fs::write(&src, b"payload")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let mut budget = 0u32;
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_file(&src, &dst, &mut budget, false, &cancel);
    assert!(
        result.is_ok(),
        "replace=false must succeed on a free dst: {result:?}"
    );
    assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"payload");
    assert!(!src.exists(), "src must be gone after a successful move");
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 跨卷复制：源已被别的进程搬走时，目标是唯一副本，不能删；停止后源和目标都不能动。
#[test]
fn a_copy_never_removes_the_only_complete_file() -> std::io::Result<()> {
    use crate::bt_downloader::completion::copy_then_remove;

    let base = unique_test_dir("copy_only_copy");
    std::fs::create_dir_all(&base)?;
    let (src, dst) = (base.join("src.bin"), base.join("dst.bin"));
    let cancel = tokio_util::sync::CancellationToken::new();
    let cross_volume = || std::io::Error::from(std::io::ErrorKind::CrossesDevices);

    std::fs::write(&dst, b"complete")?;
    let mut budget = 0;
    let error = copy_then_remove(&src, &dst, &mut budget, true, cross_volume(), &cancel)
        .err()
        .map(|error| error.kind());
    assert_eq!(error, Some(std::io::ErrorKind::NotFound));
    assert_eq!(std::fs::read(&dst)?, b"complete");

    std::fs::write(&src, b"payload")?;
    // 只读源的半截副本同样只读，下面的重试不能被它挡住。
    #[cfg(unix)]
    {
        let mut permissions = std::fs::metadata(&src)?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&src, permissions)?;
    }
    cancel.cancel();
    assert!(copy_then_remove(&src, &dst, &mut budget, true, cross_volume(), &cancel).is_err());
    assert_eq!(std::fs::read(&src)?, b"payload");
    assert_eq!(
        std::fs::read(&dst)?,
        b"complete",
        "no partial data under the real name"
    );

    let cancel = tokio_util::sync::CancellationToken::new();
    copy_then_remove(&src, &dst, &mut budget, true, cross_volume(), &cancel)?;
    assert!(!src.exists());
    assert_eq!(std::fs::read(&dst)?, b"payload");
    assert_eq!(std::fs::read_dir(&base)?.count(), 1, "no copy residue");
    std::fs::remove_dir_all(&base)
}

/// 回滚复制到一半退出：旧目录只有半截临时文件，续搬保留新目录里的完整文件并清掉半截。
#[test]
fn resuming_after_an_interrupted_rollback_keeps_the_complete_file() -> std::io::Result<()> {
    use crate::bt_downloader::completion::copy_then_remove;

    let base = unique_test_dir("interrupted_rollback");
    let (from, to) = (base.join("from"), base.join("to"));
    let names = ["Show".to_owned(), "top.bin".to_owned()];
    std::fs::create_dir_all(from.join("Show"))?;
    std::fs::create_dir_all(to.join("Show"))?;
    std::fs::write(from.join("Show/a.bin"), b"a")?;
    let stopped = tokio_util::sync::CancellationToken::new();
    stopped.cancel();
    for name in ["Show/b.bin", "top.bin"] {
        std::fs::write(to.join(name), b"complete")?;
        let error = std::io::Error::from(std::io::ErrorKind::CrossesDevices);
        assert!(
            copy_then_remove(
                &to.join(name),
                &from.join(name),
                &mut 0,
                true,
                error,
                &stopped
            )
            .is_err()
        );
        assert!(!from.join(name).exists(), "partial copy took the real name");
    }

    crate::bt_move::move_entries(&from, &to, &names, true).map_err(std::io::Error::other)?;
    assert_eq!(std::fs::read(to.join("Show/a.bin"))?, b"a");
    assert_eq!(std::fs::read(to.join("Show/b.bin"))?, b"complete");
    assert_eq!(std::fs::read(to.join("top.bin"))?, b"complete");
    assert_eq!(std::fs::read_dir(&from)?.count(), 0);
    assert_eq!(std::fs::read_dir(to.join("Show"))?.count(), 2);
    std::fs::remove_dir_all(&base)
}

#[test]
fn move_file_replace_true_dst_exists_overwrites() {
    let base = unique_test_dir("merge_overwrite");
    std::fs::create_dir_all(&base)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = base.join("src.bin");
    let dst = base.join("dst.bin");
    std::fs::write(&src, b"new-content")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&dst, b"stale")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let mut budget = 0u32;
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_file(&src, &dst, &mut budget, true, &cancel);
    assert!(
        result.is_ok(),
        "replace=true must overwrite dst: {result:?}"
    );
    assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"new-content");
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 大 N 降级路径正确性(500 文件 x 3 层嵌套)。打印耗时供人工确认,
/// 不做硬性时间断言(CI 计时不稳)。
#[test]
fn move_dir_recursive_large_n() {
    let base = unique_test_dir("large_n");
    let src = base.join("src");
    for i in 0..5 {
        for j in 0..10 {
            let dir = src.join(format!("d{i}")).join(format!("e{j}"));
            std::fs::create_dir_all(&dir)
                .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
            for k in 0..10 {
                std::fs::write(dir.join(format!("f{k}.bin")), [i as u8, j as u8, k as u8])
                    .unwrap_or_else(|error| panic!("test fixture write failed: {error}"));
            }
        }
    }
    let dst = base.join("dst");
    let started = std::time::Instant::now();
    let mut budget = super::RETRY_SLEEP_BUDGET;
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_dir_recursive(&src, &dst, &mut budget, &cancel);
    println!("move_dir_recursive 500 files took {:?}", started.elapsed());
    assert!(result.is_ok(), "{result:?}");
    // 抽查结构与内容。
    let sample = dst.join("d4").join("e9").join("f9.bin");
    assert_eq!(
        std::fs::read(&sample).expect("read migrated sample"),
        vec![4u8, 9, 9]
    );
    let mut count = 0usize;
    fn count_files(dir: &std::path::Path, count: &mut usize) {
        for entry in std::fs::read_dir(dir).expect("read migrated directory") {
            let entry = entry.expect("read migrated directory entry");
            if entry.path().is_dir() {
                count_files(&entry.path(), count);
            } else {
                *count += 1;
            }
        }
    }
    count_files(&dst, &mut count);
    assert_eq!(count, 500);
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 单个子项失败不得中止兄弟项:可移动的文件全部移出,函数返回首个错误。
#[test]
fn move_dir_recursive_continues_after_child_error() {
    let base = unique_test_dir("continue");
    let src = base.join("src");
    std::fs::create_dir_all(&src)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(src.join("ok1.bin"), b"1")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(src.join("ok2.bin"), b"2")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let dst = base.join("dst");
    std::fs::create_dir_all(&dst)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // 预置一个与 src 子目录同名的**文件**,令该子项的 create_dir_all 失败。
    std::fs::create_dir_all(src.join("blocked"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(src.join("blocked").join("inner.bin"), b"x")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(dst.join("blocked"), b"i am a file")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let mut budget = super::RETRY_SLEEP_BUDGET;
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_dir_recursive(&src, &dst, &mut budget, &cancel);
    assert!(result.is_err(), "blocked child must surface an error");
    // 兄弟文件仍全部移出。
    assert!(dst.join("ok1.bin").exists() && dst.join("ok2.bin").exists());
    assert!(!src.join("ok1.bin").exists());
    // 被阻塞子项的数据保留在 src,可重试。
    assert!(src.join("blocked").join("inner.bin").exists());
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// merge 语义幂等:dst 已存在子文件为旧/截断版本时必须被 src 版本覆盖,
/// 防止中断残留(截断文件)在重试合并后永久留存。
#[test]
fn move_dir_recursive_merge_overwrites_stale_child_file() {
    let base = unique_test_dir("merge_stale_child");
    let src = base.join("src");
    let dst = base.join("dst");
    std::fs::create_dir_all(&src)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::create_dir_all(&dst)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // src carries the fresh, complete content.
    std::fs::write(src.join("a.bin"), b"fresh-full-content")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // dst already has a stale/truncated same-name file from a prior
    // interrupted move — merge must overwrite it, not leave it stuck.
    std::fs::write(dst.join("a.bin"), b"old")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let mut budget = 0u32;
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        crate::bt_downloader::completion::move_dir_recursive(&src, &dst, &mut budget, &cancel);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        std::fs::read(dst.join("a.bin")).unwrap_or_default(),
        b"fresh-full-content"
    );
    if let Err(error) = std::fs::remove_dir_all(&base)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

// -------------------------------------------------------------------------
// dedup_name_in_dir — case-folded disk scan, `.fdownloading` occupancy,
// and `avoid` set (BUG-BT-DEDUP-CASE-FOLD / cross-task claim guard).
// -------------------------------------------------------------------------

#[test]
fn dedup_name_in_dir_case_folds_existing_disk_entries() {
    let dir = unique_test_dir("dedup_case_fold");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // 大小写由文件系统自己裁决:大小写不敏感文件系统(APFS/NTFS)上
    // `Movie (1).mkv` 与 `MOVIE (1).mkv` 是同一条目,必须视为占用;大小写敏感
    // 文件系统上二者是不同文件,rename 不会互相覆盖。
    std::fs::write(dir.join("CaseProbe"), b"x")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let case_insensitive = dir.join("caseprobe").exists();
    std::fs::write(dir.join("MOVIE.mkv"), b"x")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // Differently-cased numbered variant.
    std::fs::write(dir.join("Movie (1).mkv"), b"x")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let name = super::dedup_name_in_dir(&dir, "MOVIE.mkv", &HashSet::new(), false)
        .expect("read dedup destination");
    let expected = if case_insensitive {
        "MOVIE (2).mkv"
    } else {
        "MOVIE (1).mkv"
    };
    assert_eq!(name, expected);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 目录里有大量同名编号条目时,探测式去重与「整目录扫描」参照算法逐例一致:
/// 编号取最小可用、不覆盖任何既有条目(含 `.fdownloading` 与 `avoid` 声明)。
#[test]
fn dedup_name_in_dir_matches_directory_scan_with_many_entries() {
    let dir = unique_test_dir("dedup_many_entries");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(dir.join("pack.mkv"), b"x")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    for index in 1..=800u32 {
        if index == 650 {
            continue;
        }
        std::fs::write(dir.join(format!("pack ({index}).mkv")), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    }
    // 缺口 650 只被 `.fdownloading` 临时文件占用(同样算占用),所以最小可用编号是 801。
    std::fs::write(dir.join("pack (650).mkv.fdownloading"), b"x")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let avoid = HashSet::new();
    let expected =
        crate::downloader::dedup_reference_scan(&dir, "pack.mkv", &HashSet::new(), &avoid, false);
    let name =
        super::dedup_name_in_dir(&dir, "pack.mkv", &avoid, false).expect("read dedup destination");
    assert_eq!(name, expected);
    assert_eq!(name, "pack (801).mkv");

    // claim 声明占住 801 → 802。
    let claimed = HashSet::from(["pack (801).mkv".to_string()]);
    let name = super::dedup_name_in_dir(&dir, "pack.mkv", &claimed, false)
        .expect("read dedup destination");
    assert_eq!(
        name,
        crate::downloader::dedup_reference_scan(&dir, "pack.mkv", &HashSet::new(), &claimed, false)
    );
    assert_eq!(name, "pack (802).mkv");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn dedup_name_in_dir_fdownloading_temp_file_counts_as_occupied() {
    let dir = unique_test_dir("dedup_temp_occupied");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // Only the in-progress temp file exists; the final name does not.
    std::fs::write(dir.join("movie.mkv.fdownloading"), b"partial")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let name = super::dedup_name_in_dir(&dir, "movie.mkv", &HashSet::new(), false)
        .expect("read dedup destination");
    assert_eq!(name, "movie (1).mkv");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn dedup_name_in_dir_avoid_set_blocks_name() {
    let dir = unique_test_dir("dedup_avoid_set");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // Nothing on disk, but another concurrent task has claimed the name.
    let mut avoid = HashSet::new();
    avoid.insert("movie.mkv".to_string());

    let name =
        super::dedup_name_in_dir(&dir, "Movie.mkv", &avoid, false).expect("read dedup destination");
    assert_eq!(name, "Movie (1).mkv");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

// -------------------------------------------------------------------------
// dedup_name_in_dir — allow_overwrite（config `file_exists_behavior` ==
// "overwrite"）:仅磁盘普通最终文件同名时保留原名;temp / avoid /
// 目录仍照旧编号改名。
// -------------------------------------------------------------------------

#[test]
fn dedup_name_in_dir_overwrite_keeps_name_when_only_final_exists() {
    let dir = unique_test_dir("dedup_ow_final");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(dir.join("movie.mkv"), b"old")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let name = super::dedup_name_in_dir(&dir, "movie.mkv", &HashSet::new(), true)
        .expect("read dedup destination");
    assert_eq!(
        name, "movie.mkv",
        "overwrite 模式下仅最终文件存在必须保留原名（移动前删除旧文件）"
    );
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn dedup_name_in_dir_overwrite_temp_and_dir_still_conflict() {
    let dir = unique_test_dir("dedup_ow_temp");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // 在途下载的临时文件是硬冲突——绝不覆盖其他任务的在途产物。
    std::fs::write(dir.join("movie.mkv.fdownloading"), b"partial")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let name = super::dedup_name_in_dir(&dir, "movie.mkv", &HashSet::new(), true)
        .expect("read dedup destination");
    assert_eq!(name, "movie (1).mkv");

    // 同名目录也不覆盖(BT 内容不能盖到用户目录上)。
    std::fs::create_dir_all(dir.join("Pack"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let name = super::dedup_name_in_dir(&dir, "Pack", &HashSet::new(), true)
        .expect("read dedup destination");
    assert_eq!(name, "Pack (1)");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn dedup_name_in_dir_overwrite_avoid_set_still_conflicts() {
    let dir = unique_test_dir("dedup_ow_avoid");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // 其他任务经完成哨兵声明的名字仍是硬冲突。
    let mut avoid = HashSet::new();
    avoid.insert("movie.mkv".to_string());

    let name =
        super::dedup_name_in_dir(&dir, "Movie.mkv", &avoid, true).expect("read dedup destination");
    assert_eq!(name, "Movie (1).mkv");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}
