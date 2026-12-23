//! 规则导入使用真实回环 swarm。磁力可以交换元数据，但拒绝前后均不能传输文件分片。

use std::path::PathBuf;

use fluxdown_engine::bt_local_seed::torrent_share;
use fluxdown_engine::download_manager::NewTaskSpec;
use fluxdown_engine::rss::model::{RssItemInfo, RssSourceInfo};

use super::swarm::{Downloader, PIECE_LEN, Seeder, Tracker, patterned, remove_dir};

const VIDEO: &str = "media/clip.mp4";
const OTHER: &str = "extra.txt";

struct Swarm {
    tracker: Tracker,
    seeder: Seeder,
    work: PathBuf,
}

impl Drop for Swarm {
    fn drop(&mut self) {
        // 断言失败时也清理下载端；正常路径由 Downloader::shutdown 先关引擎再清理。
        remove_dir(&self.work);
    }
}

impl Swarm {
    async fn start() -> (Self, Downloader) {
        let tracker = Tracker::start().await;
        // 文件按完整分片对齐，排除共享边界导致的额外载荷。
        let files = [
            (OTHER, patterned(3 * PIECE_LEN as usize, 1)),
            (VIDEO, patterned(5 * PIECE_LEN as usize, 2)),
        ];
        let seeder = Seeder::start(&files, &tracker, None).await;
        let leech = Downloader::start(&tracker).await;
        let swarm = Self {
            tracker,
            seeder,
            work: leech.work.clone(),
        };
        (swarm, leech)
    }

    fn magnet(&self) -> String {
        torrent_share(&self.seeder.torrent_bytes, &[])
            .expect("local magnet")
            .magnet
    }

    async fn import(&self, leech: &mut Downloader, magnet: bool, paused: bool) -> String {
        let mut spec = NewTaskSpec {
            save_dir: self.work.to_string_lossy().into_owned(),
            bt_rule_import: true,
            unattended_selection: true,
            start_paused: paused,
            ..Default::default()
        };
        if magnet {
            // No embedded tracker: only the configured loopback tracker can discover the seed.
            spec.url = self
                .magnet()
                .split('&')
                .next()
                .expect("magnet xt")
                .to_owned();
            assert!(spec.url.starts_with("magnet:?xt="));
        } else {
            spec.torrent_file_bytes = self.seeder.torrent_bytes.clone();
        }
        leech
            .engine
            .manager
            .create_task(spec)
            .await
            .expect("import")
    }

    fn assert_payload(&self, expected: bool) {
        self.seeder.session.with_torrents(|torrents| {
            let (_, torrent) = torrents.next().expect("live seed torrent");
            let live = torrent.stats().live.expect("seed upload statistics");
            let bytes = live.snapshot.uploaded_bytes;
            assert_eq!(bytes > 0, expected, "seeder uploaded {bytes} payload bytes");
        });
    }

    async fn assert_rejected(&self, leech: &mut Downloader, id: &str, error: &str) {
        let task = leech.wait_done(id).await;
        assert_eq!((task.status, task.error_message.as_str()), (4, error));
        assert_eq!(task.downloaded_bytes, 0);
        assert_eq!(selection(leech, id).await, None, "empty list means all");
        assert!(leech.engine.manager.retry_pending_task_ids().is_empty());
        for rel in [VIDEO, OTHER] {
            assert_eq!(leech.landed(&task, rel).await, None);
        }
        self.assert_payload(false);
    }

    async fn assert_video_only(&self, leech: &mut Downloader, id: &str) {
        let task = leech.wait_done(id).await;
        assert_eq!(task.status, 3, "{}", task.error_message);
        let video = i32::try_from(self.seeder.index_of(VIDEO)).expect("video index");
        assert_eq!(selection(leech, id).await, Some(vec![video]));
        assert_eq!(
            leech.landed(&task, VIDEO).await.as_deref(),
            Some(self.seeder.content_of(VIDEO))
        );
        assert_eq!(leech.landed(&task, OTHER).await, None);
        self.assert_payload(true);
    }

    async fn shutdown(self, leech: Downloader) {
        leech.shutdown().await;
        self.seeder.session.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_policy_blocks_only_rule_items_and_never_transfers_payload() {
    use fluxdown_engine::bt_file_rule::KEY;
    use fluxdown_engine::download_manager::{BatchItemOutcome, CreateRejection};
    for magnet in [false, true] {
        let (swarm, mut leech) = Swarm::start().await;
        set_rule(&leech, "mp4").await;
        let id = swarm.import(&mut leech, magnet, true).await;
        let future = r#"{"formatVersion":2,"enabled":true,"includeExtensions":[],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":false}"#;
        leech.engine.db.set_config(KEY, future).await.unwrap();
        leech.engine.manager.resume_task(&id).await;
        swarm
            .assert_rejected(&mut leech, &id, "bt_rule_changed")
            .await;
        if magnet {
            assert!(swarm.tracker.hits() > 0);
        }
        assert!(
            leech
                .engine
                .manager
                .retry_bt_rule_import(&id, 1)
                .await
                .is_err()
        );
        let spec = || NewTaskSpec {
            url: swarm.magnet(),
            save_dir: swarm.work.to_string_lossy().into_owned(),
            start_paused: true,
            unattended_selection: true,
            ..Default::default()
        };
        let outcomes = leech
            .engine
            .manager
            .create_tasks_batch(
                "unknown-policy",
                vec![
                    NewTaskSpec {
                        bt_rule_import: true,
                        ..spec()
                    },
                    NewTaskSpec {
                        url: "http://127.0.0.1/file.torrent".into(),
                        ..spec()
                    },
                    spec(),
                    NewTaskSpec {
                        unattended_selection: false,
                        selected_file_indices: vec![1],
                        ..spec()
                    },
                ],
            )
            .await
            .unwrap();
        assert!(
            matches!(
                outcomes.as_slice(),
                [
                    BatchItemOutcome::Rejected(CreateRejection::InvalidBtRule),
                    BatchItemOutcome::Created(_),
                    BatchItemOutcome::Created(_),
                    BatchItemOutcome::Created(_)
                ]
            ),
            "{outcomes:?}"
        );
        assert_eq!(
            leech.engine.db.get_config(KEY).await.unwrap().as_deref(),
            Some(future)
        );
        swarm.assert_payload(false);
        swarm.shutdown(leech).await;
    }
}

async fn set_rule(leech: &Downloader, extension: &str) {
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

async fn selection(leech: &Downloader, id: &str) -> Option<Vec<i32>> {
    leech
        .engine
        .db
        .load_bt_selected_files(id)
        .await
        .expect("read persisted selection")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_match_never_transfers_payload_or_auto_resumes_after_rule_change() {
    for magnet in [false, true] {
        let (swarm, mut leech) = Swarm::start().await;
        set_rule(&leech, "mkv").await;
        leech.engine.manager.set_max_auto_retries(3);
        let id = swarm.import(&mut leech, magnet, false).await;
        swarm
            .assert_rejected(&mut leech, &id, "bt_rule_no_match")
            .await;
        if magnet {
            assert!(swarm.tracker.hits() > 0, "magnet must resolve metadata");
        }

        set_rule(&leech, "mp4").await;
        let mut leech = leech.restart(&swarm.tracker).await;
        leech.engine.manager.load_and_send_all_tasks().await;
        leech.engine.manager.resume_task_auto(&id).await;
        let task = leech.task(&id).await;
        assert_eq!(
            (task.status, task.error_message.as_str()),
            (4, "bt_rule_no_match")
        );
        assert_eq!(leech.engine.manager.redownload_worker_generation(&id), None);
        assert!(!leech.engine.manager.bt_port_status().running);
        assert_eq!(selection(&leech, &id).await, None);
        swarm.assert_payload(false);
        swarm.shutdown(leech).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn torrent_and_magnet_persist_only_the_matching_file_across_restart() {
    for magnet in [false, true] {
        let (swarm, mut leech) = Swarm::start().await;
        set_rule(&leech, "mp4").await;
        let id = swarm.import(&mut leech, magnet, false).await;
        swarm.assert_video_only(&mut leech, &id).await;
        set_rule(&leech, "txt").await;
        let leech = leech.restart(&swarm.tracker).await;
        let video = i32::try_from(swarm.seeder.index_of(VIDEO)).expect("video index");
        assert_eq!(selection(&leech, &id).await, Some(vec![video]));
        assert_eq!(leech.task(&id).await.status, 3);
        swarm.shutdown(leech).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_rule_requires_explicit_retry_with_current_revision() {
    let (swarm, mut leech) = Swarm::start().await;
    set_rule(&leech, "txt").await;
    let id = swarm.import(&mut leech, false, true).await;
    set_rule(&leech, "mkv").await;
    leech.engine.manager.resume_task(&id).await;
    swarm
        .assert_rejected(&mut leech, &id, "bt_rule_changed")
        .await;

    assert!(
        leech
            .engine
            .manager
            .retry_bt_rule_import(&id, 1)
            .await
            .unwrap()
    );
    swarm
        .assert_rejected(&mut leech, &id, "bt_rule_no_match")
        .await;
    set_rule(&leech, "mp4").await;
    assert!(
        !leech
            .engine
            .manager
            .retry_bt_rule_import(&id, 1)
            .await
            .unwrap()
    );
    assert!(
        leech
            .engine
            .manager
            .retry_bt_rule_import(&id, 2)
            .await
            .unwrap()
    );
    swarm.assert_video_only(&mut leech, &id).await;
    swarm.shutdown(leech).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rss_magnet_still_downloads_all_files_with_rules_enabled() {
    let (swarm, mut leech) = Swarm::start().await;
    set_rule(&leech, "mp4").await;
    let db = &leech.engine.db;
    db.insert_rss_source(&RssSourceInfo {
        source_id: "feed".into(),
        url: format!("http://{}/feed.xml", swarm.tracker.addr),
        save_dir: swarm.work.to_string_lossy().into_owned(),
        ..Default::default()
    })
    .await
    .expect("insert local RSS source");
    db.insert_rss_items(&[RssItemInfo {
        source_id: "feed".into(),
        guid: "episode".into(),
        enclosure_url: swarm.magnet(),
        ..Default::default()
    }])
    .await
    .expect("insert RSS magnet");
    leech.engine.manager.rss.load().await;
    leech
        .engine
        .manager
        .download_rss_item("feed", "episode")
        .await;
    let id = db
        .rss_item("feed", "episode")
        .await
        .unwrap()
        .unwrap()
        .task_id;
    assert!(!id.is_empty(), "RSS item must link to its BT task");
    assert_eq!(selection(&leech, &id).await, Some(vec![]));
    let task = leech.wait_done(&id).await;
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(task.rss_source_id, "feed");
    for rel in [VIDEO, OTHER] {
        assert_eq!(
            leech.landed(&task, rel).await.as_deref(),
            Some(swarm.seeder.content_of(rel))
        );
    }
    swarm.shutdown(leech).await;
}

async fn pending_magnet_decision() -> (
    Swarm,
    Downloader,
    fluxdown_engine::download_manager::TaskDone,
) {
    use fluxdown_engine::download_manager::TaskDonePhase;

    let (swarm, mut leech) = Swarm::start().await;
    set_rule(&leech, "mp4").await;
    let id = swarm.import(&mut leech, true, false).await;
    let decision = tokio::time::timeout(std::time::Duration::from_secs(60), leech.done_rx.recv())
        .await
        .expect("magnet metadata did not resolve")
        .expect("done channel open");
    assert_eq!(decision.task_id, id);
    assert!(matches!(&decision.phase, TaskDonePhase::BtRuleDecision(_)));
    assert_eq!(selection(&leech, &id).await, None);
    swarm.assert_payload(false);
    (swarm, leech, decision)
}

async fn replay_cancelled_decision(
    leech: &mut Downloader,
    decision: &fluxdown_engine::download_manager::TaskDone,
) {
    use fluxdown_engine::download_manager::TaskDonePhase;

    // Both operations join the worker. Finished must already be queued before
    // the actor handles the stale decision, not just after its sender is dropped.
    let finished = leech.done_rx.try_recv().expect("worker exited normally");
    assert_eq!(finished.task_id, decision.task_id);
    assert_eq!(finished.generation, decision.generation);
    assert!(matches!(&finished.phase, TaskDonePhase::Finished));
    leech.engine.manager.on_task_done(decision).await;
    leech.engine.manager.on_task_done(&finished).await;
    assert_eq!(
        leech
            .engine
            .manager
            .redownload_worker_generation(&decision.task_id),
        None
    );
    assert!(leech.engine.manager.retry_pending_task_ids().is_empty());
    assert_eq!(selection(leech, &decision.task_id).await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_cancels_unacknowledged_magnet_decision_without_resurrection() {
    let (swarm, mut leech, decision) = pending_magnet_decision().await;
    let id = &decision.task_id;
    tokio::time::timeout(
        std::time::Duration::from_secs(4),
        leech.engine.manager.delete_task(id, true),
    )
    .await
    .expect("delete blocked on its own actor acknowledgement")
    .expect("delete pending magnet");
    replay_cancelled_decision(&mut leech, &decision).await;
    assert!(leech.engine.db.load_task_by_id(id).await.unwrap().is_none());
    let leech = leech.restart(&swarm.tracker).await;
    assert!(leech.engine.db.load_task_by_id(id).await.unwrap().is_none());
    swarm.assert_payload(false);
    swarm.shutdown(leech).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_cancels_unacknowledged_magnet_decision_without_payload() {
    let (swarm, mut leech, decision) = pending_magnet_decision().await;
    tokio::time::timeout(
        std::time::Duration::from_secs(4),
        leech.engine.manager.shutdown(),
    )
    .await
    .expect("shutdown blocked on its own actor acknowledgement");
    replay_cancelled_decision(&mut leech, &decision).await;
    let task = leech.task(&decision.task_id).await;
    assert_eq!(task.downloaded_bytes, 0);
    for rel in [VIDEO, OTHER] {
        assert_eq!(leech.landed(&task, rel).await, None);
    }
    drop(leech);
    swarm.assert_payload(false);
    swarm.seeder.session.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabled_rule_import_is_rejected_before_duplicate_magnet_lookup() {
    use fluxdown_engine::download_manager::{BatchItemOutcome, CreateRejection};

    let (swarm, mut leech) = Swarm::start().await;
    let db = &leech.engine.db;
    db.set_config("dedup_same_url", "true").await.unwrap();
    let disabled = serde_json::json!({
        "enabled": false,
        "includeExtensions": ["mp4"],
        "excludeExtensions": [],
        "minSizeMiB": 0,
        "keepSubtitles": false,
    });
    db.set_config("bt_file_rule_policy", &disabled.to_string())
        .await
        .unwrap();
    let spec = |bt_rule_import| NewTaskSpec {
        url: swarm.magnet(),
        save_dir: swarm.work.to_string_lossy().into_owned(),
        unattended_selection: true,
        start_paused: true,
        bt_rule_import,
        ..Default::default()
    };
    let outcomes = leech
        .engine
        .manager
        .create_tasks_batch(
            "duplicate-magnet",
            vec![spec(false), spec(false), spec(true)],
        )
        .await
        .expect("create duplicate magnets");
    assert!(
        matches!(
            outcomes.as_slice(),
            [
                BatchItemOutcome::Created(id),
                BatchItemOutcome::Existing(existing),
                BatchItemOutcome::Rejected(CreateRejection::InvalidBtRule),
            ] if id == existing
        ),
        "{outcomes:?}"
    );
    swarm.assert_payload(false);
    swarm.shutdown(leech).await;
}
