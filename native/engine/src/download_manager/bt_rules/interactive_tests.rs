use super::super::tests::{bt_test_config, bt_test_manager};
use super::super::{DownloadManager, NewTaskSpec, TaskDone, TaskDonePhase};
use super::{Db, KEY, admission};
use crate::model::{BtFileEntry, HlsQualityOption, ResolveVariantOption};
use crate::selection::{BtFileChoice, HostSelection, SelectionOutcome};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(10);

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
    events: mpsc::Receiver<TaskDone>,
    work: tempfile::TempDir,
}

impl Fixture {
    async fn start(rules: bool) -> Self {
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
        let (tx, prompts) = mpsc::channel(1);
        manager.selector = Arc::new(Dialog { rules, prompts: tx });
        let events = manager.take_done_rx().expect("task events");
        let id = manager
            .create_task(NewTaskSpec {
                save_dir: save.to_string_lossy().into_owned(),
                torrent_file_bytes: torrent.to_vec(),
                ..Default::default()
            })
            .await
            .expect("create interactive BT task");
        Self {
            manager,
            id,
            prompts,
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

    async fn dispatch(&mut self) -> TaskDonePhase {
        let event = timeout(DEADLINE, self.events.recv())
            .await
            .expect("BT worker did not report back")
            .expect("task event channel closed");
        assert_eq!(event.task_id, self.id);
        self.manager.on_task_done(&event).await;
        event.phase
    }

    async fn finish(&mut self) {
        while !matches!(self.dispatch().await, TaskDonePhase::Finished) {}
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
    assert!(matches!(
        f.dispatch().await,
        TaskDonePhase::BtRuleDecision(_)
    ));
    f.manager.pause_task(&f.id).await;
    f.finish().await;
    let saved = admission(&f.manager.db, &f.id).await.unwrap();
    assert!(!saved.needs_decision());
    assert!(!saved.all);
    assert_eq!(saved.indices, [1]);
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
