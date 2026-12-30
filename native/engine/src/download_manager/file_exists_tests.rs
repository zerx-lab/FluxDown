//! 「文件已存在」询问流程的行为测试：假宿主选择器驱动真实的 manager 序幕、
//! 挂起/答复/重入状态机。下载目标指向只接受不应答的本机端口，任务不会真正落盘。

use crate::download_manager::create::dedup_filename_sync;
use crate::download_manager::run_registry::ActiveRun;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use uuid::Uuid;

use tokio::sync::{Mutex as AsyncMutex, mpsc};

use super::*;
use crate::events::{EngineEvent, EventSink};
use crate::file_exists::{ExistsDecision, OverwritePolicy};
use crate::model::{BtFileEntry, HlsQualityOption, ResolveVariantOption};
use crate::selection::{BtFileChoice, FileConflict, FileExistsChoice, SelectionOutcome};

struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _event: EngineEvent) {}
}

/// 可编排答复的假宿主：`can_prompt` 可切换，答复经 channel 注入，询问记录可查。
struct FakeSelector {
    can_prompt: AtomicBool,
    answers: AsyncMutex<mpsc::UnboundedReceiver<FileExistsChoice>>,
    asked: std::sync::Mutex<Vec<FileConflict>>,
}

impl FakeSelector {
    fn new(can_prompt: bool) -> (Arc<Self>, mpsc::UnboundedSender<FileExistsChoice>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                can_prompt: AtomicBool::new(can_prompt),
                answers: AsyncMutex::new(rx),
                asked: std::sync::Mutex::new(Vec::new()),
            }),
            tx,
        )
    }

    fn asked_count(&self) -> usize {
        self.asked.lock().map(|asked| asked.len()).unwrap_or(0)
    }
}

#[async_trait::async_trait]
impl HostSelection for FakeSelector {
    async fn select_hls_quality(
        &self,
        _task_id: &str,
        _options: &[HlsQualityOption],
        _timeout: Duration,
    ) -> SelectionOutcome<i32> {
        SelectionOutcome::NoSelectorConfigured(0)
    }

    async fn select_bt_files(
        &self,
        _task_id: &str,
        _files: &[BtFileEntry],
        _save_dir: &str,
        _timeout: Option<Duration>,
    ) -> SelectionOutcome<BtFileChoice> {
        SelectionOutcome::NoSelectorConfigured(BtFileChoice::default())
    }

    async fn select_resolve_variant(
        &self,
        _task_id: &str,
        _options: &[ResolveVariantOption],
        default_index: i32,
        _timeout: Duration,
    ) -> SelectionOutcome<i32> {
        SelectionOutcome::NoSelectorConfigured(default_index)
    }

    fn provide_hls_selection(&self, _task_id: &str, _selected_index: i32) {}
    fn provide_bt_selection(&self, _task_id: &str, _selected_indices: Vec<i32>) {}
    fn provide_variant_selection(&self, _task_id: &str, _selected_index: i32) {}

    fn can_prompt(&self) -> bool {
        self.can_prompt.load(Ordering::SeqCst)
    }

    async fn select_file_exists(
        &self,
        _task_id: &str,
        conflict: &FileConflict,
        _timeout: Duration,
    ) -> SelectionOutcome<FileExistsChoice> {
        if let Ok(mut asked) = self.asked.lock() {
            asked.push(conflict.clone());
        }
        match self.answers.lock().await.recv().await {
            Some(choice) => SelectionOutcome::UserChose(choice),
            None => std::future::pending().await,
        }
    }
}

struct Fixture {
    mgr: DownloadManager,
    db: Db,
    done_rx: mpsc::Receiver<TaskDone>,
    dir: PathBuf,
    base_url: String,
}

/// 接受连接但永不应答的本机端口：下载器连上后挂住，任务保持「运行中」。
async fn hang_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind hang server");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    format!("http://127.0.0.1:{port}")
}

async fn fixture(
    tag: &str,
    max_concurrent: usize,
    selector: Arc<dyn HostSelection>,
    behavior: FileExistsBehavior,
) -> Fixture {
    let dir = std::env::temp_dir().join(format!("fluxdown_exists_{tag}_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    let db = Db::connect("sqlite::memory:").await.expect("connect db");
    let (mgr, done_rx) = fixture_manager(&db, &dir, max_concurrent, selector, behavior);
    Fixture {
        mgr,
        db,
        done_rx,
        dir,
        base_url: hang_server().await,
    }
}

fn fixture_manager(
    db: &Db,
    dir: &Path,
    max_concurrent: usize,
    selector: Arc<dyn HostSelection>,
    behavior: FileExistsBehavior,
) -> (DownloadManager, mpsc::Receiver<TaskDone>) {
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: dir.to_string_lossy().into_owned(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(NullSink),
        selector,
    )
    .expect("construct manager");
    mgr.set_file_exists_behavior(behavior);
    let done_rx = mgr.take_done_rx().expect("done receiver");
    (mgr, done_rx)
}

impl Fixture {
    fn spec(&self, name: &str) -> NewTaskSpec {
        NewTaskSpec {
            url: format!("{}/{name}", self.base_url),
            save_dir: self.dir.to_string_lossy().into_owned(),
            file_name: name.to_string(),
            hint_file_size: -1,
            ..Default::default()
        }
    }

    fn write_existing(&self, name: &str, body: &[u8]) {
        std::fs::write(self.dir.join(name), body).expect("write existing file");
    }

    /// 消费 TaskDone 直到 `cond` 成立；超时视为失败。
    async fn pump_until(&mut self, what: &str, cond: impl Fn(&DownloadManager) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !cond(&self.mgr) {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for: {what}");
            if let Ok(Some(done)) = tokio::time::timeout(
                remaining.min(Duration::from_millis(50)),
                self.done_rx.recv(),
            )
            .await
            {
                self.mgr.on_task_done(done).await;
            }
        }
    }

    /// 消费 TaskDone 直到任务 DB 状态达到 `status`；超时视为失败。
    async fn pump_until_status(&mut self, id: &str, status: i32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.status(id).await != status {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for status {status}"
            );
            if let Ok(Some(done)) =
                tokio::time::timeout(Duration::from_millis(50), self.done_rx.recv()).await
            {
                self.mgr.on_task_done(done).await;
            }
        }
    }

    async fn status(&self, id: &str) -> i32 {
        self.db
            .load_task_by_id(id)
            .await
            .expect("load task")
            .expect("task exists")
            .status
    }

    async fn name(&self, id: &str) -> String {
        self.db
            .load_task_by_id(id)
            .await
            .expect("load task")
            .expect("task exists")
            .file_name
    }

    async fn decision(&self, id: &str) -> String {
        self.db.get_exists_decision(id).await.expect("decision")
    }
}

fn parked(mgr: &DownloadManager, id: &str) -> bool {
    mgr.runs
        .active(id)
        .is_some_and(|entry| entry.awaiting_decision)
}

#[tokio::test]
async fn recording_flv_explicit_intent_survives_queue_without_probing_or_adoption()
-> Result<(), Box<dyn std::error::Error>> {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("flv", 1, selector.clone(), FileExistsBehavior::Rename).await;
    fx.write_existing("live.flv", b"foreign");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut spec = fx.spec("live");
    spec.url = format!("http://{}/feed.mpd", listener.local_addr()?);
    spec.record_flv = true;
    spec.start_paused = true;
    spec.hint_file_size = 123;
    for invalid in [
        NewTaskSpec {
            method: Some("POST".into()),
            ..spec.clone()
        },
        NewTaskSpec {
            audio_url: Some(spec.url.clone()),
            ..spec.clone()
        },
        NewTaskSpec {
            url: "ftp://example.org/live".into(),
            ..spec.clone()
        },
        NewTaskSpec {
            hls_hint: true,
            ..spec.clone()
        },
    ] {
        assert!(fx.mgr.create_task(invalid).await.is_none());
    }
    let id = fx.mgr.create_task(spec).await.ok_or("create")?;
    let row = fx.db.load_task_by_id(&id).await?.ok_or("missing row")?;
    assert!(row.record_flv);
    assert_eq!(row.file_name, "live.flv");
    assert_eq!(row.segments, 1);
    assert!(
        fx.mgr
            .change_task_url(&id, "https://example.org/new", None)
            .await
            .is_err()
    );
    assert_eq!(
        fx.mgr
            .probes_outstanding
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    fx.mgr.resume_task(&id).await;
    assert_flv_conflict_result(fx, id, listener, &selector).await
}

#[tokio::test]
async fn recording_flv_renames_without_asking_or_overwriting()
-> Result<(), Box<dyn std::error::Error>> {
    for behavior in [FileExistsBehavior::Ask, FileExistsBehavior::Overwrite] {
        for start_paused in [false, true] {
            let (selector, _answers) = FakeSelector::new(true);
            let mut fx = fixture("flv_conflict", 1, selector.clone(), behavior).await;
            fx.write_existing("live.flv", b"foreign");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let mut spec = fx.spec("live.flv");
            spec.url = format!("http://{}/feed.mpd", listener.local_addr()?);
            spec.record_flv = true;
            spec.start_paused = start_paused;
            let id = fx.mgr.create_task(spec).await.ok_or("create recording")?;
            if start_paused {
                fx.mgr.resume_task(&id).await;
            }
            assert_flv_conflict_result(fx, id, listener, &selector).await?;
        }
    }
    Ok(())
}

async fn assert_flv_conflict_result(
    mut fx: Fixture,
    id: String,
    listener: tokio::net::TcpListener,
    selector: &FakeSelector,
) -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    #[cfg(windows)]
    if crate::recording::fixtures::barrier_denied(&fx.dir).await {
        // The recording opens its durable track before issuing the GET.
        fx.pump_until_status(&id, 4).await;
        assert_eq!(selector.asked_count(), 0);
        assert_eq!(fx.name(&id).await, "live (1).flv");
        assert_eq!(std::fs::read(fx.dir.join("live.flv"))?, b"foreign");
        assert!(!fx.dir.join("live (1).flv").try_exists()?);
        assert!(fx.db.recording_journal(&id).await?.is_none());
        return cleanup_flv_fixture(fx).await;
    }

    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await??;
    assert_eq!(fx.name(&id).await, "live (1).flv");
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    assert!(line.starts_with("GET /feed.mpd "));
    let mut other = fx.spec("other.bin");
    other.start_paused = true;
    let other = fx.mgr.create_task(other).await.ok_or("other task")?;
    assert!(matches!(
        fx.mgr.set_priority_task(other).await,
        Err(BoostError::Recording)
    ));
    assert!(fx.mgr.runs.is_active(&id));
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await?, 0);
        if line == "\r\n" {
            break;
        }
        assert!(!line.to_ascii_lowercase().starts_with("range:"));
    }
    let media = b"FLV\x01\x04\0\0\0\x09\0\0\0\0\x08\0\0\x04\0\0\0\0\0\0\0\xaf\0\x12\x10\0\0\0\x0f\x08\0\0\x03\0\0\0\0\0\0\0\xaf\x01\x21\0\0\0\x0e";
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: video/x-flv\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        media.len()
    );
    reader.get_mut().write_all(response.as_bytes()).await?;
    reader.get_mut().write_all(media).await?;
    drop(reader);
    fx.pump_until_status(&id, 3).await;
    assert_eq!(selector.asked_count(), 0);
    let name = fx.name(&id).await;
    assert_eq!(name, "live (1).flv");
    assert_eq!(std::fs::read(fx.dir.join(name))?, media);
    assert_eq!(std::fs::read(fx.dir.join("live.flv"))?, b"foreign");
    assert!(fx.mgr.try_restart_missing_task_file(&id).await.is_err());
    cleanup_flv_fixture(fx).await
}

// The worker's terminal receipt precedes fixture teardown. On Windows a
// removed partial can remain delete-pending briefly while filesystem handles
// finish closing; do not confuse that with a failed recording assertion.
async fn cleanup_flv_fixture(mut fx: Fixture) -> Result<(), Box<dyn std::error::Error>> {
    fx.mgr.shutdown().await;
    fx.db.close().await;
    let dir = fx.dir.clone();
    drop(fx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => return Ok(()),
            Err(error)
                if cfg!(windows)
                    && error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => {
                return Err(format!("FLV fixture cleanup {}: {error}", dir.display()).into());
            }
        }
    }
}

#[tokio::test]
async fn isolated_recording_allows_only_record_deletion() -> Result<(), Box<dyn std::error::Error>>
{
    for batch in [false, true] {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture(
            "isolated_recording",
            1,
            selector,
            FileExistsBehavior::Rename,
        )
        .await;
        let mut spec = fx.spec("live.flv");
        spec.record_flv = true;
        spec.start_paused = true;
        let id = fx.mgr.create_task(spec).await.ok_or("create")?;
        let journal = format!("recording_seal_{id}");
        let checkpoint = format!("hls_resume_{id}");
        fx.db
            .set_config(&journal, "unreadable interrupted intent")
            .await?;
        fx.db
            .set_config(&checkpoint, "unreadable checkpoint")
            .await?;
        fx.write_existing("live.flv", b"published");
        fx.write_existing("live.flv.fdownloading", b"partial");
        fx.mgr.resume_task(&id).await;
        let task = fx.db.load_task_by_id(&id).await?.ok_or("task")?;
        assert_eq!(task.status, 4);
        assert!(task.error_message.contains("remove only the task record"));
        if batch {
            let result = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), true)
                .await?;
            assert_eq!((result.deleted, result.failed), (0, 1));
            let activity = fx
                .db
                .query_task_activity(&crate::model::TaskActivityQuery {
                    task_id: id.clone(),
                    ..Default::default()
                })
                .await?;
            assert!(activity.entries.iter().any(|entry| entry.kind == "warning"
                && entry.message.contains("remove only the task record")));
            let result = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), false)
                .await?;
            assert_eq!((result.deleted, result.failed), (1, 0));
        } else {
            let error = fx
                .mgr
                .delete_task(&id, true)
                .await
                .expect_err("unsafe deletion");
            assert!(error.to_string().contains("remove only the task record"));
            fx.mgr.delete_task(&id, false).await?;
        }
        assert!(fx.db.load_task_by_id(&id).await?.is_none());
        assert!(fx.db.get_config(&journal).await?.is_none());
        assert!(fx.db.get_config(&checkpoint).await?.is_none());
        assert_eq!(std::fs::read(fx.dir.join("live.flv"))?, b"published");
        assert_eq!(
            std::fs::read(fx.dir.join("live.flv.fdownloading"))?,
            b"partial"
        );
        cleanup_flv_fixture(fx).await?;
    }
    Ok(())
}

/// 停录后只改过属性的临时文件仍归本任务，删除时要清掉；换成别的文件则保留。
#[cfg(unix)]
#[tokio::test]
async fn deleting_a_recording_ignores_attribute_changes_but_not_replacement()
-> Result<(), Box<dyn std::error::Error>> {
    for replaced in [false, true] {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture("recording_ctime", 1, selector, FileExistsBehavior::Rename).await;
        let mut spec = fx.spec("live.flv");
        spec.record_flv = true;
        spec.start_paused = true;
        let id = fx.mgr.create_task(spec).await.ok_or("create")?;
        let partial = fx.dir.join("live.flv.fdownloading");
        let mut track = crate::recording::store::Track::open(
            &fx.db,
            &crate::recording::Control::new(&id),
            &partial,
            &format!("hls_resume_{id}"),
            false,
            "flv",
        )
        .await?;
        track.append(1, b"", b"media").await?;
        drop(track);
        if replaced {
            std::fs::rename(&partial, fx.dir.join("original"))?;
            std::fs::write(&partial, b"other")?;
        } else {
            crate::recording::fixtures::change_ctime(&partial)?;
        }
        fx.mgr.delete_task(&id, true).await?;
        assert_eq!(partial.try_exists()?, replaced);
        cleanup_flv_fixture(fx).await?;
    }
    Ok(())
}

/// 盘重新接入后编号变了：内容仍是这段录制就清掉；对不上则文件与任务都保留并说明原因，
/// 只删记录仍可放行。
#[cfg(unix)]
#[tokio::test]
async fn deleting_a_renumbered_recording_checks_its_content()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::file_hash::hidden_birthtime::hide;
    use crate::recording::store::{Track, renumbered};

    for (replaced, batch) in [(false, false), (false, true), (true, false), (true, true)] {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture(
            "recording_renumbered",
            1,
            selector,
            FileExistsBehavior::Rename,
        )
        .await;
        let mut spec = fx.spec("live.mp4");
        spec.start_paused = true;
        let id = fx.mgr.create_task(spec).await.ok_or("create")?;
        let video = fx.dir.join("live.mp4.fdownloading");
        let audio = fx.dir.join("live.audio.fdownloading");
        fx.db
            .record_audio_partial(&id, "live.audio.fdownloading")
            .await?;
        let control = crate::recording::Control::new(&id);
        for (path, prefix) in [(&video, "hls_resume_"), (&audio, "hls_audio_resume_")] {
            let key = format!("{prefix}{id}");
            let mut track = Track::open(&fx.db, &control, path, &key, false, "hls").await?;
            track.append(1, b"", b"media").await?;
            drop(track);
            let raw = fx.db.get_config(&key).await?.ok_or("checkpoint")?;
            fx.db.set_config(&key, &renumbered(&raw)).await?;
        }
        if replaced {
            std::fs::write(&audio, b"other")?;
        }
        let hidden = [hide(&video)?, hide(&audio)?];
        if batch {
            let result = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), true)
                .await?;
            assert_eq!(result.failed, usize::from(replaced));
        } else {
            let result = fx.mgr.delete_task(&id, true).await;
            assert_eq!(result.is_err(), replaced, "{result:?}");
            if let Err(error) = result {
                assert!(error.to_string().contains("remove only the task record"));
            }
        }
        assert_eq!(fx.db.load_task_by_id(&id).await?.is_some(), replaced);
        if replaced {
            if batch {
                let activity = fx
                    .db
                    .query_task_activity(&crate::model::TaskActivityQuery {
                        task_id: id.clone(),
                        ..Default::default()
                    })
                    .await?;
                assert!(activity.entries.iter().any(|entry| entry.kind == "warning"
                    && entry.message.contains("remove only the task record")));
            }
            fx.mgr.delete_task(&id, false).await?;
            assert!(fx.db.load_task_by_id(&id).await?.is_none());
        }
        // 一条轨道对不上，另一条也不能先删掉。
        assert_eq!(video.try_exists()?, replaced);
        assert_eq!(audio.try_exists()?, replaced);
        drop(hidden);
        cleanup_flv_fixture(fx).await?;
    }
    Ok(())
}

#[tokio::test]
async fn recording_flv_failure_cannot_auto_seal_or_retry() -> Result<(), Box<dyn std::error::Error>>
{
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("flv_retry", 1, selector, FileExistsBehavior::Rename).await;
    let mut spec = fx.spec("capture.flv");
    spec.start_paused = true;
    spec.record_flv = true;
    fx.mgr.set_max_auto_retries(2);
    let id = fx.mgr.create_task(spec).await.ok_or("create")?;
    fx.db.update_task_status(&id, 4, "connection reset").await?;
    assert!(!fx.mgr.is_task_in_error(&id).await);
    fx.mgr.resume_task_auto(&id).await;
    assert!(!fx.mgr.runs.is_active(&id));
    assert_eq!(fx.status(&id).await, 4);
    cleanup_flv_fixture(fx).await
}

#[tokio::test]
async fn ask_without_subscriber_renames_without_parking() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("nosub", 1, selector.clone(), FileExistsBehavior::Ask).await;
    fx.write_existing("a.bin", b"old");
    let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
    fx.pump_until("task renamed and running", |mgr| {
        mgr.runs
            .active(&id)
            .is_some_and(|entry| !entry.awaiting_decision)
    })
    .await;
    let name = {
        let mut name = fx.name(&id).await;
        for _ in 0..50 {
            if name != "a.bin" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            name = fx.name(&id).await;
        }
        name
    };
    assert_eq!(name, "a (1).bin");
    assert_eq!(selector.asked_count(), 0);
    assert_eq!(fx.decision(&id).await, "");
}

#[tokio::test]
async fn ask_parks_task_and_releases_slot_for_queued_task() {
    let (selector, _answers) = FakeSelector::new(true);
    let mut fx = fixture("slot", 1, selector.clone(), FileExistsBehavior::Ask).await;
    fx.base_url = fx.base_url.replace("127.0.0.1", "localhost");
    let rules = |ua| {
        crate::site_user_agent::Rules::parse(
            &serde_json::json!([{"domain": "localhost", "includeSubdomains": false, "userAgent": ua}])
                .to_string(),
        )
        .expect("site User-Agent rules")
    };
    fx.mgr.set_site_user_agent_rules(rules("Before-UA"));
    fx.write_existing("a.bin", b"old");
    let a = fx
        .mgr
        .create_task(fx.spec("a.bin"))
        .await
        .expect("create a");
    let b = fx
        .mgr
        .create_task(fx.spec("b.bin"))
        .await
        .expect("create b");
    assert!(fx.mgr.queue.pending.iter().any(|q| q.task_id == b));
    fx.pump_until("a parked and b started", |mgr| {
        parked(mgr, &a) && mgr.runs.is_active(&b) && mgr.queue.pending.is_empty()
    })
    .await;
    assert_eq!(fx.status(&a).await, 0, "parked task keeps pending status");
    assert_eq!(selector.asked_count(), 1);
    let asked = selector.asked.lock().expect("asked").clone();
    assert_eq!(asked[0].file_name, "a.bin");
    assert_eq!(asked[0].rename_preview, "a (1).bin");
    assert_eq!(asked[0].existing_size, Some(3));
    assert!(asked[0].allow_skip);
    fx.mgr.set_site_user_agent_rules(rules("After-UA"));
    let probe_url = reqwest::Url::parse(&fx.base_url).expect("probe URL");
    assert!(fx.mgr.probe_active_identity(&a).is_none());
    assert!(
        fx.mgr
            .probe_active_identity(&b)
            .and_then(|identity| identity.current_for(&probe_url))
            .is_some()
    );
    for (task_id, expected) in [(&a, "After-UA"), (&b, "Before-UA")] {
        let snapshot = fx
            .mgr
            .probe_site_user_agent_rules(Some(task_id))
            .expect("rule snapshot");
        assert_eq!(
            snapshot.for_url(&probe_url).and_then(|ua| ua.to_str().ok()),
            Some(expected)
        );
    }
}

#[tokio::test]
async fn overwrite_answer_keeps_name_and_binds_decision() {
    let (selector, answers) = FakeSelector::new(true);
    let mut fx = fixture("overwrite", 1, selector.clone(), FileExistsBehavior::Ask).await;
    fx.write_existing("a.bin", b"old");
    let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
    fx.pump_until("parked", |mgr| parked(mgr, &id)).await;
    answers.send(FileExistsChoice::Overwrite).expect("answer");
    fx.pump_until("re-entered after answer", |mgr| {
        !parked(mgr, &id) && mgr.runs.is_active(&id)
    })
    .await;
    assert_eq!(fx.decision(&id).await, "overwrite");
    assert_eq!(fx.name(&id).await, "a.bin");
    assert_eq!(selector.asked_count(), 1, "answer must not be asked twice");
    assert_eq!(
        std::fs::read(fx.dir.join("a.bin")).expect("old file"),
        b"old"
    );
}

#[tokio::test]
async fn skip_answer_adopts_existing_file_and_delete_recreate_keeps_it() {
    let (selector, answers) = FakeSelector::new(true);
    let mut fx = fixture("skip", 1, selector, FileExistsBehavior::Ask).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    fx.write_existing("a.bin", b"mine");
    let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
    fx.pump_until("parked", |mgr| parked(mgr, &id)).await;
    answers.send(FileExistsChoice::Skip).expect("answer");
    fx.pump_until_status(&id, 3).await;
    assert_eq!(fx.decision(&id).await, "skip");
    assert!(fx.mgr.has_unowned_existing_path(&id).await);

    // The desktop recreate path deletes the old task, then submits a fresh download.
    fx.mgr
        .delete_task(&id, true)
        .await
        .expect("delete adopted task");
    fx.mgr.set_file_exists_behavior(FileExistsBehavior::Skip);
    let mut replacement = fx.spec("a.bin");
    replacement.fresh_download = true;
    let recreated = fx.mgr.create_task(replacement).await.expect("recreate");
    assert_ne!(recreated, id);
    fx.pump_until_status(&recreated, 3).await;
    assert_eq!(fx.name(&recreated).await, "a (1).bin");
    assert_eq!(
        std::fs::read(fx.dir.join("a.bin")).expect("adopted file survives"),
        b"mine"
    );
    assert_eq!(
        std::fs::read(fx.dir.join("a (1).bin")).expect("new output"),
        b"abc"
    );
    server.abort();
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

/// 答了「跳过」，起跑前旧文件却已消失：自己下载的文件归本任务，不再当作别人的。
#[tokio::test]
async fn a_skip_answer_is_dropped_when_the_file_is_gone() {
    let (selector, answers) = FakeSelector::new(true);
    let mut fx = fixture("skip-gone", 1, selector, FileExistsBehavior::Ask).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    fx.write_existing("a.bin", b"mine");
    let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
    fx.pump_until("parked", |mgr| parked(mgr, &id)).await;
    std::fs::remove_file(fx.dir.join("a.bin")).expect("remove existing");
    answers.send(FileExistsChoice::Skip).expect("answer");
    fx.pump_until_status(&id, 3).await;
    assert_eq!(fx.name(&id).await, "a.bin");
    assert_eq!(fx.decision(&id).await, "");
    fx.mgr.delete_task(&id, true).await.expect("delete");
    assert!(!fx.dir.join("a.bin").exists());
    server.abort();
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

fn checksum_fixture_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind checksum server");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let address = listener.local_addr().expect("checksum server address");
    let listener = tokio::net::TcpListener::from_std(listener).expect("register listener");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            let head = match socket.read_line(&mut line).await {
                Ok(0) | Err(_) => continue,
                Ok(_) => line.starts_with("HEAD "),
            };
            loop {
                line.clear();
                match socket.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line == "\r\n" => break,
                    Ok(_) => {}
                }
            }
            let response: &[u8] = if head {
                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc"
            };
            if let Err(error) = socket.get_mut().write_all(response).await {
                tracing::debug!("checksum fixture connection closed: {error}");
            }
        }
    });
    (format!("http://{address}"), server)
}

const CHECKSUM: &str = "sha256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

async fn redownload_from_missing(fx: &mut Fixture, id: &str) {
    fx.db
        .update_task_status(id, 3, "")
        .await
        .expect("complete fixture record");
    assert!(
        fx.db
            .update_task_file_missing(id, true)
            .await
            .expect("mark output missing")
    );
    fx.mgr
        .restart_missing_task_file(id)
        .await
        .expect("restart missing output");
}

#[tokio::test]
async fn checksum_match_adopts_without_prompt_and_mismatch_cannot_skip() {
    let (selector, answers) = FakeSelector::new(true);
    let mut fx = fixture("checksum", 1, selector.clone(), FileExistsBehavior::Ask).await;
    fx.write_existing("match.bin", b"abc");
    fx.write_existing("mismatch.bin", b"abd");

    let mut spec = fx.spec("match.bin");
    spec.checksum = CHECKSUM.into();
    spec.start_paused = true;
    let matched = fx.mgr.create_task(spec).await.expect("create match");
    fx.db
        .set_exists_decision(&matched, ExistsDecision::Skip.as_db())
        .await
        .expect("persist explicit skip");
    fx.mgr.resume_task(&matched).await;
    fx.pump_until_status(&matched, 3).await;
    let task = fx
        .db
        .load_task_by_id(&matched)
        .await
        .expect("load")
        .expect("task");
    assert_eq!(task.file_hash, CHECKSUM);
    assert!(fx.mgr.has_unowned_existing_path(&matched).await);
    assert_eq!(selector.asked_count(), 0);

    let mut spec = fx.spec("restart.bin");
    spec.checksum = CHECKSUM.into();
    spec.start_paused = true;
    let restart = fx.mgr.create_task(spec).await.expect("create restart");
    fx.mgr.checksum_preludes.insert(
        restart.clone(),
        Arc::new(Mutex::new(ChecksumPartial::Unclaimed)),
    );
    let foreign_partial = format!("restart.bin{}", crate::path_guard::TEMP_EXT);
    fx.write_existing(&foreign_partial, b"another task");
    redownload_from_missing(&mut fx, &restart).await;
    assert_eq!(
        std::fs::read(fx.dir.join(foreign_partial)).expect("foreign partial"),
        b"another task"
    );
    fx.mgr.pause_task(&restart).await;

    // A same-sized replacement has different identity even while the old file is open.
    let candidate = fx.dir.join("match.bin");
    let original = std::fs::File::open(&candidate).expect("open candidate");
    let replacement = fx.dir.join("replacement.bin");
    std::fs::write(&replacement, b"abd").expect("write replacement");
    let replacement = std::fs::File::open(replacement).expect("open replacement");
    assert!(!crate::file_hash::same_file(&original, &replacement).expect("compare identity"));
    drop((original, replacement));

    let mut spec = fx.spec("mismatch.bin");
    spec.checksum = CHECKSUM.into();
    spec.start_paused = true;
    let mismatch = fx.mgr.create_task(spec).await.expect("create mismatch");
    fx.db
        .set_exists_decision(&mismatch, ExistsDecision::Skip.as_db())
        .await
        .expect("persist skip");
    fx.mgr.resume_task(&mismatch).await;
    fx.pump_until("mismatch prompts", |mgr| {
        parked(mgr, &mismatch) && selector.asked_count() == 1
    })
    .await;
    assert!(!selector.asked.lock().expect("asked")[0].allow_skip);
    assert_eq!(fx.decision(&mismatch).await, ExistsDecision::Skip.as_db());
    answers.send(FileExistsChoice::Cancel).expect("cancel");
    fx.pump_until_status(&mismatch, 2).await;

    let partial = format!("match.bin{}", crate::path_guard::TEMP_EXT);
    fx.write_existing(&partial, b"sibling data");
    fx.mgr
        .delete_task(&matched, true)
        .await
        .expect("delete adoption");
    assert_eq!(
        std::fs::read(fx.dir.join("match.bin")).expect("candidate"),
        b"abc"
    );
    assert_eq!(
        std::fs::read(fx.dir.join(partial)).expect("sibling partial"),
        b"sibling data"
    );
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn matching_checksum_does_not_override_rename_or_overwrite() {
    let (selector, _) = FakeSelector::new(true);
    let mut fx = fixture("checksum_policies", 1, selector, FileExistsBehavior::Rename).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    for (behavior, name, expected) in [
        (FileExistsBehavior::Rename, "rename.bin", "rename (1).bin"),
        (
            FileExistsBehavior::Overwrite,
            "overwrite.bin",
            "overwrite.bin",
        ),
    ] {
        fx.mgr.set_file_exists_behavior(behavior);
        for (prefix, hint, checksum) in [
            ("", -1, CHECKSUM),
            ("known-", 3, CHECKSUM),
            ("staged-", 3, ""),
        ] {
            let name = format!("{prefix}{name}");
            let expected = format!("{prefix}{expected}");
            fx.write_existing(&name, b"abc");
            let mut spec = fx.spec(&name);
            spec.hint_file_size = hint;
            spec.checksum = checksum.into();
            let id = fx.mgr.create_task(spec).await.expect("create");
            fx.pump_until_status(&id, 3).await;
            assert_eq!(fx.name(&id).await, expected);
            assert!(!fx.mgr.has_unowned_existing_path(&id).await);
            assert_eq!(
                std::fs::read(fx.dir.join(expected)).expect("written file"),
                b"abc"
            );
        }
    }
    server.abort();
    assert!(server.await.expect_err("server aborted").is_cancelled());
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn recreated_redownload_keeps_fresh_bytes_despite_matching_local_files() {
    let (selector, _) = FakeSelector::new(false);
    let mut fx = fixture("fresh_recreate", 1, selector, FileExistsBehavior::Skip).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    fx.write_existing("history.bin", b"abc");
    for (name, checksum, start_paused, expected) in [
        ("fresh.bin", CHECKSUM, false, "fresh.bin"),
        ("history.bin", "", true, "history (1).bin"),
    ] {
        let mut spec = fx.spec(name);
        // Size and expected digest would allow reusing history.bin before any HTTP request.
        spec.hint_file_size = 3;
        spec.checksum = checksum.into();
        spec.start_paused = start_paused;
        spec.fresh_download = true;
        let id = fx.mgr.create_task(spec).await.expect("create fresh task");
        if start_paused {
            fx.mgr.resume_task(&id).await;
        }
        fx.pump_until_status(&id, 3).await;
        let task = fx.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(task.file_name, expected);
        assert!(!task.duplicate_download);
        assert_eq!(std::fs::read(fx.dir.join(expected)).unwrap(), b"abc");
        fx.pump_until("fresh task retired", |manager| !manager.runs.is_active(&id))
            .await;
    }
    assert_eq!(std::fs::read(fx.dir.join("history.bin")).unwrap(), b"abc");
    server.abort();
    assert!(server.await.expect_err("server aborted").is_cancelled());
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn checksum_redownload_does_not_adopt_the_replacement_file() {
    let (selector, _) = FakeSelector::new(false);
    let mut fx = fixture("checksum_redownload", 1, selector, FileExistsBehavior::Skip).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    fx.write_existing("match.bin", b"abc");
    let mut spec = fx.spec("match.bin");
    spec.checksum = CHECKSUM.into();
    let id = fx.mgr.create_task(spec).await.expect("create");
    fx.pump_until_status(&id, 3).await;
    fx.pump_until("adopted task retired", |mgr| !mgr.runs.is_active(&id))
        .await;
    std::fs::remove_file(fx.dir.join("match.bin")).expect("remove adopted file");
    assert!(
        fx.db
            .update_task_file_missing(&id, true)
            .await
            .expect("mark missing")
    );
    fx.write_existing("match.bin", b"abc");
    fx.mgr
        .restart_missing_task_file(&id)
        .await
        .expect("restart");
    fx.pump_until_status(&id, 3).await;
    assert_eq!(fx.name(&id).await, "match (1).bin");
    assert!(!fx.mgr.has_unowned_existing_path(&id).await);
    assert_eq!(
        std::fs::read(fx.dir.join("match.bin")).expect("replacement"),
        b"abc"
    );
    server.abort();
    assert!(server.await.expect_err("server aborted").is_cancelled());
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn redownload_does_not_delete_an_adopted_name() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("adopted_restart", 1, selector, FileExistsBehavior::Skip).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    fx.write_existing("adopted.bin", b"user file");
    let id = fx
        .mgr
        .create_task(fx.spec("adopted.bin"))
        .await
        .expect("create");
    fx.pump_until_status(&id, 3).await;
    fx.pump_until("adopted task retired", |mgr| {
        mgr.redownload_worker_generation(&id).is_none()
    })
    .await;
    assert!(fx.mgr.has_unowned_existing_path(&id).await);
    // The missing output can be replaced between the DB update and redownload.
    std::fs::remove_file(fx.dir.join("adopted.bin")).expect("remove adopted file");
    assert!(
        fx.db
            .update_task_file_missing(&id, true)
            .await
            .expect("mark missing")
    );
    fx.write_existing("adopted.bin", b"user replacement");
    fx.mgr
        .restart_missing_task_file(&id)
        .await
        .expect("restart");
    fx.pump_until_status(&id, 3).await;
    assert_eq!(fx.name(&id).await, "adopted (1).bin");
    assert!(!fx.mgr.has_unowned_existing_path(&id).await);
    fx.mgr
        .delete_task(&id, true)
        .await
        .expect("delete restarted task");
    assert_eq!(
        std::fs::read(fx.dir.join("adopted.bin")).expect("keep replacement"),
        b"user replacement"
    );
    server.abort();
    assert!(server.await.expect_err("server aborted").is_cancelled());
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn failed_missing_restart_reset_leaves_adoption_protected() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("restart_rollback", 1, selector, FileExistsBehavior::Skip).await;
    fx.write_existing("adopted.bin", b"abc");
    let mut spec = fx.spec("adopted.bin");
    spec.checksum = CHECKSUM.into();
    let id = fx.mgr.create_task(spec).await.expect("create");
    fx.pump_until_status(&id, 3).await;
    fx.pump_until("adopted task retired", |mgr| {
        mgr.redownload_worker_generation(&id).is_none()
    })
    .await;
    std::fs::remove_file(fx.dir.join("adopted.bin")).expect("remove adopted file");
    assert!(
        fx.db
            .update_task_file_missing(&id, true)
            .await
            .expect("mark missing")
    );
    fx.write_existing("adopted.bin", b"replacement");
    fx.db
        .insert_segments(&id, &[(0, 0, 2)])
        .await
        .expect("seed checkpoint");
    sqlx::query(
        "CREATE TRIGGER reject_restart BEFORE DELETE ON task_segments
         BEGIN SELECT RAISE(FAIL, 'reject restart'); END",
    )
    .execute(fx.db.pool())
    .await
    .expect("inject restart failure");
    fx.mgr
        .restart_missing_task_file(&id)
        .await
        .expect_err("trigger rejects checkpoint removal");
    assert_eq!(fx.status(&id).await, 3);
    assert!(fx.mgr.has_unowned_existing_path(&id).await);
    assert!(
        fx.db
            .has_segment_checkpoint(&id)
            .await
            .expect("original checkpoint")
    );
    sqlx::query("DROP TRIGGER reject_restart")
        .execute(fx.db.pool())
        .await
        .expect("remove fault injection");
    fx.mgr
        .delete_task(&id, true)
        .await
        .expect("delete adopted task");
    assert_eq!(
        std::fs::read(fx.dir.join("adopted.bin")).expect("protected file"),
        b"replacement"
    );
}

#[tokio::test]
async fn checksum_worker_timeout_keeps_candidate_and_foreign_partial() {
    async fn check(batch: bool) {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture("checksum_timeout", 1, selector, FileExistsBehavior::Skip).await;
        let mut spec = fx.spec("candidate.bin");
        spec.start_paused = true;
        spec.checksum = CHECKSUM.into();
        let id = fx.mgr.create_task(spec).await.expect("create");
        fx.db
            .update_task_status(&id, 5, "")
            .await
            .expect("preparing");
        // The read-only prelude is blocked, with no paths or bytes claimed by this task.
        fx.mgr
            .checksum_preludes
            .insert(id.clone(), Arc::new(Mutex::new(ChecksumPartial::Unclaimed)));
        let (release, stopped) = tokio::sync::oneshot::channel();
        fx.mgr.runs.insert_active(
            id.clone(),
            ActiveRun {
                awaiting_decision: false,
                site_user_agent_rules: None,
                active_identity: None,
                recording: None,
                token: CancellationToken::new(),
                generation: 1,
                handle: Some(tokio::spawn(async move {
                    stopped.await.expect("release worker");
                })),
                is_bt: false,
                queue_id: String::new(),
            },
        );
        let partial = format!("candidate.bin{}", crate::path_guard::TEMP_EXT);
        fx.write_existing("candidate.bin", b"abc");
        fx.write_existing(&partial, b"sibling data");
        let reserved = fx.dir.join(&partial);
        lock_reserved(&fx.mgr.reserved_temp_paths).insert(reserved.clone());
        if batch {
            let outcome = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), true)
                .await
                .expect("batch delete");
            assert_eq!((outcome.deleted, outcome.failed), (0, 1));
        } else {
            assert!(matches!(
                fx.mgr.delete_task(&id, true).await,
                Err(DeleteTaskError::Cleanup(_))
            ));
        }
        assert!(fx.db.load_task_by_id(&id).await.expect("load").is_some());
        assert_eq!(
            std::fs::read(&reserved).expect("sibling partial"),
            b"sibling data"
        );
        assert!(lock_reserved(&fx.mgr.reserved_temp_paths).contains(&reserved));
        release.send(()).expect("worker was not aborted");
        fx.mgr
            .delete_task(&id, true)
            .await
            .expect("delete after stop");
        assert!(fx.db.load_task_by_id(&id).await.expect("load").is_none());
        assert_eq!(
            std::fs::read(fx.dir.join("candidate.bin")).expect("candidate"),
            b"abc"
        );
        assert_eq!(
            std::fs::read(&reserved).expect("sibling partial"),
            b"sibling data"
        );
        assert!(lock_reserved(&fx.mgr.reserved_temp_paths).contains(&reserved));
        fx.mgr.shutdown().await;
        std::fs::remove_dir_all(&fx.dir).expect("cleanup");
    }
    tokio::join!(check(false), check(true));
}

#[tokio::test]
async fn delete_timeout_keeps_owned_partial_and_record_until_worker_exits() {
    async fn check(batch: bool) {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture("delete_timeout", 1, selector, FileExistsBehavior::Rename).await;
        let mut spec = fx.spec("owned.bin");
        spec.start_paused = true;
        let id = fx.mgr.create_task(spec).await.expect("create");
        let partial = format!("owned.bin{}", crate::path_guard::TEMP_EXT);
        fx.write_existing(&partial, b"owned partial");
        fx.db
            .record_http_partial(&id, &partial)
            .await
            .expect("register owned partial");
        let (release, stopped) = tokio::sync::oneshot::channel();
        fx.mgr.runs.insert_active(
            id.clone(),
            ActiveRun {
                awaiting_decision: false,
                site_user_agent_rules: None,
                active_identity: None,
                recording: None,
                token: CancellationToken::new(),
                generation: 1,
                handle: Some(tokio::spawn(async move {
                    stopped.await.expect("release worker");
                })),
                is_bt: false,
                queue_id: String::new(),
            },
        );
        fx.write_existing("owned.bin", b"shared output");
        fx.db
            .update_task_status(&id, 1, "")
            .await
            .expect("mark downloading");
        if batch {
            let mut sibling = fx.spec("owned.bin");
            sibling.url = format!("{}/sibling", fx.base_url);
            sibling.start_paused = true;
            let sibling = fx.mgr.create_task(sibling).await.expect("create sibling");
            fx.db
                .update_task_status(&sibling, 3, "")
                .await
                .expect("complete sibling");
            let result = fx
                .mgr
                .delete_tasks_batch(&[id.clone(), sibling.clone()], true)
                .await
                .expect("batch result");
            assert_eq!((result.deleted, result.failed), (1, 1));
            assert!(
                fx.db
                    .load_task_by_id(&sibling)
                    .await
                    .expect("load sibling")
                    .is_none()
            );
            assert_eq!(
                std::fs::read(fx.dir.join("owned.bin")).expect("shared output"),
                b"shared output"
            );
        } else {
            assert!(matches!(
                fx.mgr.delete_task(&id, true).await,
                Err(DeleteTaskError::Cleanup(_))
            ));
        }
        let kept = fx
            .db
            .load_task_by_id(&id)
            .await
            .unwrap()
            .expect("record kept");
        // 超时后不能停在「下载中」却没有 worker：转入暂停，等迟到的 TaskDone 收尾。
        assert_eq!(kept.status, 2);
        assert!(!fx.mgr.runs.is_active(&id));
        assert!(fx.mgr.runs.is_stopping(&id));
        assert_eq!(
            std::fs::read(fx.dir.join(&partial)).unwrap(),
            b"owned partial"
        );
        release.send(()).expect("worker still owns its stop signal");
        fx.mgr
            .delete_task(&id, true)
            .await
            .expect("retry after stop");
        assert!(fx.db.load_task_by_id(&id).await.unwrap().is_none());
        assert!(!fx.dir.join(&partial).exists());
        fx.mgr.shutdown().await;
        std::fs::remove_dir_all(&fx.dir).expect("clean fixture");
    }

    tokio::join!(check(false), check(true));
}

#[tokio::test]
async fn hls_retry_finalizes_after_delete_timeout_and_stale_done() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    async fn check(batch: bool, pause_first: bool) {
        const SEGMENT: &[u8] = b"recorded segment";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                let body: &[u8] = match line.split_whitespace().nth(1) {
                    Some("/live.m3u8") => {
                        b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:1,\nsegment.ts\n"
                    }
                    Some("/segment.ts") => SEGMENT,
                    path => panic!("unexpected HLS request: {path:?}"),
                };
                loop {
                    line.clear();
                    if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.get_mut().write_all(header.as_bytes()).await.unwrap();
                socket.get_mut().write_all(body).await.unwrap();
            }
        });

        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture("hls_retry", 1, selector, FileExistsBehavior::Rename).await;
        fx.base_url = base_url;
        let mut progress = fx.mgr.take_progress_rx().unwrap();
        let mut spec = fx.spec("live.ts");
        spec.url = format!("{}/live.m3u8", fx.base_url);
        spec.start_paused = true;
        let id = fx.mgr.create_task(spec).await.unwrap();

        // The first worker stalls before live recording, then fails without ever reading
        // its discard token. Keep its completion queued until after the retry is spawned.
        let (release, stopped) = tokio::sync::oneshot::channel();
        let done_tx = fx.mgr.done_tx.clone();
        let old_id = id.clone();
        let generation = fx.mgr.runs.next_generation();
        let discard = crate::recording::Control::new(&id);
        fx.mgr.runs.insert_active(
            id.clone(),
            ActiveRun {
                awaiting_decision: false,
                site_user_agent_rules: None,
                active_identity: None,
                token: CancellationToken::new(),
                recording: Some(discard.clone()),
                generation,
                handle: Some(tokio::spawn(async move {
                    stopped.await.unwrap();
                    done_tx
                        .send(TaskDone::finished(
                            old_id,
                            generation,
                            WorkerOutcome::failed("playlist failure"),
                        ))
                        .await
                        .unwrap();
                })),
                is_bt: false,
                queue_id: String::new(),
            },
        );
        if pause_first {
            fx.mgr.pause_task(&id).await;
            fx.mgr.resume_task(&id).await;
            assert!(fx.mgr.runs.is_stopping(&id), "resume waits for old writer");
        } else if batch {
            let result = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), true)
                .await
                .unwrap();
            assert_eq!((result.deleted, result.failed), (0, 1));
        } else {
            assert!(matches!(
                fx.mgr.delete_task(&id, true).await,
                Err(DeleteTaskError::Cleanup(_))
            ));
        }
        assert_eq!(discard.is_deleted(), !pause_first);
        release.send(()).unwrap();
        let old_done = tokio::time::timeout(Duration::from_secs(5), fx.done_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if !pause_first && batch {
            fx.mgr.batch_resume(std::slice::from_ref(&id)).await;
        } else if !pause_first {
            fx.mgr.resume_task(&id).await;
        }
        fx.mgr.on_task_done(old_done).await;

        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(update) = progress.recv().await {
                if update.task_id == id && update.status == 1 && update.downloaded_bytes > 0 {
                    return;
                }
            }
            panic!("progress closed before the retry recorded a segment");
        })
        .await
        .expect("the retry records the live segment");
        fx.mgr.pause_task(&id).await;
        fx.pump_until_status(&id, 3).await;
        assert_eq!(
            std::fs::read(fx.dir.join(fx.name(&id).await)).unwrap(),
            SEGMENT
        );

        fx.mgr.shutdown().await;
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }

    tokio::join!(check(false, false), check(true, false), check(false, true));
}

#[tokio::test]
async fn deleting_paused_hls_waits_for_recording_to_discard() {
    check_paused_hls_stop(true).await;
}

#[tokio::test]
async fn paused_hls_waits_for_writer_and_preserves_recording() {
    check_paused_hls_stop(false).await;
}

async fn check_paused_hls_stop(delete: bool) {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("hls_cancel_delete", 1, selector, FileExistsBehavior::Rename).await;
    let mut spec = fx.spec("live.m3u8");
    spec.start_paused = true;
    let id = fx.mgr.create_task(spec).await.unwrap();
    let stop = CancellationToken::new();
    let discard = crate::recording::Control::new(&id);
    let worker_stop = stop.clone();
    let worker_discard = discard.clone();
    let (release, released) = tokio::sync::oneshot::channel();
    let (exited, mut exit) = tokio::sync::oneshot::channel();
    fx.mgr.runs.insert_active(
        id.clone(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            token: stop,
            recording: Some(discard.clone()),
            generation: 1,
            handle: Some(tokio::spawn(async move {
                worker_stop.cancelled().await;
                tokio::select! {
                    () = async { while !worker_discard.is_deleted() { tokio::task::yield_now().await; } } => {}
                    released = released => released.unwrap(),
                }
                exited.send(()).unwrap();
            })),
            is_bt: false,
            queue_id: String::new(),
        },
    );
    fx.mgr.pause_task(&id).await;
    assert!(
        !discard.is_deleted(),
        "pause alone still saves the recording"
    );
    if delete {
        fx.mgr.delete_task(&id, true).await.unwrap();
        assert!(discard.is_deleted(), "delete must discard the recording");
        assert_eq!(exit.try_recv(), Ok(()), "delete must await the writer");
        assert!(fx.db.load_task_by_id(&id).await.unwrap().is_none());
    } else {
        fx.mgr.pause_task(&id).await;
        assert!(fx.mgr.runs.is_stopping(&id), "pause must await the writer");
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), exit)
            .await
            .unwrap()
            .unwrap();
        fx.mgr
            .on_task_done(TaskDone::finished(id.clone(), 1, WorkerOutcome::Cancelled))
            .await;
        assert_eq!(fx.status(&id).await, 2, "pause must not be lost");
        assert!(!discard.is_deleted());
    }
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(&fx.dir).unwrap();
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn checksum_delete_retries_an_owned_partial_after_timeout() {
    tokio::join!(
        check_delete_retry(false, false),
        check_delete_retry(true, false)
    );
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn checksum_delete_retries_a_partial_unreadable_at_worker_exit() {
    tokio::join!(
        check_delete_retry(false, true),
        check_delete_retry(true, true)
    );
}

#[cfg(any(unix, windows))]
async fn check_delete_retry(batch: bool, worker_exits: bool) {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    // Unix root bypasses the permissions used to force the I/O failure.
    #[cfg(unix)]
    // SAFETY: geteuid takes no arguments and has no memory preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture(
        "checksum_delete_retry",
        1,
        selector,
        FileExistsBehavior::Rename,
    )
    .await;
    let mut spec = fx.spec("owned.bin");
    spec.checksum = CHECKSUM.into();
    spec.start_paused = true;
    let id = fx.mgr.create_task(spec).await.expect("create paused");
    let partial = format!("owned.bin{}", crate::path_guard::TEMP_EXT);
    fx.write_existing(&partial, b"owned");
    let path = fx.dir.join(partial);
    let reservation = ReservedTempPath::try_new(&fx.mgr.reserved_temp_paths, path.clone())
        .expect("reserve partial");
    let claim = Arc::new(Mutex::new(ChecksumPartial::Reserved {
        reservation,
        hls_http_fallback: false,
    }));
    fx.mgr
        .checksum_preludes
        .insert(id.clone(), Arc::clone(&claim));
    let token = CancellationToken::new();
    let (release, stopped) = tokio::sync::oneshot::channel();
    let handle = if worker_exits {
        let cancel = token.clone();
        let done_tx = fx.mgr.done_tx.clone();
        let id = id.clone();
        tokio::spawn(async move {
            cancel.cancelled().await;
            finish_worker_reservation(Some(&claim)).await;
            done_tx
                .send(TaskDone::committed(id, 1))
                .await
                .expect("send completion");
        })
    } else {
        tokio::spawn(async move { stopped.await.expect("release worker") })
    };
    fx.mgr.runs.insert_active(
        id.clone(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            recording: None,
            token: token.clone(),
            generation: 1,
            handle: Some(handle),
            is_bt: false,
            queue_id: String::new(),
        },
    );

    #[cfg(unix)]
    let blocked_path = if worker_exits {
        path.clone()
    } else {
        fx.dir.clone()
    };
    #[cfg(unix)]
    let original = {
        let permissions = std::fs::metadata(&blocked_path)
            .expect("blocked path")
            .permissions();
        let denied = if worker_exits { 0o444 } else { 0o222 };
        std::fs::set_permissions(
            &blocked_path,
            std::fs::Permissions::from_mode(permissions.mode() & !denied),
        )
        .expect("deny partial read or unlink");
        permissions
    };
    #[cfg(windows)]
    let locked = {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let sharing = if worker_exits {
            0
        } else {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        };
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(sharing)
            .open(&path)
            .expect("deny partial read or unlink")
    };

    // Cover both orders: the manager processes TaskDone before deleting,
    // or it joins the worker itself while processing the delete request.
    if worker_exits && !batch {
        token.cancel();
        fx.pump_until("worker exited", |mgr| !mgr.runs.is_active(&id))
            .await;
    }
    let first_failed = if batch {
        fx.mgr
            .delete_tasks_batch(std::slice::from_ref(&id), false)
            .await
            .is_ok_and(|outcome| outcome.deleted == 0 && outcome.failed == 1)
    } else {
        matches!(
            fx.mgr.delete_task(&id, false).await,
            Err(DeleteTaskError::Cleanup(_))
        )
    };
    #[cfg(unix)]
    std::fs::set_permissions(blocked_path, original).expect("restore test permissions");
    #[cfg(windows)]
    drop(locked);

    assert!(
        first_failed,
        "a live worker or inaccessible partial must block deletion"
    );
    assert!(fx.db.load_task_by_id(&id).await.expect("load").is_some());
    assert_eq!(std::fs::read(&path).expect("partial remains"), b"owned");
    assert!(
        lock_reserved(&fx.mgr.reserved_temp_paths).contains(&path),
        "the live worker or unresolved identity must keep the reservation"
    );
    if !worker_exits {
        release.send(()).expect("worker was not aborted");
    }
    if batch {
        let outcome = fx
            .mgr
            .delete_tasks_batch(std::slice::from_ref(&id), false)
            .await
            .expect("retry batch delete");
        assert_eq!((outcome.deleted, outcome.failed), (1, 0));
    } else {
        fx.mgr.delete_task(&id, false).await.expect("retry delete");
    }
    assert!(!path.exists(), "retry must remove the original partial");
    assert!(!lock_reserved(&fx.mgr.reserved_temp_paths).contains(&path));
    assert!(fx.db.load_task_by_id(&id).await.expect("load").is_none());
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn checksum_task_with_zero_recorded_bytes_cleans_its_own_partial() {
    async fn check(batch: bool) {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture(
            "checksum_zero_bytes",
            1,
            selector,
            FileExistsBehavior::Rename,
        )
        .await;
        // Keep the metadata request inside the startup prelude under test control.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        fx.base_url = format!("http://{}", listener.local_addr().expect("address"));
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).await.expect("request") > 0);
            accepted_tx.send(()).expect("accepted");
            release_rx.await.expect("release");
            if let Err(error) = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
                .await
            {
                tracing::debug!("cancelled probe closed: {error}");
            }
        });
        let mut spec = fx.spec("own");
        spec.start_paused = true;
        spec.checksum = CHECKSUM.into();
        let id = fx.mgr.create_task(spec).await.expect("create");
        // Avoid a creation-time background probe, but enable the resumed prelude's
        // missing-extension probe before it can claim its output name.
        fx.db
            .set_task_range_verified(&id, true)
            .await
            .expect("range state");
        // The previous worker left a partial before any progress was saved.
        let partial = format!("own{}", crate::path_guard::TEMP_EXT);
        fx.write_existing(&partial, b"unreported bytes");
        let path = fx.dir.join(&partial);
        let file = std::fs::File::open(&path).expect("open own partial");
        fx.mgr.checksum_preludes.insert(
            id.clone(),
            Arc::new(Mutex::new(ChecksumPartial::Retained {
                path,
                file: Arc::new(file),
                hls_http_fallback: false,
            })),
        );
        // Cancel the resume probe before it writes; the retained partial still belongs to us.
        fx.mgr.resume_task(&id).await;
        tokio::time::timeout(Duration::from_secs(5), accepted_rx)
            .await
            .expect("probe connected")
            .expect("accepted");
        fx.mgr.pause_task(&id).await;
        release_tx.send(()).expect("release probe");
        fx.pump_until("retry stopped", |mgr| {
            !mgr.runs.is_active(&id) && !mgr.runs.is_stopping(&id)
        })
        .await;
        server.await.expect("server stopped");
        if batch {
            let outcome = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), false)
                .await
                .expect("batch delete");
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            fx.mgr.delete_task(&id, false).await.expect("delete");
        }
        assert!(
            !fx.dir.join(&partial).exists(),
            "owned partial must be cleaned"
        );
        assert!(fx.db.load_task_by_id(&id).await.expect("load").is_none());
        fx.mgr.shutdown().await;
        std::fs::remove_dir_all(&fx.dir).expect("cleanup");
    }
    tokio::join!(check(false), check(true));
}

#[tokio::test]
async fn resume_keeps_the_name_of_a_registered_zero_byte_partial() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture(
        "owned_zero_byte_resume",
        1,
        selector,
        FileExistsBehavior::Rename,
    )
    .await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    let mut spec = fx.spec("owned.bin");
    spec.start_paused = true;
    let id = fx.mgr.create_task(spec).await.expect("create task");
    let partial = format!("owned.bin{}", crate::path_guard::TEMP_EXT);
    fx.write_existing(&partial, b"");
    fx.db
        .record_http_partial(&id, &partial)
        .await
        .expect("register partial");
    fx.mgr.resume_task(&id).await;
    fx.pump_until_status(&id, 3).await;
    assert_eq!(fx.name(&id).await, "owned.bin");
    assert_eq!(
        std::fs::read(fx.dir.join("owned.bin")).expect("output"),
        b"abc"
    );
    assert!(!fx.dir.join(&partial).exists());
    server.abort();
    assert!(server.await.expect_err("server aborted").is_cancelled());
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(&fx.dir).expect("clean fixture");
}

#[tokio::test]
async fn batch_delete_uses_the_name_claimed_when_the_worker_exits() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture(
        "delete_during_restart_claim",
        1,
        selector,
        FileExistsBehavior::Rename,
    )
    .await;
    let mut spec = fx.spec("candidate.bin");
    spec.start_paused = true;
    let id = fx
        .mgr
        .create_task(spec)
        .await
        .expect("create restarting task");
    fx.db
        .update_task_status(&id, 3, "")
        .await
        .expect("complete task");
    assert!(
        fx.db
            .update_task_file_missing(&id, true)
            .await
            .expect("mark missing")
    );
    assert!(
        fx.db
            .reset_missing_task_for_restart(&id, false)
            .await
            .expect("queue restart")
    );

    let old_partial = format!("candidate.bin{}", crate::path_guard::TEMP_EXT);
    let new_partial = fx
        .dir
        .join(format!("candidate (1).bin{}", crate::path_guard::TEMP_EXT));
    fx.write_existing(&old_partial, b"another task's partial");
    let token = CancellationToken::new();
    let cancelled = token.clone();
    let db = fx.db.clone();
    let task_id = id.clone();
    let path = new_partial.clone();
    let handle = tokio::spawn(async move {
        // A name write already in flight can commit as the worker shuts down.
        cancelled.cancelled().await;
        assert!(
            db.bind_missing_task_restart(&task_id, "candidate (1).bin")
                .await
                .expect("finish claiming the new name")
        );
        tokio::fs::write(path, b"own partial")
            .await
            .expect("write new partial");
        db.insert_segments(&task_id, &[(0, 0, 10)])
            .await
            .expect("persist the new path's checkpoint");
    });
    fx.mgr.runs.insert_active(
        id.clone(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            recording: None,
            token,
            generation: 1,
            handle: Some(handle),
            is_bt: false,
            queue_id: String::new(),
        },
    );

    let outcome = fx
        .mgr
        .delete_tasks_batch(&[id], true)
        .await
        .expect("batch delete");
    assert_eq!(outcome.deleted, 1);
    assert_eq!(
        std::fs::read(fx.dir.join(old_partial)).expect("old partial"),
        b"another task's partial"
    );
    assert!(!new_partial.exists(), "the claimed partial must be deleted");
}

#[tokio::test]
async fn checksum_task_does_not_reuse_or_remove_a_replaced_partial() {
    async fn check(restart: bool) {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture("checksum_replaced", 1, selector, FileExistsBehavior::Rename).await;
        let (url, server) = checksum_fixture_server();
        fx.base_url = url;
        let mut spec = fx.spec("shared.bin");
        spec.start_paused = true;
        spec.checksum = CHECKSUM.into();
        let id = fx.mgr.create_task(spec).await.expect("create paused");
        let partial = format!("shared.bin{}", crate::path_guard::TEMP_EXT);
        let path = fx.dir.join(&partial);
        fx.write_existing(&partial, b"abc");
        let old = std::fs::File::open(&path).expect("open original partial");
        fx.mgr.checksum_preludes.insert(
            id.clone(),
            Arc::new(Mutex::new(ChecksumPartial::Retained {
                path: path.clone(),
                file: Arc::new(old),
                hls_http_fallback: false,
            })),
        );
        // Keep the old inode available without presenting it as a finished reuse candidate.
        let displaced = fx
            .dir
            .join(format!("old-partial{}", crate::path_guard::TEMP_EXT));
        std::fs::rename(&path, &displaced).expect("move original partial aside");
        fx.write_existing(&partial, b"xyz");

        if restart {
            redownload_from_missing(&mut fx, &id).await;
        } else {
            fx.mgr.resume_task(&id).await;
        }
        fx.pump_until_status(&id, 3).await;
        assert_eq!(fx.name(&id).await, "shared (1).bin");
        assert_eq!(std::fs::read(&path).expect("read sibling partial"), b"xyz");
        assert_eq!(
            std::fs::read(fx.dir.join("shared (1).bin")).expect("read new result"),
            b"abc"
        );
        fx.pump_until("worker retired", |mgr| !mgr.runs.is_active(&id))
            .await;
        fx.mgr.delete_task(&id, true).await.expect("delete result");
        assert!(!fx.dir.join("shared (1).bin").exists());
        assert_eq!(
            std::fs::read(&path).expect("preserve sibling partial"),
            b"xyz"
        );
        assert_eq!(
            std::fs::read(displaced).expect("preserve original inode"),
            b"abc"
        );
        server.abort();
        assert!(server.await.expect_err("server aborted").is_cancelled());
        fx.mgr.shutdown().await;
        std::fs::remove_dir_all(&fx.dir).expect("cleanup");
    }
    tokio::join!(check(false), check(true));
}

#[tokio::test]
async fn checksum_delete_preserves_a_replaced_partial_despite_a_checkpoint() {
    async fn check(batch: bool) {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture(
            "checksum_delete_replaced",
            1,
            selector,
            FileExistsBehavior::Rename,
        )
        .await;
        let mut spec = fx.spec("shared.bin");
        spec.start_paused = true;
        spec.checksum = CHECKSUM.into();
        let id = fx.mgr.create_task(spec).await.expect("create paused");
        let name = format!("shared.bin{}", crate::path_guard::TEMP_EXT);
        let path = fx.dir.join(&name);
        fx.write_existing(&name, b"own");
        fx.db
            .record_http_partial(&id, &name)
            .await
            .expect("record partial");
        let file = Arc::new(std::fs::File::open(&path).expect("open original"));
        fx.mgr.checksum_preludes.insert(
            id.clone(),
            Arc::new(Mutex::new(ChecksumPartial::Retained {
                path: path.clone(),
                file,
                hls_http_fallback: false,
            })),
        );
        std::fs::rename(&path, fx.dir.join("old-partial")).expect("move original aside");
        fx.write_existing(&name, b"replacement");
        if batch {
            let outcome = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), true)
                .await
                .expect("batch delete");
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            fx.mgr.delete_task(&id, true).await.expect("delete");
        }
        assert!(fx.db.load_task_by_id(&id).await.expect("load").is_none());
        assert_eq!(
            std::fs::read(&path).expect("preserved partial"),
            b"replacement"
        );
        fx.mgr.shutdown().await;
        std::fs::remove_dir_all(&fx.dir).expect("cleanup");
    }
    tokio::join!(check(false), check(true));
}

#[tokio::test]
async fn checksum_task_without_claim_or_checkpoint_preserves_same_name_partial() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("checksum_no_claim", 1, selector, FileExistsBehavior::Rename).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;

    // Create paused task rows without running their downloaders, as after
    // reloading a database without any in-process partial claims.
    for name in ["resume", "restart", "delete", "batch"] {
        let file_name = format!("{name}.bin");
        let mut spec = fx.spec(&file_name);
        spec.start_paused = true;
        spec.checksum = CHECKSUM.into();
        let id = fx.mgr.create_task(spec).await.expect("create paused");
        let partial = format!("{file_name}{}", crate::path_guard::TEMP_EXT);
        fx.write_existing(&partial, b"xyz");

        match name {
            "resume" | "restart" => {
                if name == "resume" {
                    fx.mgr.resume_task(&id).await;
                } else {
                    redownload_from_missing(&mut fx, &id).await;
                }
                fx.pump_until_status(&id, 3).await;
                let chosen = format!("{name} (1).bin");
                assert_eq!(fx.name(&id).await, chosen);
                assert_eq!(
                    std::fs::read(fx.dir.join(chosen)).expect("new file"),
                    b"abc"
                );
                fx.pump_until("worker retired", |mgr| !mgr.runs.is_active(&id))
                    .await;
            }
            "delete" => fx.mgr.delete_task(&id, true).await.expect("delete"),
            _ => {
                let outcome = fx
                    .mgr
                    .delete_tasks_batch(std::slice::from_ref(&id), true)
                    .await
                    .expect("batch delete");
                assert_eq!((outcome.deleted, outcome.failed), (1, 0));
            }
        }
        assert_eq!(
            std::fs::read(fx.dir.join(partial)).expect("preserved partial"),
            b"xyz"
        );
    }

    // A persisted segment plan still permits cleanup even with zero recorded bytes.
    let mut spec = fx.spec("checkpoint.bin");
    spec.start_paused = true;
    spec.checksum = CHECKSUM.into();
    let id = fx
        .mgr
        .create_task(spec)
        .await
        .expect("create checkpoint task");
    fx.db
        .insert_segments(&id, &[(0, 0, 2)])
        .await
        .expect("persist segment plan");
    let partial = format!("checkpoint.bin{}", crate::path_guard::TEMP_EXT);
    fx.write_existing(&partial, b"abc");
    let outcome = fx
        .mgr
        .delete_tasks_batch(&[id], true)
        .await
        .expect("batch delete");
    assert_eq!((outcome.deleted, outcome.failed), (1, 0));
    assert!(!fx.dir.join(partial).exists());

    server.abort();
    assert!(server.await.expect_err("server aborted").is_cancelled());
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn checksum_hls_fallback_resumes_the_http_partial() {
    check_hls_fallback_resume(false).await;
}

#[tokio::test]
async fn checksum_hls_fallback_resumes_after_manager_restart() {
    check_hls_fallback_resume(true).await;
}

async fn check_hls_fallback_resume(restart: bool) {
    use sha2::{Digest as _, Sha256};
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

    const CHECKPOINT: usize = downloader::SINGLE_RESUME_ALIGNMENT_BYTES as usize;
    const TOTAL: usize = 2 * CHECKPOINT;
    const PREFIX: usize = CHECKPOINT + CHECKPOINT / 2;
    let body = vec![b'x'; TOTAL];
    let checksum = format!("sha256={:x}", Sha256::digest(&body));
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture(
        "checksum_hls_fallback",
        1,
        selector,
        FileExistsBehavior::Rename,
    )
    .await;
    fx.write_existing("data.m3u8", b"sibling");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    fx.base_url = format!("http://{}", listener.local_addr().expect("address"));
    let (ranges, mut requests) = mpsc::unbounded_channel();
    let prefix_sent = Arc::new(tokio::sync::Notify::new());
    let notify = Arc::clone(&prefix_sent);
    let server = tokio::spawn(async move {
        let mut plain_gets = 0;
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            if socket.read_line(&mut line).await.expect("request") == 0 {
                continue;
            }
            let head = line.starts_with("HEAD ");
            let mut range = None;
            loop {
                line.clear();
                if socket.read_line(&mut line).await.expect("header") == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("range")
                {
                    let (start, end) = value
                        .trim()
                        .strip_prefix("bytes=")
                        .expect("bytes range")
                        .split_once('-')
                        .expect("range bounds");
                    range = Some((
                        start.parse::<usize>().expect("range start"),
                        end.parse::<usize>().unwrap_or(TOTAL - 1),
                    ));
                }
            }
            let socket = socket.get_mut();
            if let Some((start, end)) = range {
                let len = end - start + 1;
                let headers = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{end}/{TOTAL}\r\nConnection: close\r\n\r\n"
                );
                if start != 0 {
                    ranges.send(start).expect("record resume offset");
                }
                // The competing metadata probe may cancel a 0-0 request.
                if socket.write_all(headers.as_bytes()).await.is_ok()
                    && let Err(error) = socket.write_all(&body[start..=end]).await
                {
                    tracing::debug!("test range response closed: {error}");
                }
            } else {
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {TOTAL}\r\nAccept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n"
                );
                if socket.write_all(headers.as_bytes()).await.is_err() || head {
                    continue;
                }
                plain_gets += 1;
                match plain_gets {
                    1 => socket
                        .write_all(&body)
                        .await
                        .expect("non-playlist response"),
                    2 => {
                        socket
                            .write_all(&body[..PREFIX])
                            .await
                            .expect("initial prefix");
                        notify.notify_one();
                        // Do not finish the response; pausing the task closes this socket.
                        assert!(socket.read_u8().await.is_err(), "paused socket must close");
                    }
                    _ => panic!("resume re-fetched the playlist or restarted at byte zero"),
                }
            }
        }
    });

    let mut spec = fx.spec("data.m3u8");
    spec.start_paused = true;
    spec.segments = 1;
    spec.checksum = checksum.clone();
    let id = fx.mgr.create_task(spec).await.expect("create task");
    fx.mgr.resume_task(&id).await;
    let name = "data (1).m3u8";
    let partial = fx
        .dir
        .join(format!("{name}{}", crate::path_guard::TEMP_EXT));
    tokio::time::timeout(Duration::from_secs(10), async {
        prefix_sent.notified().await;
        // Get past the legacy alignment point, with room for a buffered tail.
        while !std::fs::metadata(&partial).is_ok_and(|metadata| metadata.len() > CHECKPOINT as u64)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("HTTP fallback wrote a resumable prefix");
    fx.mgr.pause_task(&id).await;
    fx.pump_until("fallback paused", |mgr| !mgr.runs.is_stopping(&id))
        .await;
    let paused = fx
        .db
        .load_task_by_id(&id)
        .await
        .expect("load paused task")
        .expect("paused task");
    assert_eq!(paused.status, 2);
    // TaskDone follows the writer's flush and DB save. The synced byte count
    // is the resume offset, even when it is beyond the old alignment boundary.
    let paused_len = std::fs::metadata(&partial)
        .expect("paused HTTP partial")
        .len();
    assert!((CHECKPOINT as u64 + 1..=PREFIX as u64).contains(&paused_len));
    assert_eq!(paused.downloaded_bytes, paused_len as i64);
    assert_eq!(
        fx.db
            .http_single_resume_bytes(&id)
            .await
            .expect("paused HTTP checkpoint"),
        paused_len as i64
    );
    if restart {
        fx.mgr.shutdown().await;
        let (selector, _answers) = FakeSelector::new(false);
        (fx.mgr, fx.done_rx) =
            fixture_manager(&fx.db, &fx.dir, 1, selector, FileExistsBehavior::Rename);
    }

    fx.mgr.resume_task(&id).await;
    fx.pump_until_status(&id, 3).await;
    assert_eq!(
        requests.try_recv().expect("positive Range offset") as u64,
        paused_len
    );
    assert_eq!(fx.name(&id).await, name);
    assert!(!partial.exists());
    assert_eq!(
        fx.db
            .load_task_by_id(&id)
            .await
            .expect("load task")
            .expect("task")
            .file_hash,
        checksum
    );
    assert_eq!(
        std::fs::read(fx.dir.join("data.m3u8")).expect("sibling"),
        b"sibling"
    );
    fx.pump_until("fallback retired", |mgr| !mgr.runs.is_active(&id))
        .await;
    server.abort();
    assert!(server.await.expect_err("server aborted").is_cancelled());
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(&fx.dir).expect("cleanup");
}

#[tokio::test]
async fn cancel_answer_pauses_and_resume_asks_again() {
    let (selector, answers) = FakeSelector::new(true);
    let mut fx = fixture("cancel", 1, selector.clone(), FileExistsBehavior::Ask).await;
    fx.write_existing("a.bin", b"old");
    let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
    fx.pump_until("parked", |mgr| parked(mgr, &id)).await;
    answers.send(FileExistsChoice::Cancel).expect("answer");
    fx.pump_until("paused after cancel", |mgr| !mgr.runs.is_active(&id))
        .await;
    assert_eq!(fx.status(&id).await, 2);
    assert_eq!(fx.decision(&id).await, "");

    fx.mgr.resume_task(&id).await;
    fx.pump_until("parked again", |mgr| parked(mgr, &id)).await;
    assert_eq!(selector.asked_count(), 2);
}

#[tokio::test]
async fn pause_during_wait_ignores_late_answer() {
    let (selector, answers) = FakeSelector::new(true);
    let mut fx = fixture("pause", 1, selector.clone(), FileExistsBehavior::Ask).await;
    fx.write_existing("a.bin", b"old");
    let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
    fx.pump_until("parked", |mgr| parked(mgr, &id)).await;
    fx.mgr.pause_task(&id).await;
    // 暂停取消了等待中的询问；迟到的答复不会被任何人消费，也不得改动任务。
    answers.send(FileExistsChoice::Overwrite).expect("answer");
    fx.pump_until("pause flushed", |mgr| mgr.runs.none_stopping())
        .await;
    assert_eq!(fx.status(&id).await, 2);
    assert_eq!(fx.decision(&id).await, "");
    assert!(!fx.mgr.runs.is_active(&id));
}

#[tokio::test]
async fn never_started_task_resumed_honours_global_skip() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("later", 1, selector, FileExistsBehavior::Skip).await;
    fx.write_existing("a.bin", b"mine");
    let mut spec = fx.spec("a.bin");
    spec.start_paused = true;
    let id = fx.mgr.create_task(spec).await.expect("create");
    assert_eq!(fx.status(&id).await, 2);
    fx.mgr.resume_task(&id).await;
    fx.pump_until_status(&id, 3).await;
    assert_eq!(fx.decision(&id).await, ExistsDecision::Skip.as_db());
}

/// 同名文件正被别的任务改目录、搬移或收尾：不能记为本任务的成品，否则会随对方的收尾消失。
#[tokio::test]
async fn global_skip_does_not_adopt_a_file_in_flux() {
    for owner in ["edit", "bt", "publishing"] {
        let (selector, _answers) = FakeSelector::new(false);
        let mut fx = fixture("skip-moving", 1, selector, FileExistsBehavior::Skip).await;
        let (url, server) = checksum_fixture_server();
        fx.base_url = url;
        fx.write_existing("a.bin", b"mine");
        let path = fx.dir.join("a.bin");
        let moved = fx.dir.join("moved");
        let mut lease = None;
        match owner {
            "edit" => {
                let mut plan = serde_json::to_value(crate::task_edit::storage::MovePlan::default())
                    .expect("plan");
                plan["pairs"] = serde_json::json!([(&path, moved.join("a.bin"))]);
                fx.db
                    .set_config(
                        &format!("{}other", crate::db::EDIT_JOURNAL_PREFIX),
                        &plan.to_string(),
                    )
                    .await
                    .expect("journal");
            }
            #[cfg(feature = "bt")]
            "bt" => {
                let journal = crate::bt_move::MoveJournal {
                    from: fx.dir.to_string_lossy().into_owned(),
                    to: moved.to_string_lossy().into_owned(),
                    names: vec!["a.bin".to_owned()],
                    reseed: false,
                    track_flat: None,
                };
                fx.db
                    .set_config(&crate::bt_move::journal_key("other"), &journal.encode())
                    .await
                    .expect("journal");
            }
            _ => lease = Some(fx.db.intermediate_outputs.protect(path.clone())),
        }
        let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
        fx.pump_until_status(&id, 3).await;
        assert_eq!(fx.name(&id).await, "a (1).bin", "{owner}");
        assert_eq!(fx.decision(&id).await, ExistsDecision::Rename.as_db());
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
        assert_eq!(std::fs::read(fx.dir.join("a (1).bin")).unwrap(), b"abc");
        drop(lease);
        server.abort();
        fx.mgr.shutdown().await;
        std::fs::remove_dir_all(fx.dir).expect("remove fixture");
    }
}

/// 完成钩子登记的是整个目录：它在处理别的成品时，「跳过」仍直接完成，不重新下载。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn global_skip_ignores_a_completion_hook_in_the_same_folder() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("skip-hook", 1, selector, FileExistsBehavior::Skip).await;
    fx.write_existing("a.bin", b"mine");
    let _hook = fx.db.completion_hook_outputs.protect(fx.dir.clone());
    let id = fx.mgr.create_task(fx.spec("a.bin")).await.expect("create");
    fx.pump_until_status(&id, 3).await;
    assert_eq!(fx.name(&id).await, "a.bin");
    assert_eq!(fx.decision(&id).await, ExistsDecision::Skip.as_db());
}

#[tokio::test]
async fn paused_fresh_download_does_not_adopt_a_colliding_file() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("fresh-later", 1, selector, FileExistsBehavior::Skip).await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    fx.write_existing("a.bin", b"mine");
    let mut spec = fx.spec("a.bin");
    spec.fresh_download = true;
    spec.start_paused = true;
    let id = fx.mgr.create_task(spec).await.expect("create");
    fx.mgr.resume_task(&id).await;
    fx.pump_until_status(&id, 3).await;
    assert_eq!(std::fs::read(fx.dir.join("a.bin")).unwrap(), b"mine");
    assert_eq!(std::fs::read(fx.dir.join("a (1).bin")).unwrap(), b"abc");
    server.abort();
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

#[tokio::test]
async fn never_started_task_does_not_resume_another_tasks_partial() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("retained_partial", 1, selector, FileExistsBehavior::Rename).await;
    // Leftover data with no task-bound checkpoint or ownership record.
    let partial = format!("same.bin{}", crate::path_guard::TEMP_EXT);
    fx.write_existing(&partial, b"x\0\0");

    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    let mut next = fx.spec("same.bin");
    next.start_paused = true;
    next.segments = 1;
    let id = fx.mgr.create_task(next).await.expect("create new task");
    fx.mgr.resume_task(&id).await;
    fx.pump_until_status(&id, 3).await;
    assert_eq!(
        std::fs::read(fx.dir.join(fx.name(&id).await)).expect("new file"),
        b"abc"
    );
    assert_eq!(
        std::fs::read(fx.dir.join(partial)).expect("retained partial"),
        b"x\0\0"
    );
    server.abort();
    match server.await {
        Err(error) if error.is_cancelled() => {}
        result => panic!("fixture server stopped unexpectedly: {result:?}"),
    }
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

#[tokio::test]
async fn never_started_task_deletion_preserves_another_tasks_partial() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture(
        "delete_retained_partial",
        1,
        selector,
        FileExistsBehavior::Rename,
    )
    .await;
    let partial = format!("same.bin{}", crate::path_guard::TEMP_EXT);
    let mut spec = fx.spec("same.bin");
    spec.start_paused = true;
    // Plant a foreign partial independently of task deletion: deleting its
    // owner would clean it if ownership were known.
    fx.write_existing(&partial, b"x\0\0");

    for batch in [false, true] {
        let id = fx.mgr.create_task(spec.clone()).await.expect("new task");
        if batch {
            let outcome = fx
                .mgr
                .delete_tasks_batch(std::slice::from_ref(&id), true)
                .await
                .expect("delete new record and files in batch");
            assert_eq!(outcome.deleted, 1);
            assert_eq!(outcome.failed, 0);
        } else {
            fx.mgr
                .delete_task(&id, true)
                .await
                .expect("delete new record and files");
        }
        assert!(
            fx.db
                .load_task_by_id(&id)
                .await
                .expect("load task")
                .is_none()
        );
        assert_eq!(
            std::fs::read(fx.dir.join(&partial)).expect("old partial"),
            b"x\0\0"
        );
    }
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

#[tokio::test]
async fn never_started_task_start_preserves_a_running_download() {
    assert_start_preserves_a_running_download(false).await;
}

#[tokio::test]
async fn missing_file_restart_preserves_a_running_download() {
    assert_start_preserves_a_running_download(true).await;
}

async fn gated_download(
    prefix_len: usize,
) -> (
    String,
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let tail = b"remaining";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind slow download");
    let url = format!("http://{}", listener.local_addr().expect("local address"));
    let (headers, seen) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let slow_server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("accept download");
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.expect("request line"), 0);
            if line == "\r\n" {
                break;
            }
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            prefix_len + tail.len()
        );
        let socket = socket.get_mut();
        socket.write_all(header.as_bytes()).await.expect("headers");
        socket
            .write_all(&vec![b'a'; prefix_len])
            .await
            .expect("prefix");
        if headers.send(()).is_err() {
            tracing::debug!("download headers observer closed");
        }
        released.await.expect("release response");
        socket.write_all(tail).await.expect("tail");
    });
    (url, seen, release, slow_server)
}

async fn wait_for_partial(path: &Path, min_size: u64) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match tokio::fs::metadata(path).await {
                Ok(meta) if meta.len() >= min_size => break,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("inspect the running partial: {error}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("task opened its partial");
}

async fn assert_start_preserves_a_running_download(restart_missing: bool) {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture(
        "restart_same_name",
        2,
        selector,
        FileExistsBehavior::Overwrite,
    )
    .await;
    let (url, server) = checksum_fixture_server();
    fx.base_url = url;
    let mut second = fx.spec("same.bin");
    second.start_paused = true;
    second.segments = 1;
    let second = fx.mgr.create_task(second).await.expect("new paused task");
    if restart_missing {
        fx.mgr.resume_task(&second).await;
        fx.pump_until_status(&second, 3).await;
        fx.pump_until("completed task retired", |mgr| {
            mgr.redownload_worker_generation(&second).is_none()
        })
        .await;
        std::fs::remove_file(fx.dir.join("same.bin")).expect("remove old output only");
        assert!(
            fx.db
                .update_task_file_missing(&second, true)
                .await
                .expect("mark missing")
        );
    }
    let prefix_len = downloader::BUF_WRITER_CAPACITY * 2;
    let (url, _headers, release, slow_server) = gated_download(prefix_len).await;
    fx.base_url = url;

    let mut first = fx.spec("same.bin");
    first.segments = 1;
    let first = fx.mgr.create_task(first).await.expect("start first task");
    let partial = fx
        .dir
        .join(format!("same.bin{}", crate::path_guard::TEMP_EXT));
    wait_for_partial(&partial, 1).await;
    assert_eq!(fx.status(&first).await, 1);

    if restart_missing {
        fx.mgr
            .restart_missing_task_file(&second)
            .await
            .expect("redownload missing output");
    } else {
        fx.mgr.resume_task(&second).await;
    }
    fx.pump_until_status(&second, 3).await;
    let output = fx.dir.join(fx.name(&second).await);
    assert_ne!(output, fx.dir.join("same.bin"));
    assert_eq!(std::fs::read(output).expect("second output"), b"abc");
    assert!(
        partial.exists(),
        "the first task still owns its open partial"
    );

    release.send(()).expect("finish the first response");
    slow_server.await.expect("join slow server");
    fx.pump_until_status(&first, 3).await;
    let mut expected = vec![b'a'; prefix_len];
    expected.extend_from_slice(b"remaining");
    assert_eq!(
        std::fs::read(fx.dir.join("same.bin")).expect("first output"),
        expected
    );
    server.abort();
    match server.await {
        Err(error) if error.is_cancelled() => {}
        result => panic!("fixture server stopped unexpectedly: {result:?}"),
    }
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

/// 本机 HTTP 端：`HEAD` 恒回 `body` 的长度；`GET` 在 `healthy` 为假时只发响应头随即断开
/// （一个响应体字节都没有），为真时发完整 `body`。
fn flaky_body_server(
    body: &'static [u8],
    healthy: bool,
) -> (String, Arc<AtomicBool>, tokio::task::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind flaky server");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let address = listener.local_addr().expect("flaky server address");
    let listener = tokio::net::TcpListener::from_std(listener).expect("register listener");
    let healthy = Arc::new(AtomicBool::new(healthy));
    let serving = healthy.clone();
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            let head = match socket.read_line(&mut line).await {
                Ok(0) | Err(_) => continue,
                Ok(_) => line.starts_with("HEAD "),
            };
            loop {
                line.clear();
                match socket.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line == "\r\n" => break,
                    Ok(_) => {}
                }
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let socket = socket.get_mut();
            let mut response = header.into_bytes();
            if !head && serving.load(Ordering::SeqCst) {
                response.extend_from_slice(body);
            }
            if let Err(error) = socket.write_all(&response).await {
                tracing::debug!("flaky fixture connection closed: {error}");
            }
            if let Err(error) = socket.shutdown().await {
                tracing::debug!("flaky fixture shutdown: {error}");
            }
        }
    });
    (format!("http://{address}"), healthy, server)
}

#[tokio::test]
async fn single_stream_delete_before_first_byte_leaves_no_partial() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("empty_partial", 1, selector, FileExistsBehavior::Rename).await;
    for batch in [false, true] {
        let (url, seen, release, server) = gated_download(0).await;
        fx.base_url = url;
        let mut spec = fx.spec("same.bin");
        spec.segments = 1;
        let id = fx.mgr.create_task(spec).await.expect("start single stream");
        tokio::time::timeout(Duration::from_secs(10), seen)
            .await
            .expect("server saw the request")
            .expect("headers were sent");
        let path = fx
            .dir
            .join(format!("same.bin{}", crate::path_guard::TEMP_EXT));
        assert!(
            !path.exists(),
            "waiting for the first byte must not claim a file"
        );
        if batch {
            let outcome = fx
                .mgr
                .delete_tasks_batch(&[id], true)
                .await
                .expect("batch delete");
            assert_eq!(outcome.deleted, 1);
            assert_eq!(outcome.failed, 0);
        } else {
            fx.mgr.delete_task(&id, true).await.expect("single delete");
        }
        assert!(!path.exists(), "delete must remove its own empty partial");
        server.abort();
        assert!(server.await.expect_err("abort gated server").is_cancelled());
        drop(release);
    }
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

#[tokio::test]
async fn single_stream_failure_before_first_byte_leaves_no_partial_and_name_is_reusable() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("pre_byte_fail", 1, selector, FileExistsBehavior::Rename).await;
    fx.mgr.set_max_auto_retries(0);
    for recreate in [false, true] {
        // Distinct payloads keep completed-content reuse from masking name allocation.
        let body = if recreate { b"world" } else { b"hello" };
        let (url, healthy, server) = flaky_body_server(body, false);
        fx.base_url = url;
        let name = if recreate {
            "recreate.bin"
        } else {
            "resume.bin"
        };
        let partial = fx
            .dir
            .join(format!("{name}{}", crate::path_guard::TEMP_EXT));
        let mut spec = fx.spec(name);
        spec.segments = 1;
        let id = fx.mgr.create_task(spec).await.expect("start single stream");
        fx.pump_until_status(&id, 4).await;
        assert!(
            !partial.exists(),
            "failure must not reserve the name on disk"
        );
        assert!(
            !fx.dir.join(name).exists(),
            "failure must not publish output"
        );

        healthy.store(true, Ordering::SeqCst);
        let id = if recreate {
            fx.mgr
                .delete_task(&id, true)
                .await
                .expect("delete failed task");
            let mut spec = fx.spec(name);
            spec.segments = 1;
            fx.mgr.create_task(spec).await.expect("recreate same name")
        } else {
            fx.mgr.resume_task(&id).await;
            id
        };
        fx.pump_until_status(&id, 3).await;
        assert_eq!(fx.name(&id).await, name, "the name must not be dodged");
        assert_eq!(
            std::fs::read(fx.dir.join(name)).expect("completed output"),
            body
        );
        assert!(!partial.exists(), "completion consumes the partial");
        server.abort();
        assert!(server.await.expect_err("abort server").is_cancelled());
    }
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

#[tokio::test]
async fn single_stream_empty_response_still_completes_as_empty_file() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("empty_ok", 1, selector, FileExistsBehavior::Rename).await;
    fx.mgr.set_max_auto_retries(0);
    let (url, _healthy, server) = flaky_body_server(b"", true);
    fx.base_url = url;
    let mut spec = fx.spec("empty.bin");
    spec.segments = 1;
    let id = fx.mgr.create_task(spec).await.expect("start single stream");
    fx.pump_until_status(&id, 3).await;
    let output = fx.dir.join("empty.bin");
    assert!(output.is_file(), "a legitimately empty file must be kept");
    assert_eq!(std::fs::metadata(&output).expect("output").len(), 0);
    assert!(
        !fx.dir
            .join(format!("empty.bin{}", crate::path_guard::TEMP_EXT))
            .exists()
    );
    server.abort();
    assert!(server.await.expect_err("abort server").is_cancelled());
    fx.mgr.shutdown().await;
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

#[tokio::test]
async fn missing_registered_outputs_never_claim_destination_files() {
    use crate::task_edit::{EditTask, snapshot};

    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture(
        "missing_registered",
        1,
        selector,
        FileExistsBehavior::Rename,
    )
    .await;
    let occupied = fx.dir.join("occupied");
    let next = fx.dir.join("next");
    std::fs::create_dir(&occupied).unwrap();
    for name in [
        "track.m4a",
        "track.m4a.fdownloading",
        "subtitles.srt",
        "movie.mp4.fdownloading",
    ] {
        let mut spec = fx.spec("movie.mp4");
        spec.start_paused = true;
        let id = fx.mgr.create_task(spec).await.unwrap();
        if name == "movie.mp4.fdownloading" {
            fx.db.record_http_partial(&id, name).await.unwrap();
        } else {
            fx.db.update_task_status(&id, 3, "").await.unwrap();
            match name {
                "track.m4a" => fx.db.record_audio_output(&id, name).await.unwrap(),
                "track.m4a.fdownloading" => fx.db.record_audio_partial(&id, name).await.unwrap(),
                _ => fx.db.add_task_artifact(&id, name).await.unwrap(),
            }
            fx.write_existing("movie.mp4", b"video");
        }
        let unrelated = occupied.join(name);
        std::fs::write(&unrelated, b"unrelated").unwrap();
        let revision = snapshot(&fx.db, &id).await.unwrap().revision;
        let patch = |dir: &Path| EditTask {
            task_id: id.clone(),
            expected_revision: revision.clone(),
            save_dir: Some(dir.to_str().unwrap().to_owned()),
            ..Default::default()
        };
        assert!(matches!(
            fx.mgr.begin_task_edit(patch(&occupied)).await,
            Err(error) if error == "missing-source-file"
        ));
        assert!(!occupied.join("movie.mp4").exists());
        fx.write_existing(name, b"restored");
        let TaskEditStep::Started(job) = fx.mgr.begin_task_edit(patch(&next)).await.unwrap() else {
            panic!("restored output should move with the video");
        };
        fx.mgr.finish_task_edit(job.await).await.unwrap();
        assert_eq!(std::fs::read(next.join(name)).unwrap(), b"restored");
        fx.mgr.delete_task(&id, true).await.unwrap();
        assert!(!next.join(name).exists());
        assert_eq!(std::fs::read(unrelated).unwrap(), b"unrelated");
    }
    std::fs::remove_dir_all(fx.dir).unwrap();
}

#[tokio::test]
async fn hls_delete_only_removes_registered_audio_outputs() {
    let (selector, _answers) = FakeSelector::new(false);
    let mut fx = fixture("audio_cleanup", 1, selector, FileExistsBehavior::Rename).await;
    for batch in [false, true] {
        for registered in [false, true] {
            let mut spec = fx.spec("clip.ts");
            spec.url = format!("{}/clip.m3u8", fx.base_url);
            spec.start_paused = true;
            let id = fx.mgr.create_task(spec).await.expect("create HLS task");
            fx.db
                .update_task_status(&id, 3, "")
                .await
                .expect("completed");
            let audio = "clip.audio.m4a";
            let partial = format!("{audio}{}", crate::path_guard::TEMP_EXT);
            fx.write_existing("clip.ts", b"video");
            fx.write_existing(audio, b"audio");
            fx.write_existing(&partial, b"partial");
            if registered {
                fx.db
                    .record_audio_output(&id, audio)
                    .await
                    .expect("register audio");
                fx.db
                    .record_audio_partial(&id, &partial)
                    .await
                    .expect("register partial");
            }
            // When a different task is using the registered basename, keep both files.
            let other = if registered && batch {
                let mut spec = fx.spec(audio);
                spec.start_paused = true;
                let other = fx.mgr.create_task(spec).await.expect("create audio task");
                fx.db
                    .update_task_status(&other, 3, "")
                    .await
                    .expect("audio task completed");
                Some(other)
            } else {
                None
            };
            if batch {
                let outcome = fx
                    .mgr
                    .delete_tasks_batch(&[id], true)
                    .await
                    .expect("batch delete");
                assert_eq!(outcome.deleted, 1);
            } else {
                fx.mgr.delete_task(&id, true).await.expect("single delete");
            }
            assert!(!fx.dir.join("clip.ts").exists());
            if registered && other.is_none() {
                assert!(!fx.dir.join(audio).exists());
                assert!(!fx.dir.join(&partial).exists());
            } else {
                assert_eq!(
                    std::fs::read(fx.dir.join(audio)).expect("kept audio"),
                    b"audio"
                );
                assert_eq!(
                    std::fs::read(fx.dir.join(&partial)).expect("kept partial"),
                    b"partial"
                );
            }
        }
    }
    std::fs::remove_dir_all(fx.dir).expect("remove fixture");
}

#[test]
fn hls_companion_mp4_counts_as_conflict() {
    let dir = std::env::temp_dir().join(format!("fluxdown_hls_companion_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create dir");
    std::fs::write(dir.join("clip.mp4"), b"old").expect("write mp4");
    let none = HashSet::new();
    assert_eq!(
        dedup_filename_sync(&dir, "clip.ts", &none, &OverwritePolicy::Never, true, false),
        "clip (1).ts"
    );
    assert_eq!(
        dedup_filename_sync(
            &dir,
            "clip.ts",
            &none,
            &OverwritePolicy::Never,
            false,
            false
        ),
        "clip.ts"
    );
    assert_eq!(
        dedup_filename_sync(&dir, "clip.ts", &none, &OverwritePolicy::Any, true, false),
        "clip.ts"
    );
    std::fs::write(dir.join("clip (1).mp4"), b"old").expect("write numbered mp4");
    assert_eq!(
        dedup_filename_sync(&dir, "clip.ts", &none, &OverwritePolicy::Never, true, false),
        "clip (2).ts"
    );
    std::fs::remove_dir_all(&dir).expect("cleanup");
}
