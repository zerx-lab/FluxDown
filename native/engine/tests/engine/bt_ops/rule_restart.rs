//! 私种磁力已完成规则决策后，重启续传不能重新按未知磁力向追加 tracker 报告。

use std::path::PathBuf;

use fluxdown_engine::bt_local_seed::torrent_share;
use fluxdown_engine::download_manager::NewTaskSpec;

use super::swarm::{Downloader, PIECE_LEN, Seeder, Tracker, patterned, remove_dir};

struct WorkDir(PathBuf);

impl Drop for WorkDir {
    fn drop(&mut self) {
        remove_dir(&self.0);
    }
}

async fn select_extension(leech: &Downloader, extension: &str) {
    let policy = serde_json::json!({
        "enabled": true,
        "includeExtensions": [extension],
        "excludeExtensions": [],
        "minSizeMiB": 0,
        "keepSubtitles": false,
    });
    leech
        .engine
        .db
        .set_config("bt_file_rule_policy", &policy.to_string())
        .await
        .expect("set BT rule");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_magnet_resumes_selected_files_without_announcing_to_extra_tracker() {
    const VIDEO: &str = "media/clip.mp4";
    const OTHER: &str = "notes.txt";
    let original = Tracker::start().await;
    let extra = Tracker::start().await;
    let seeder = Seeder::start_private(
        &[
            (VIDEO, patterned(24 * PIECE_LEN as usize, 1)),
            (OTHER, patterned(3 * PIECE_LEN as usize, 2)),
        ],
        &original,
        Some(3 * PIECE_LEN),
    )
    .await;
    let video = seeder.index_of(VIDEO);
    let selected = Some(vec![i32::try_from(video).expect("video index")]);
    let share = torrent_share(&seeder.torrent_bytes, &[]).expect("private magnet");
    // 首次交换元数据前还不知道是私种，配置与磁力只提供同一台原始 tracker。
    let mut leech = Downloader::start(&original).await;
    let _work = WorkDir(leech.work.clone());
    select_extension(&leech, "mp4").await;
    let id = leech
        .engine
        .manager
        .create_task(NewTaskSpec {
            url: share.magnet,
            save_dir: leech.work.to_string_lossy().into_owned(),
            bt_rule_import: true,
            unattended_selection: true,
            ..Default::default()
        })
        .await
        .expect("import private magnet");
    // This fork's private seed deliberately ignores ut_metadata requests.
    // Discovery must remain cancellable, without falling back to payload I/O.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while original.hits() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("original tracker contacted");
    leech.engine.manager.pause_task(&id).await;
    let pending = tokio::time::timeout(std::time::Duration::from_secs(4), leech.wait_done(&id))
        .await
        .expect("metadata cancellation");
    assert_eq!((pending.status, pending.downloaded_bytes), (2, 0));
    assert_eq!(
        leech.engine.db.load_bt_selected_files(&id).await.unwrap(),
        None
    );
    seeder.session.with_torrents(|torrents| {
        let (_, handle) = torrents.next().expect("private seed");
        assert_eq!(
            handle
                .stats()
                .live
                .expect("live seed")
                .snapshot
                .uploaded_bytes,
            0
        );
    });

    // Model an already obtained .torrent. Admission validates the full identity
    // against the original magnet; this is not a successful bare magnet lookup.
    leech
        .engine
        .db
        .save_torrent_file_bytes(&id, &seeder.torrent_bytes)
        .await
        .expect("store private metadata");
    let mut leech = leech.restart(&extra).await;
    leech.engine.manager.resume_task(&id).await;
    let decision = tokio::time::timeout(std::time::Duration::from_secs(30), leech.done_rx.recv())
        .await
        .expect("metadata deadline")
        .expect("metadata decision");
    assert_eq!(decision.task_id, id);
    assert!(matches!(
        decision.phase,
        fluxdown_engine::download_manager::TaskDonePhase::BtRuleDecision(_)
    ));
    leech.engine.manager.on_task_done(&decision).await;
    leech.wait_for_status(&id, 1).await;
    leech
        .wait_for_files(&id, "first selected piece", |files| {
            files
                .files
                .iter()
                .any(|file| file.index == video && file.downloaded >= u64::from(PIECE_LEN))
        })
        .await;
    leech.engine.manager.pause_task(&id).await;
    let paused = leech.wait_done(&id).await;
    assert_eq!(paused.status, 2, "{}", paused.error_message);
    assert_eq!(
        leech.engine.db.load_bt_selected_files(&id).await.unwrap(),
        selected
    );
    assert!(original.hits() > 0);

    // 新会话只配置额外 tracker；只有已验证的元数据能同时保留原始 tracker 和私种标志。
    let mut leech = leech.restart(&extra).await;
    let bytes = leech
        .engine
        .db
        .load_torrent_file_bytes(&id)
        .await
        .expect("read verified metadata")
        .expect("private magnet metadata survived restart");
    let torrent = librqbit::torrent_from_bytes(&bytes).expect("parse persisted torrent");
    assert!(torrent.info.data.private);
    assert_eq!(torrent.info_hash.as_string(), share.info_hash);
    assert_eq!(
        leech.engine.db.load_bt_selected_files(&id).await.unwrap(),
        selected
    );
    let files = leech.files(&id).await;
    let have = files
        .files
        .iter()
        .find(|f| f.index == video)
        .expect("selected video")
        .downloaded;
    assert!((u64::from(PIECE_LEN)..24 * u64::from(PIECE_LEN)).contains(&have));
    select_extension(&leech, "txt").await;
    let before = original.hits();
    seeder.unthrottle();
    leech.engine.manager.resume_task(&id).await;
    let done = leech.wait_done(&id).await;
    assert_eq!(done.status, 3, "{}", done.error_message);
    assert!(
        original.hits() > before,
        "did not rejoin via original tracker"
    );
    assert_eq!(
        leech.engine.db.load_bt_selected_files(&id).await.unwrap(),
        selected
    );
    assert_eq!(
        leech.landed(&done, VIDEO).await.as_deref(),
        Some(seeder.content_of(VIDEO))
    );
    assert_eq!(leech.landed(&done, OTHER).await, None);
    leech.shutdown().await;
    seeder.session.stop().await;
    assert_eq!(extra.hits(), 0, "private info hash leaked on resume");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v2_magnet_retries_info_only_snapshot_and_verifies_after_cold_restart() {
    use fluxdown_engine::bt_verify::BtIntegrityStatus;
    let tracker = Tracker::start().await;
    let seeder = Seeder::start_versioned(
        &[
            ("a.bin", patterned(5 * PIECE_LEN as usize, 1)),
            ("b.bin", patterned(3 * PIECE_LEN as usize, 2)),
        ],
        &tracker,
        None,
        librqbit::TorrentVersion::V2,
    )
    .await;
    let share = torrent_share(&seeder.torrent_bytes, &[]).expect("v2 magnet");
    let mut leech = Downloader::start(&tracker).await;
    let _work = WorkDir(leech.work.clone());
    select_extension(&leech, "txt").await;
    let id = leech
        .engine
        .manager
        .create_task(NewTaskSpec {
            url: share.magnet,
            save_dir: leech.work.to_string_lossy().into_owned(),
            bt_rule_import: true,
            unattended_selection: true,
            ..Default::default()
        })
        .await
        .expect("import v2 magnet");
    let rejected = leech.wait_done(&id).await;
    assert_eq!(rejected.error_message, "bt_rule_no_match");
    let info = leech
        .engine
        .db
        .load_torrent_file_bytes(&id)
        .await
        .unwrap()
        .unwrap();
    let torrent = librqbit::torrent_from_bytes(&info).unwrap();
    assert!(
        !torrent
            .validate_with_known_piece_layers()
            .unwrap()
            .has_all_piece_layers()
    );
    let (link, bytes) = leech
        .engine
        .manager
        .torrent_share(&id, false)
        .await
        .unwrap();
    assert_eq!(link.info_hash_v2, share.info_hash_v2);
    assert!(bytes.is_none());
    let error = leech
        .engine
        .manager
        .torrent_share(&id, true)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("piece layers"), "{error}");
    let mut leech = leech.restart(&tracker).await;
    select_extension(&leech, "bin").await;
    assert!(
        leech
            .engine
            .manager
            .retry_bt_rule_import(&id, 1)
            .await
            .unwrap()
    );
    let task = leech.wait_done(&id).await;
    assert_eq!(task.status, 3, "{}", task.error_message);
    let leech = leech.restart(&tracker).await;
    let (link, bytes) = leech.engine.manager.torrent_share(&id, true).await.unwrap();
    assert_eq!(link.info_hash_v2, share.info_hash_v2);
    let bytes = bytes.expect("export completed v2 torrent after restart");
    let exported = librqbit::torrent_from_bytes(&bytes).unwrap();
    assert_eq!(
        exported.info.raw_bytes.as_ref(),
        torrent.info.raw_bytes.as_ref()
    );
    exported.validate_with_piece_layers().unwrap();
    let check = leech
        .engine
        .manager
        .bt_integrity_check_future(&id)
        .await
        .unwrap();
    let report = check.await.unwrap();
    assert_eq!(report.status, BtIntegrityStatus::Intact, "{report:?}");
    assert_eq!((report.verified_pieces, report.skipped_pieces), (8, 0));

    // An unchanged info hash does not authenticate a corrupt top-level layer.
    let layer = exported.piece_layers.as_ref().unwrap().0[0].1.as_ref();
    let offset = bytes.windows(layer.len()).position(|w| w == layer).unwrap();
    let mut corrupted = bytes;
    corrupted[offset] ^= 1;
    let cache = fluxdown_engine::bt_partfile::persistence_dir(&leech.work.to_string_lossy())
        .join(format!("{}.torrent", link.info_hash));
    std::fs::write(cache, corrupted).unwrap();
    let error = leech
        .engine
        .manager
        .torrent_share(&id, true)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("piece layers"), "{error}");
    leech.shutdown().await;
    seeder.session.stop().await;
}
