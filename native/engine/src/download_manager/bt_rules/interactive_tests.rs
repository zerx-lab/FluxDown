use super::super::tests::{RecordingSink, bt_test_config, bt_test_manager, settle_bt_rebuild};
use super::super::{DownloadManager, NewTaskSpec, TaskDone, TaskDonePhase};
use super::{Db, KEY, admission};
use crate::events::EngineEvent;
use crate::model::{BtFileEntry, HlsQualityOption, ResolveVariantOption};
use crate::selection::{BtFileChoice, HostSelection, SelectionOutcome};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Decision,
    Finished,
}

fn step(done: &TaskDone) -> Step {
    match done.phase {
        TaskDonePhase::BtRuleDecision(_) => Step::Decision,
        TaskDonePhase::Finished(_) => Step::Finished,
        _ => panic!("unexpected task event"),
    }
}

struct Dialog {
    rules: bool,
    prompts: mpsc::Sender<oneshot::Sender<BtFileChoice>>,
}

impl Dialog {
    async fn ask(&self, files: &[BtFileEntry]) -> SelectionOutcome<BtFileChoice> {
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|file| file.index == 1));
        let (tx, rx) = oneshot::channel();
        self.prompts.send(tx).await.expect("deliver BT prompt");
        SelectionOutcome::UserChose(rx.await.expect("BT dialog answer"))
    }
}

#[async_trait::async_trait]
impl HostSelection for Dialog {
    fn supports_bt_file_rules(&self) -> bool {
        self.rules
    }

    async fn select_bt_files_with_rule(
        &self,
        _: &str,
        files: &[BtFileEntry],
        _: &str,
        suggested: &[i32],
    ) -> SelectionOutcome<BtFileChoice> {
        assert!(self.rules, "legacy host received a rule prompt");
        assert!(suggested.is_empty(), "neither binary file matches mkv");
        self.ask(files).await
    }

    async fn select_bt_files(
        &self,
        _: &str,
        files: &[BtFileEntry],
        _: &str,
        _: Option<Duration>,
    ) -> SelectionOutcome<BtFileChoice> {
        assert!(!self.rules, "rule-aware host lost the empty suggestion");
        self.ask(files).await
    }

    async fn select_hls_quality(
        &self,
        _: &str,
        _: &[HlsQualityOption],
        _: Duration,
    ) -> SelectionOutcome<i32> {
        panic!("unexpected HLS prompt")
    }

    async fn select_resolve_variant(
        &self,
        _: &str,
        _: &[ResolveVariantOption],
        _: i32,
        _: Duration,
    ) -> SelectionOutcome<i32> {
        panic!("unexpected variant prompt")
    }

    fn provide_hls_selection(&self, _: &str, _: i32) {
        panic!("unexpected HLS answer")
    }

    fn provide_bt_selection(&self, _: &str, _: Vec<i32>) {
        panic!("answers go directly to the open dialog")
    }

    fn provide_variant_selection(&self, _: &str, _: i32) {
        panic!("unexpected variant answer")
    }
}

struct Fixture {
    manager: DownloadManager,
    id: String,
    prompts: mpsc::Receiver<oneshot::Sender<BtFileChoice>>,
    sink: Arc<RecordingSink>,
    events: mpsc::Receiver<TaskDone>,
    work: tempfile::TempDir,
}

impl Fixture {
    async fn start(rules: bool) -> Self {
        Self::create(rules, false).await
    }

    async fn create(rules: bool, import: bool) -> Self {
        let work = tempfile::tempdir().expect("BT test directory");
        let content = work.path().join("pair");
        std::fs::create_dir(&content).expect("source directory");
        for index in 0..2u8 {
            std::fs::write(content.join(format!("{index}.bin")), [index + 7; 32 * 1024])
                .expect("source file");
        }
        let torrent = librqbit::create_torrent(
            &content,
            librqbit::CreateTorrentOptions {
                name: Some("pair"),
                piece_length: Some(16 * 1024),
                ..Default::default()
            },
            &librqbit::spawn_utils::BlockingSpawner::new(1),
        )
        .await
        .expect("create torrent")
        .as_bytes()
        .expect("encode torrent");
        let save = work.path().join("save");
        std::fs::create_dir(&save).expect("save directory");
        let db = Db::connect("sqlite::memory:").await.expect("test database");
        db.set_config(
            KEY,
            r#"{"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":false}"#,
        )
        .await
        .expect("enable unmatched policy");
        let port = std::net::TcpListener::bind(("0.0.0.0", 0))
            .expect("ephemeral port")
            .local_addr()
            .expect("listener address")
            .port();
        let mut manager = bt_test_manager(db, work.path(), bt_test_config(port));
        let sink = Arc::new(RecordingSink::new());
        manager.sink = sink.clone();
        let (tx, prompts) = mpsc::channel(1);
        manager.selector = Arc::new(Dialog { rules, prompts: tx });
        let events = manager.take_done_rx().expect("task events");
        let id = manager
            .create_task(NewTaskSpec {
                save_dir: save.to_string_lossy().into_owned(),
                torrent_file_bytes: torrent.to_vec(),
                bt_rule_import: import,
                unattended_selection: import,
                ..Default::default()
            })
            .await
            .expect("create interactive BT task");
        Self {
            manager,
            id,
            prompts,
            sink,
            events,
            work,
        }
    }

    async fn answer(&mut self, choice: BtFileChoice) {
        timeout(DEADLINE, self.prompts.recv())
            .await
            .expect("BT dialog did not open")
            .expect("dialog channel closed")
            .send(choice)
            .expect("BT dialog withdrawn before answer");
    }

    async fn dispatch(&mut self) -> Step {
        let event = timeout(DEADLINE, self.events.recv())
            .await
            .expect("BT worker did not report back")
            .expect("task event channel closed");
        assert_eq!(event.task_id, self.id);
        let step = step(&event);
        self.manager.on_task_done(event).await;
        step
    }

    async fn finish(&mut self) {
        while self.dispatch().await != Step::Finished {}
        // 空闲会话在后台退出，期间的恢复请求只排队；这里代替事件循环等它退出。
        settle_bt_rebuild(&mut self.manager).await;
    }

    async fn assert_unconfirmed(&self, status: i32, pending: bool) {
        let db = &self.manager.db;
        let task = db.load_task_by_id(&self.id).await.unwrap().unwrap();
        assert_eq!(task.status, status, "{}", task.error_message);
        assert_eq!(db.load_bt_selected_files(&self.id).await.unwrap(), None);
        assert_eq!(
            admission(db, &self.id).await.unwrap().needs_decision(),
            pending
        );
    }
}

#[tokio::test]
async fn cancelled_selection_pauses_and_resume_reopens_the_picker() {
    let mut f = Fixture::start(true).await;
    for _ in 0..2 {
        f.answer(BtFileChoice::default()).await;
        assert_eq!(f.dispatch().await, Step::Decision);
        f.finish().await;
        f.assert_unconfirmed(2, true).await;
        f.manager.resume_task(&f.id).await;
    }
    f.manager.shutdown().await;
}

#[tokio::test]
async fn rejection_can_be_retried_before_finished_is_consumed() {
    let mut f = Fixture::create(true, true).await;
    assert_eq!(f.dispatch().await, Step::Decision);
    let receipt = f.manager.bt_rule_rejection(&f.id).await.unwrap();
    assert_eq!(receipt, Some((1, "bt_rule_no_match")));
    let guard = f.manager.bt_moves.begin(&f.id).unwrap();
    assert!(!f.manager.retry_bt_rule_import(&f.id, 1).await.unwrap());
    drop(guard);
    for key in [
        crate::bt_move::journal_key(&f.id),
        crate::task_edit::storage::MovePlan::journal_key(&f.id),
    ] {
        f.manager.db.set_config(&key, "pending").await.unwrap();
        assert!(!f.manager.retry_bt_rule_import(&f.id, 1).await.unwrap());
        assert_eq!(f.manager.bt_rule_rejection(&f.id).await.unwrap(), receipt);
        f.manager.db.delete_config(&key).await.unwrap();
    }
    assert!(f.manager.retry_bt_rule_import(&f.id, 1).await.unwrap());
    assert!(!f.manager.retry_bt_rule_import(&f.id, 1).await.unwrap());
    f.assert_unconfirmed(2, true).await;
    assert_eq!(f.dispatch().await, Step::Finished);
    f.finish().await;
    assert_eq!(
        f.manager.bt_rule_rejection(&f.id).await.unwrap(),
        Some((2, "bt_rule_no_match"))
    );
    f.manager.shutdown().await;
}

#[tokio::test]
async fn pause_and_resume_win_over_an_unconsumed_directory_failure() {
    let mut f = Fixture::start(true).await;
    let blocked = f.work.path().join("not-a-directory");
    std::fs::write(&blocked, b"file").unwrap();
    f.answer(BtFileChoice {
        indices: vec![1],
        save_dir: Some(blocked.to_string_lossy().into_owned()),
        ..Default::default()
    })
    .await;
    // Hold the result at the actor boundary: the mkdir error is already
    // in flight, so even a final worker-side token check cannot prevent it.
    let failure = timeout(DEADLINE, f.events.recv()).await.unwrap().unwrap();
    assert_eq!(step(&failure), Step::Finished);
    f.manager.pause_task(&f.id).await;
    f.manager.resume_task(&f.id).await;
    f.assert_unconfirmed(2, true).await;
    f.manager.on_task_done(failure).await;
    f.answer(BtFileChoice::default()).await;
    f.finish().await;
    f.assert_unconfirmed(2, true).await;
    f.manager.shutdown().await;
}

#[tokio::test]
async fn priorities_cannot_overwrite_a_choice_during_worker_handoff() {
    let mut f = Fixture::start(true).await;
    f.answer(BtFileChoice {
        indices: vec![1],
        ..Default::default()
    })
    .await;
    // Hold the worker at its preparing progress send after the actor commits the choice.
    let event = timeout(DEADLINE, f.events.recv()).await.unwrap().unwrap();
    assert_eq!(step(&event), Step::Decision);
    let progress = f.manager.progress_tx.channel().clone();
    let permits = progress.try_reserve_many(progress.capacity()).unwrap();
    f.manager.on_task_done(event).await;
    assert!(!f.manager.bt_task_files(&f.id).await.unwrap().editable);
    assert!(matches!(
        f.manager.set_task_file_priorities(&f.id, &[(0, 1)]).await,
        Err(crate::bt_task_files::BtTaskOpError::StateConflict(_))
    ));
    drop(permits);
    f.manager.pause_task(&f.id).await;
    f.finish().await;
    assert_eq!(admission(&f.manager.db, &f.id).await.unwrap().indices, [1]);
    assert!(f.manager.bt_task_files(&f.id).await.unwrap().editable);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn zero_matches_cancel_and_empty_answer_pause_until_manual_subset() {
    let mut f = Fixture::start(true).await;
    for indices in [vec![-1], vec![], vec![2], vec![0, 0]] {
        f.answer(BtFileChoice {
            indices,
            ..Default::default()
        })
        .await;
        f.finish().await;
        f.assert_unconfirmed(2, true).await;
        f.manager.resume_task(&f.id).await;
    }
    f.answer(BtFileChoice {
        indices: vec![1],
        ..Default::default()
    })
    .await;
    assert_eq!(f.dispatch().await, Step::Decision);
    f.manager.pause_task(&f.id).await;
    f.finish().await;
    let saved = admission(&f.manager.db, &f.id).await.unwrap();
    assert!(!saved.needs_decision());
    assert!(!saved.all);
    assert_eq!(saved.indices, [1]);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn directory_change_publishes_committed_location_before_staging() {
    let mut f = Fixture::start(true).await;
    let dir = f.work.path().join("new location");
    let new_dir = dir.to_string_lossy().into_owned();
    f.answer(BtFileChoice {
        indices: vec![1],
        save_dir: Some(new_dir.clone()),
        ..Default::default()
    })
    .await;
    assert_eq!(f.dispatch().await, Step::Decision);
    let task = f.manager.db.load_task_by_id(&f.id).await.unwrap().unwrap();
    assert_eq!(task.save_dir, new_dir);
    assert!(f.sink.events().iter().any(|event| matches!(event,
        EngineEvent::TaskChanged(t) if t.task_id == f.id && t.save_dir == new_dir)));
    let stage = crate::bt_downloader::bt_stage_dir(&new_dir, &f.id);
    timeout(DEADLINE, async {
        while !stage.is_dir() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("new staging location");
    assert!(
        !crate::bt_downloader::bt_stage_dir(&f.work.path().join("save").to_string_lossy(), &f.id)
            .exists()
    );
    f.manager.pause_task(&f.id).await;
    f.finish().await;
    f.manager.shutdown().await;
}

#[tokio::test]
async fn future_snapshot_never_unpauses_a_cached_handle_for_seeding() {
    use crate::bt_seeding::SeedingStopReason;
    let mut f = Fixture::start(true).await;
    f.answer(BtFileChoice {
        indices: vec![1],
        ..Default::default()
    })
    .await;
    assert_eq!(f.dispatch().await, Step::Decision);
    let bt = f.manager.bt_session.clone().unwrap();
    timeout(DEADLINE, async {
        while bt.cached_handle(&f.id).await.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    f.manager.pause_task(&f.id).await;
    f.finish().await;
    let db = &f.manager.db;
    let current: String = sqlx::query_scalar("SELECT bt_rule_state FROM tasks WHERE id=$1")
        .bind(&f.id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    let future = current.replacen("\"formatVersion\":1", "\"formatVersion\":99", 1);
    sqlx::query("UPDATE tasks SET bt_rule_state=$1,status=3 WHERE id=$2")
        .bind(&future)
        .bind(&f.id)
        .execute(db.pool())
        .await
        .unwrap();
    db.update_task_seeding_status(&f.id, SeedingStopReason::RatioReached.as_i32(), "limit")
        .await
        .unwrap();
    let task = db.load_task_by_id(&f.id).await.unwrap().unwrap();
    let handle = bt.cached_handle(&f.id).await.expect("paused handle");
    let uploaded = handle.stats().uploaded_bytes;
    assert!(f.manager.try_resume_seeding(&f.id, &task).await);
    assert!(!bt.has_seeders().await);
    assert_eq!(handle.stats().uploaded_bytes, uploaded);
    assert!(
        !f.manager
            .db
            .list_seed_limits_exempt_ids()
            .await
            .unwrap()
            .contains(&f.id)
    );
    assert_eq!(
        f.manager
            .db
            .load_task_by_id(&f.id)
            .await
            .unwrap()
            .unwrap()
            .seeding_status,
        task.seeding_status
    );
    drop(handle);
    drop(bt);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn invalid_manual_directory_preserves_original_directory_and_pending_rule() {
    let mut f = Fixture::start(true).await;
    let original = f
        .manager
        .db
        .load_task_by_id(&f.id)
        .await
        .unwrap()
        .unwrap()
        .save_dir;
    let file = f.work.path().join("pair/0.bin");
    f.answer(BtFileChoice {
        indices: vec![1],
        save_dir: Some(file.to_string_lossy().into_owned()),
        ..Default::default()
    })
    .await;
    f.finish().await;
    f.assert_unconfirmed(4, true).await;
    assert!(!f.sink.events().iter().any(|event| matches!(event,
        EngineEvent::TaskChanged(t) if t.task_id == f.id && t.save_dir != original)));
    let task = f.manager.db.load_task_by_id(&f.id).await.unwrap().unwrap();
    assert_eq!(task.save_dir, original);
    f.manager.shutdown().await;
}

#[tokio::test]
async fn legacy_host_keeps_original_dialog_without_pending_rule() {
    let mut f = Fixture::start(false).await;
    f.answer(BtFileChoice {
        indices: vec![-1],
        ..Default::default()
    })
    .await;
    f.finish().await;
    f.assert_unconfirmed(2, false).await;
    f.manager.shutdown().await;
}

/// 决定还没被 actor 处理时删除或关停：不得等待自己的答复，迟到的决定也不得复活任务。
#[tokio::test]
async fn unacknowledged_decision_never_blocks_delete_or_shutdown() {
    for delete in [true, false] {
        let mut f = Fixture::create(true, true).await;
        let decision = timeout(DEADLINE, f.events.recv()).await.unwrap().unwrap();
        assert_eq!(step(&decision), Step::Decision);
        timeout(Duration::from_secs(4), async {
            if delete {
                f.manager.delete_task(&f.id, true).await.unwrap();
            } else {
                f.manager.shutdown().await;
            }
        })
        .await
        .expect("blocked on its own actor acknowledgement");
        f.manager.on_task_done(decision).await;
        let task = f.manager.db.load_task_by_id(&f.id).await.unwrap();
        assert_eq!(task.is_none(), delete);
        if let Some(task) = task {
            assert_eq!(task.downloaded_bytes, 0);
            assert_eq!(f.manager.bt_rule_rejection(&f.id).await.unwrap(), None);
        }
        assert!(!f.manager.runs.is_active(&f.id));
        f.manager.shutdown().await;
    }
}
