//! 收尾表：每种 worker 结果在「正常运行」与「已被暂停」两种情形下的落态。

use super::{insert_task_at_status, occupy_slot, sched_manager, sqlite_fault_fixture};
use crate::db::Db;
use crate::download_manager::{DownloadManager, TaskDone, TaskDonePhase};
use crate::downloader::outcome::WorkerOutcome;
#[cfg(feature = "bt")]
use crate::error::DownloadError;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const ID: &str = "task";
const GENERATION: u64 = 7;

async fn running(db: &Db) -> DownloadManager {
    insert_task_at_status(db, ID, "/tmp", "a.bin", 1).await;
    let mut manager = sched_manager(db, 1);
    occupy_slot(&mut manager, ID, GENERATION, "", false);
    manager
}

async fn status(db: &Db) -> Result<(i32, String), Box<dyn std::error::Error>> {
    let task = db.load_task_by_id(ID).await?.ok_or("task row")?;
    Ok((task.status, task.error_message))
}

async fn finish(manager: &mut DownloadManager, outcome: WorkerOutcome) {
    manager
        .on_task_done(TaskDone::finished(ID.to_owned(), GENERATION, outcome))
        .await;
}

/// 同一轮的完成结果再次写库（上一次补写失败后已放弃登记）。
async fn finish_again(manager: &mut DownloadManager) {
    occupy_slot(manager, ID, GENERATION, "", false);
    finish(manager, completed()).await;
}

fn completed() -> WorkerOutcome {
    WorkerOutcome::completed(ID.to_owned(), 5, String::new())
}

/// 服务器没报大小：完成时发出的任务行已经是最终大小，不依赖进度上报器随后处理完成帧。
#[tokio::test]
async fn a_completed_row_carries_the_size_learned_while_downloading() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, ID, "/tmp", "a.bin", 1).await;
    let sink = std::sync::Arc::new(super::RecordingSink::new());
    let mut manager = super::sched_manager_with_sink(&db, 1, sink.clone());
    occupy_slot(&mut manager, ID, GENERATION, "", false);
    assert_eq!(
        db.load_task_by_id(ID).await?.ok_or("task row")?.total_bytes,
        0
    );

    finish(&mut manager, completed()).await;

    let rows: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|event| match event {
            crate::events::EngineEvent::TaskChanged(task) if task.status == 3 => {
                Some((task.downloaded_bytes, task.total_bytes))
            }
            _ => None,
        })
        .collect();
    assert_eq!(rows, [(5, 5)]);
    Ok(())
}

#[tokio::test]
async fn a_running_task_takes_the_state_of_its_outcome() -> TestResult {
    for (outcome, expected) in [
        (completed(), (3, "")),
        (WorkerOutcome::failed("disk full"), (4, "disk full")),
        (WorkerOutcome::Cancelled, (2, "")),
    ] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running(&db).await;
        let mut frames = manager.take_progress_rx().ok_or("progress receiver")?;
        finish(&mut manager, outcome).await;
        let (code, message) = status(&db).await?;
        assert_eq!((code, message.as_str()), expected);
        // 暂停帧直接发给宿主，完成与失败帧经进度通道。
        if expected.0 != 2 {
            assert_eq!(frames.try_recv()?.status, expected.0);
        }
        assert!(!manager.runs.is_active(ID));
    }
    Ok(())
}

/// worker 因数据库错误退出，同样落为失败并发布失败帧。
#[tokio::test]
async fn a_worker_database_error_fails_the_task() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let mut frames = manager.take_progress_rx().ok_or("progress receiver")?;
    let error = DownloadError::Db(crate::error::DbError::InvalidConfig("bad row".to_owned()));
    finish(&mut manager, WorkerOutcome::from_error(&error)).await;
    let (code, message) = status(&db).await?;
    assert_eq!(code, 4);
    assert!(message.contains("bad row"), "{message}");
    assert_eq!(frames.try_recv()?.status, 4);
    assert!(!manager.runs.is_active(ID));
    Ok(())
}

/// 成品已在盘上、完成状态始终写不进库：数据库错误像网络超时也不得自动重下。
#[tokio::test]
async fn an_unrecorded_completion_is_never_downloaded_again() -> TestResult {
    for paused in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_unrecorded").await;
        let mut manager = running(&db).await;
        manager.set_max_auto_retries(3);
        let _frames = manager.take_progress_rx();
        if paused {
            manager.pause_task(ID).await;
        }
        sqlx::query("CREATE TRIGGER reject_status BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'connection timed out'); END")
            .execute(&injector)
            .await?;
        finish(&mut manager, completed()).await;
        assert!(manager.uncommitted.contains_key(ID));
        while manager.uncommitted.contains_key(ID) {
            manager
                .on_task_done(TaskDone {
                    task_id: ID.to_owned(),
                    generation: GENERATION,
                    phase: TaskDonePhase::RetryCommit,
                })
                .await;
        }
        let (code, message) = status(&db).await?;
        assert_eq!(code, 4, "paused={paused}");
        assert!(message.contains("connection timed out"), "{message}");
        assert!(!manager.is_task_in_error(ID).await, "paused={paused}");
        assert!(
            manager.retry_pending_task_ids().is_empty(),
            "paused={paused}"
        );
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

#[tokio::test]
async fn a_paused_task_only_leaves_pause_by_completing() -> TestResult {
    for (outcome, expected) in [
        (completed(), 3),
        (WorkerOutcome::failed("connection reset"), 2),
        (WorkerOutcome::Cancelled, 2),
    ] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        manager.pause_task(ID).await;
        finish(&mut manager, outcome).await;
        assert_eq!(status(&db).await?, (expected, String::new()));
        assert!(!manager.runs.is_stopping(ID));
    }
    Ok(())
}

/// 磁盘写满时录制和数据库会一起写失败：补写（或停机落盘）后仍显示失败原因，且不自动重试。
#[tokio::test]
async fn an_unsaved_recording_is_reported_after_the_database_recovers() -> TestResult {
    for shutdown in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_recording").await;
        let mut manager = running(&db).await;
        manager.set_max_auto_retries(3);
        let _frames = manager.take_progress_rx();
        if let Some(run) = manager.runs.active_mut(ID) {
            run.recording = Some(crate::recording::Control::new(ID));
        }
        manager.pause_task(ID).await;
        sqlx::query("CREATE TRIGGER reject_status BEFORE UPDATE OF status ON tasks WHEN NEW.status = 4 BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END")
            .execute(&injector)
            .await?;
        finish(
            &mut manager,
            WorkerOutcome::failed("No space left on device"),
        )
        .await;
        assert!(manager.uncommitted.contains_key(ID));
        sqlx::query("DROP TRIGGER reject_status")
            .execute(&injector)
            .await?;
        if shutdown {
            assert!(manager.flush_uncommitted().await);
        } else {
            manager
                .on_task_done(TaskDone {
                    task_id: ID.to_owned(),
                    generation: GENERATION,
                    phase: TaskDonePhase::RetryCommit,
                })
                .await;
        }
        assert_eq!(
            status(&db).await?,
            (4, "No space left on device".to_owned()),
            "shutdown={shutdown}"
        );
        assert!(manager.retry_pending_task_ids().is_empty());
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 暂停直播录制时没能保存成品：显示失败原因，但不自动重试；随后点了恢复的照常接着录。
#[tokio::test]
async fn a_recording_that_fails_to_save_on_pause_reports_why() -> TestResult {
    for resumed in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running(&db).await;
        manager.set_max_auto_retries(3);
        let _frames = manager.take_progress_rx();
        if let Some(run) = manager.runs.active_mut(ID) {
            run.recording = Some(crate::recording::Control::new(ID));
        }
        manager.pause_task(ID).await;
        if resumed {
            manager.resume_task(ID).await;
        }
        finish(
            &mut manager,
            WorkerOutcome::failed("No space left on device"),
        )
        .await;
        if resumed {
            assert_ne!(status(&db).await?.0, 4);
        } else {
            assert_eq!(
                status(&db).await?,
                (4, "No space left on device".to_owned())
            );
            assert!(!manager.runs.is_active(ID));
        }
        assert!(manager.retry_pending_task_ids().is_empty());
        manager.shutdown().await;
    }
    Ok(())
}

/// 暂停后又点了恢复，而旧 worker 其实已经下完：保持完成，不再起跑。
#[tokio::test]
async fn completing_while_paused_drops_the_resume_request() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    manager.pause_task(ID).await;
    manager.resume_task(ID).await;
    finish(&mut manager, completed()).await;
    assert_eq!(status(&db).await?.0, 3);
    assert!(!manager.runs.is_active(ID));
    Ok(())
}

#[tokio::test]
async fn a_stale_receipt_writes_nothing() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    manager
        .on_task_done(TaskDone::finished(
            ID.to_owned(),
            GENERATION - 1,
            completed(),
        ))
        .await;
    assert_eq!(status(&db).await?.0, 1);
    assert!(manager.runs.is_active(ID));
    Ok(())
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn a_duplicate_torrent_removes_its_placeholder_even_when_paused() -> TestResult {
    for pause in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        if pause {
            manager.pause_task(ID).await;
            manager.resume_task(ID).await;
        }
        let outcome = WorkerOutcome::from_error(&DownloadError::DuplicateTorrent {
            owner_id: "owner".to_owned(),
        });
        finish(&mut manager, outcome).await;
        assert!(db.load_task_by_id(ID).await?.is_none());
        assert!(!manager.runs.is_active(ID));
    }
    Ok(())
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn cancelling_the_file_selection_pauses_the_task() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    let outcome = WorkerOutcome::from_error(&DownloadError::SelectionCancelled);
    finish(&mut manager, outcome).await;
    assert_eq!(status(&db).await?, (2, String::new()));
    Ok(())
}

/// worker 刚发布完文件、回执还在排队时删除任务和文件：成品必须一起删掉。
#[tokio::test]
async fn deleting_a_task_with_a_queued_completion_removes_its_file() -> TestResult {
    for batch in [false, true] {
        let dir = std::env::temp_dir().join(format!("settle_delete_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("a.bin");
        std::fs::write(&file, b"done!")?;
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, ID, &dir.to_string_lossy(), "a.bin", 1).await;
        let mut manager = sched_manager(&db, 1);
        let _frames = manager.take_progress_rx();
        occupy_slot(&mut manager, ID, GENERATION, "", false);
        let done = TaskDone::finished(ID.to_owned(), GENERATION, completed());
        manager.done_tx.send(done).await.map_err(|_| "receipts")?;

        if batch {
            let outcome = manager.delete_tasks_batch(&[ID.to_owned()], true).await?;
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task(ID, true).await?;
        }
        assert!(!file.exists(), "batch={batch}");
        assert!(db.load_task_by_id(ID).await?.is_none());
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 删除时文件操作被占用：已完成的任务保持完成，不会变成暂停。
#[tokio::test]
async fn a_refused_deletion_keeps_the_queued_completion() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    let done = TaskDone::finished(ID.to_owned(), GENERATION, completed());
    manager.done_tx.send(done).await.map_err(|_| "receipts")?;
    manager.receipts.drain();
    manager.commit_queued_completion(ID).await?;
    manager.park_undeleted_worker(ID, false).await;
    assert_eq!(status(&db).await?.0, 3);

    let receipt = manager.receipts.next().await;
    manager.on_task_done(receipt).await;
    assert_eq!(status(&db).await?.0, 3);
    assert!(!manager.runs.is_active(ID));
    Ok(())
}

/// 成品已提交但记录没删掉：登记留给排队中的回执，由它走完完成收尾；删成了才放掉。
#[tokio::test]
async fn a_failed_deletion_leaves_the_run_to_its_receipt() -> TestResult {
    for batch in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_undeleted").await;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        let done = TaskDone::finished(ID.to_owned(), GENERATION, completed());
        manager.done_tx.send(done).await.map_err(|_| "receipts")?;
        sqlx::query(
            "CREATE TRIGGER keep_row BEFORE DELETE ON tasks BEGIN SELECT RAISE(FAIL, 'kept'); END",
        )
        .execute(&injector)
        .await?;
        let ids = [ID.to_owned()];
        if batch {
            let result = manager.delete_tasks_batch(&ids, false).await;
            assert!(result.is_err());
        } else {
            assert!(manager.delete_task(ID, false).await.is_err());
        }
        assert_eq!(status(&db).await?.0, 3);
        assert!(manager.runs.is_active(ID), "the receipt still owns the run");
        // 回执处理之前到达的暂停不得把成品改写成暂停。
        manager.pause_task(ID).await;
        assert_eq!(status(&db).await?.0, 3);
        assert!(manager.runs.is_active(ID));

        sqlx::query("DROP TRIGGER keep_row")
            .execute(&injector)
            .await?;
        if batch {
            let outcome = manager.delete_tasks_batch(&ids, false).await?;
            assert_eq!(outcome.deleted, 1);
        } else {
            manager
                .delete_task(ID, false)
                .await
                .map_err(|_| "second deletion")?;
        }
        assert!(!manager.runs.is_active(ID));
        assert!(db.load_task_by_id(ID).await?.is_none());

        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 同批有任务的完成状态写不进库：整批不删，其余已停下的任务也要落到暂停、让出槽位；
/// 已下完的仍由排队的回执收尾，不得写成暂停；刚失败的不得自动重试起来。
#[tokio::test]
async fn a_batch_deletion_that_cannot_settle_parks_the_rest() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    for (id, generation) in [("other", GENERATION + 1), ("broken", GENERATION + 2)] {
        insert_task_at_status(&db, id, "/tmp", &format!("{id}.bin"), 1).await;
        occupy_slot(&mut manager, id, generation, "", false);
    }
    let reset = crate::error::DownloadError::Io(std::io::ErrorKind::ConnectionReset.into());
    for done in [
        TaskDone::finished(ID.to_owned(), GENERATION, completed()),
        TaskDone::finished(
            "broken".to_owned(),
            GENERATION + 2,
            WorkerOutcome::from_error(&reset),
        ),
    ] {
        manager.done_tx.send(done).await.map_err(|_| "receipts")?;
    }
    sqlx::query(
        "CREATE TRIGGER no_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3
         BEGIN SELECT RAISE(ABORT, 'injected error'); END",
    )
    .execute(db.pool())
    .await?;
    let ids = [ID, "other", "broken"].map(str::to_owned);
    assert!(manager.delete_tasks_batch(&ids, false).await.is_err());
    assert!(manager.runs.is_active(ID), "the receipt still owns the run");
    sqlx::query("DROP TRIGGER no_done")
        .execute(db.pool())
        .await?;
    for _ in 0..2 {
        let receipt = manager.receipts.next().await;
        manager.on_task_done(receipt).await;
    }
    assert_eq!(status(&db).await?.0, 3);
    for id in ["other", "broken"] {
        assert!(!manager.runs.is_active(id), "{id}");
        assert!(!manager.retry.is_scheduled(id), "{id}");
        let row = db.load_task_by_id(id).await?.ok_or("task row")?;
        assert_eq!(row.status, 2, "{id}");
    }
    Ok(())
}

/// 批量删除撞上搬移：排队中的任务已移出队列，要落到暂停而不是停在「等待」。
#[tokio::test]
async fn a_queued_task_kept_by_a_running_move_is_paused() -> TestResult {
    use crate::download_manager::QueuedTask;
    let dir = std::env::temp_dir().join(format!("fluxdown_overlap_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, ID, &dir.to_string_lossy(), "a.bin", 0).await;
    let mut manager = sched_manager(&db, 1);
    let _frames = manager.take_progress_rx();
    let task = db.load_task_by_id(ID).await?.ok_or("task row")?;
    manager
        .queue
        .pending
        .push_back(QueuedTask::for_resume(task));
    db.add_task_artifact(ID, "cover.jpg").await?;
    let _moving = db.moving_outputs.protect(dir.join("cover.jpg"));

    let outcome = manager.delete_tasks_batch(&[ID.to_owned()], true).await?;
    assert_eq!((outcome.deleted, outcome.failed), (0, 1));
    assert_eq!(status(&db).await?.0, 2);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 为重建会话而停、随后完成的 BT 任务，worker 已把做种状态写成 `seeding`。
#[cfg(feature = "bt")]
async fn completed_while_reconnecting(
    db: &Db,
    manager: &mut DownloadManager,
    seeding: i32,
) -> TestResult {
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = $2")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .bind(ID)
        .execute(db.pool())
        .await?;
    occupy_slot(manager, ID, GENERATION, "", true);
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.runs.stop(ID, false, true);
    db.update_task_status(ID, 2, "").await?;
    db.update_task_seeding_status(ID, seeding, "").await?;
    Ok(())
}

/// 重建期间完成又遇停机：不算用户停止做种，下次启动续上。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_completion_during_rebuild_and_shutdown_stays_queued_for_seeding() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    manager.bt_config.enabled = true;
    let stopped = crate::bt_seeding::SeedingStopReason::UserStopped.as_i32();
    completed_while_reconnecting(&db, &mut manager, stopped).await?;
    drop(manager.runs.shutdown());
    manager
        .settle_after_shutdown(TaskDone::finished(ID.to_owned(), GENERATION, completed()))
        .await;
    let task = db.load_task_by_id(ID).await?.ok_or("task row")?;
    assert_eq!(task.status, 3);
    assert_eq!(task.seeding_status, crate::model::SEEDING_STATUS_QUEUED);
    assert!(manager.bt_session.is_none(), "no session opened at exit");
    Ok(())
}

/// 做种登记在已关停的旧会话上：库里显示做种中，要在新会话重新挂载。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_seeder_registered_on_the_old_session_is_remounted() -> TestResult {
    let (work, port) = super::bt_test_dir("orphan_seeder");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, ID, &work.to_string_lossy(), "a.bin", 1).await;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _frames = manager.take_progress_rx();
    // 重建已结束，但没有别的做种，新会话还没建。
    assert!(manager.bt_session.is_none());
    completed_while_reconnecting(&db, &mut manager, crate::model::SEEDING_STATUS_ACTIVE).await?;
    finish(&mut manager, completed()).await;
    assert!(manager.bt_session.is_some());
    let task = db.load_task_by_id(ID).await?.ok_or("task row")?;
    assert_eq!(task.status, 3);
    assert_eq!(task.seeding_status, crate::model::SEEDING_STATUS_QUEUED);

    // 挂载在途时保住会话；它结束后没有别的事件，节拍要把空会话收掉。
    let bt = manager.bt_session.clone().ok_or("session")?;
    manager.recheck_bt_session_paused_grace().await;
    assert!(manager.bt_session.is_some());
    bt.closing_token().cancel();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while bt.has_reseeding() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    drop(bt);
    manager.recheck_bt_session_paused_grace().await;
    assert!(manager.bt_session.is_none());

    // 旧会话还占着唯一的监听端口：新来的 BT 任务先排队，端口放开后再起跑。
    insert_task_at_status(&db, "next", &work.to_string_lossy(), "", 2).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'next'")
        .bind("magnet:?xt=urn:btih:89abcdef0123456789abcdef0123456789abcdef")
        .execute(db.pool())
        .await?;
    manager.resume_task("next").await;
    assert!(!manager.runs.is_active("next"));
    super::settle_bt_rebuild(&mut manager).await;
    assert!(manager.bt_session.is_some());
    assert!(manager.runs.is_active("next"));
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 完成状态等待补写时用户点了暂停：补写后停止做种，不按先前的恢复请求接回。
#[cfg(feature = "bt")]
#[tokio::test]
async fn pausing_an_uncommitted_completion_stops_its_seeding() -> TestResult {
    for entry in [
        PauseEntry::Task,
        PauseEntry::Batch,
        PauseEntry::All,
        PauseEntry::Queue,
    ] {
        pause_uncommitted_completion(entry).await?;
    }
    Ok(())
}

/// 用户停下任务的入口。「全部暂停」与停止队列由引擎自己找出等待补写的任务。
#[derive(Clone, Copy)]
enum PauseEntry {
    Task,
    Batch,
    All,
    Queue,
}

impl PauseEntry {
    async fn pause(self, manager: &mut DownloadManager) {
        match self {
            Self::Task => manager.pause_task(ID).await,
            Self::Batch => manager.batch_pause(&[ID.to_owned()]).await,
            // 与 daemon 的「全部暂停」一样收集。
            Self::All => {
                let ids = manager.pending_resume_task_ids();
                manager.batch_pause_all(&ids).await;
            }
            Self::Queue => {
                manager
                    .stop_queue(crate::model::LATER_QUEUE_ID.to_owned())
                    .await;
            }
        }
    }
}

/// 把任务放进可以停止的队列。
async fn running_in_later_queue(db: &Db) -> Result<DownloadManager, Box<dyn std::error::Error>> {
    db.seed_builtin_queues().await?;
    let mut manager = running(db).await;
    sqlx::query("UPDATE tasks SET queue_id = $1 WHERE id = $2")
        .bind(crate::model::LATER_QUEUE_ID)
        .bind(ID)
        .execute(db.pool())
        .await?;
    manager.load_queues().await;
    Ok(manager)
}

/// 失败状态等待补写时被暂停：落为暂停，不写失败，也不再自动重试。
#[tokio::test]
async fn pausing_an_uncommitted_failure_keeps_it_paused() -> TestResult {
    for entry in [
        PauseEntry::Task,
        PauseEntry::Batch,
        PauseEntry::All,
        PauseEntry::Queue,
    ] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_pause_failure").await;
        let mut manager = running_in_later_queue(&db).await?;
        let _frames = manager.take_progress_rx();
        sqlx::query("CREATE TRIGGER reject_failed BEFORE UPDATE OF status ON tasks WHEN NEW.status = 4 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
            .execute(&injector)
            .await?;
        finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
        assert!(manager.uncommitted.contains_key(ID));
        entry.pause(&mut manager).await;
        sqlx::query("DROP TRIGGER reject_failed")
            .execute(&injector)
            .await?;
        let retry = manager.receipts.next().await;
        manager.on_task_done(retry).await;
        assert_eq!(status(&db).await?.0, 2);
        assert!(manager.retry_pending_task_ids().is_empty());
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 取消文件选择时恰好写不了库：稍后补写成暂停，不能停在「准备中」。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_cancelled_selection_is_parked_once_the_database_recovers() -> TestResult {
    for shutdown in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_selection").await;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        sqlx::query("CREATE TRIGGER reject_paused BEFORE UPDATE OF status ON tasks WHEN NEW.status = 2 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
            .execute(&injector)
            .await?;
        let outcome = WorkerOutcome::from_error(&DownloadError::SelectionCancelled);
        finish(&mut manager, outcome).await;
        assert_eq!(status(&db).await?.0, 1);
        assert!(!manager.runs.is_active(ID));
        sqlx::query("DROP TRIGGER reject_paused")
            .execute(&injector)
            .await?;
        if shutdown {
            assert!(manager.flush_uncommitted().await);
        } else {
            let retry = manager.receipts.next().await;
            manager.on_task_done(retry).await;
        }
        assert_eq!(status(&db).await?.0, 2, "shutdown={shutdown}");
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 完成写不进、紧接着连任务行也读不出：等待补写的成品不能被顶掉。
#[tokio::test]
async fn an_unsaved_completion_survives_an_unreadable_row() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_unreadable").await;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    sqlx::query("UPDATE tasks SET created_at = X'FF' WHERE id = $1")
        .bind(ID)
        .execute(&injector)
        .await?;
    finish(&mut manager, completed()).await;
    sqlx::query("DROP TRIGGER reject_done")
        .execute(&injector)
        .await?;
    sqlx::query("UPDATE tasks SET created_at = '' WHERE id = $1")
        .bind(ID)
        .execute(&injector)
        .await?;
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    assert_eq!(status(&db).await?.0, 3);
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 点击暂停与 worker 退出时都写不了库：补写成暂停后仍要发 `task.paused`，且只发一次。
#[tokio::test]
async fn a_pause_saved_late_is_still_announced() -> TestResult {
    announce_a_late_pause(false).await
}

/// 同上，但补写前用户又点了「全部暂停」：批量暂停自己不发通知，欠下的那次仍要发。
#[tokio::test]
async fn pausing_everything_still_announces_an_owed_pause() -> TestResult {
    announce_a_late_pause(true).await
}

async fn announce_a_late_pause(pause_all: bool) -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_pause_notice").await;
    insert_task_at_status(&db, ID, "/tmp", "a.bin", 1).await;
    let sink = std::sync::Arc::new(super::RecordingSink::new());
    let mut manager = super::sched_manager_with_sink(&db, 1, sink.clone());
    let _frames = manager.take_progress_rx();
    occupy_slot(&mut manager, ID, GENERATION, "", false);
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    sqlx::query("CREATE TRIGGER busy BEFORE UPDATE OF status ON tasks BEGIN SELECT RAISE(FAIL, 'database is locked'); END")
        .execute(&injector)
        .await?;
    manager.pause_task(ID).await;
    finish(&mut manager, WorkerOutcome::Cancelled).await;
    assert_eq!(status(&db).await?.0, 1);
    // 界面仍显示下载中，用户又点了一次。
    manager.pause_task(ID).await;
    sqlx::query("DROP TRIGGER busy").execute(&injector).await?;
    if pause_all {
        manager.batch_pause_all(&[ID.to_owned()]).await;
    }
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    assert_eq!(status(&db).await?.0, 2);
    let paused = super::collected_notices(&sink)
        .into_iter()
        .filter(|notice| notice.event == "task.paused")
        .count();
    assert_eq!(paused, 1);
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 暂停已写成，worker 退出时却读不出任务行：稍后补发暂停通知，且只发一次。
#[tokio::test]
async fn a_pause_that_cannot_be_read_back_is_announced_later() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, ID, "/tmp", "a.bin", 1).await;
    let sink = std::sync::Arc::new(super::RecordingSink::new());
    let mut manager = super::sched_manager_with_sink(&db, 1, sink.clone());
    let _frames = manager.take_progress_rx();
    occupy_slot(&mut manager, ID, GENERATION, "", false);
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.pause_task(ID).await;
    sqlx::query("UPDATE tasks SET created_at = X'FF' WHERE id = $1")
        .bind(ID)
        .execute(db.pool())
        .await?;
    finish(&mut manager, WorkerOutcome::Cancelled).await;
    sqlx::query("UPDATE tasks SET created_at = '' WHERE id = $1")
        .bind(ID)
        .execute(db.pool())
        .await?;
    let paused = || {
        super::collected_notices(&sink)
            .into_iter()
            .filter(|notice| notice.event == "task.paused")
            .count()
    };
    assert_eq!(paused(), 0);
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    assert_eq!(paused(), 1);
    assert!(manager.uncommitted.is_empty());
    assert_eq!(status(&db).await?.0, 2);
    Ok(())
}

/// 排队任务批量暂停时写不了库：已移出队列，稍后要补写成暂停。
#[tokio::test]
async fn a_batch_pause_of_queued_tasks_is_saved_later() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_batch_pause").await;
    insert_task_at_status(&db, ID, "/tmp", "a.bin", 0).await;
    let mut manager = sched_manager(&db, 1);
    let row = db.load_task_by_id(ID).await?.ok_or("task row")?;
    manager
        .queue
        .pending
        .push_back(crate::download_manager::QueuedTask::for_resume(row));
    sqlx::query("CREATE TRIGGER busy BEFORE UPDATE OF status ON tasks BEGIN SELECT RAISE(FAIL, 'database is locked'); END")
        .execute(&injector)
        .await?;
    manager.batch_pause(&[ID.to_owned()]).await;
    assert_eq!(status(&db).await?.0, 0);
    sqlx::query("DROP TRIGGER busy").execute(&injector).await?;
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    assert_eq!(status(&db).await?.0, 2);
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 终态写成后读不出任务行：稍后照常收尾（这里看自动重试）；其间被暂停的不再收尾。
#[tokio::test]
async fn a_terminal_task_that_cannot_be_read_is_finished_later() -> TestResult {
    for paused in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running(&db).await;
        manager.set_max_auto_retries(3);
        let _frames = manager.take_progress_rx();
        sqlx::query("UPDATE tasks SET created_at = X'FF' WHERE id = $1")
            .bind(ID)
            .execute(db.pool())
            .await?;
        assert!(db.load_task_by_id(ID).await.is_err());
        finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
        assert!(manager.retry_pending_task_ids().is_empty());
        if paused {
            manager.stop_uncommitted(ID);
        }
        sqlx::query("UPDATE tasks SET created_at = '' WHERE id = $1")
            .bind(ID)
            .execute(db.pool())
            .await?;
        assert_eq!(status(&db).await?.0, 4);
        let retry = manager.receipts.next().await;
        manager.on_task_done(retry).await;
        assert_eq!(manager.retry_pending_task_ids().is_empty(), paused);
    }
    Ok(())
}

/// 失败与暂停都写不进：一直等到能写成暂停，不得退成失败再自动重试。
#[tokio::test]
async fn a_paused_failure_waits_until_it_can_be_parked() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_unparked_failure").await;
    let mut manager = running(&db).await;
    manager.set_max_auto_retries(3);
    let _frames = manager.take_progress_rx();
    sqlx::query("CREATE TRIGGER reject_failed BEFORE UPDATE OF status ON tasks WHEN NEW.status = 4 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
    sqlx::query("CREATE TRIGGER reject_paused BEFORE UPDATE OF status ON tasks WHEN NEW.status = 2 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    manager.pause_task(ID).await;
    assert_eq!(status(&db).await?.0, 1);
    sqlx::query("DROP TRIGGER reject_failed")
        .execute(&injector)
        .await?;
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    assert_eq!(status(&db).await?.0, 1);
    sqlx::query("DROP TRIGGER reject_paused")
        .execute(&injector)
        .await?;
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    assert_eq!(status(&db).await?.0, 2);
    assert!(manager.retry_pending_task_ids().is_empty());
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 成品只差写状态 3 时恢复：不重新下载；重新下载则作废旧结果。
#[tokio::test]
async fn resuming_an_uncommitted_completion_keeps_the_product() -> TestResult {
    for batch in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_resume_uncommitted").await;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        if let Some(run) = manager.runs.active_mut(ID) {
            run.handle = Some(tokio::spawn(async {}));
        }
        manager.runs.stop(ID, false, false);
        db.update_task_status(ID, 2, "").await?;
        sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
            .execute(&injector)
            .await?;
        finish(&mut manager, completed()).await;
        if batch {
            manager.batch_resume(&[ID.to_owned()]).await;
        } else {
            manager.resume_task(ID).await;
        }
        assert!(
            !manager.runs.is_active(ID),
            "the product must not be downloaded again"
        );
        sqlx::query("DROP TRIGGER reject_done")
            .execute(&injector)
            .await?;
        let retry = manager.receipts.next().await;
        assert!(manager.uncommitted.contains_key(ID));
        if batch {
            manager.on_task_done(retry).await;
            assert_eq!(status(&db).await?.0, 3);
        } else {
            manager.forget(ID);
            manager.on_task_done(retry).await;
            assert_eq!(status(&db).await?.0, 2, "a restart discards the old result");
        }
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 失败等待补写时恢复、却因并发已满只能排队：旧失败不得盖掉排队态。
#[tokio::test]
async fn queueing_a_resume_discards_the_uncommitted_failure() -> TestResult {
    for batch in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_queue_failure").await;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        sqlx::query("CREATE TRIGGER reject_failed BEFORE UPDATE OF status ON tasks WHEN NEW.status = 4 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
            .execute(&injector)
            .await?;
        finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
        occupy_slot(&mut manager, "other", GENERATION + 1, "", false);
        if batch {
            manager.batch_resume(&[ID.to_owned()]).await;
        } else {
            manager.resume_task(ID).await;
        }
        sqlx::query("DROP TRIGGER reject_failed")
            .execute(&injector)
            .await?;
        let retry = manager.receipts.next().await;
        manager.on_task_done(retry).await;
        assert_eq!(status(&db).await?.0, 0);
        assert!(
            manager
                .queue
                .pending
                .iter()
                .any(|queued| queued.task_id == ID)
        );
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 旧 worker 收尾、恢复请求已挂上时只改标签：保存后下载照常恢复，其间被暂停则保持暂停。
#[tokio::test]
async fn a_metadata_edit_keeps_the_pending_resume() -> TestResult {
    for paused_by in [
        None,
        Some(PauseEntry::Batch),
        Some(PauseEntry::All),
        Some(PauseEntry::Queue),
    ] {
        let db = Db::connect("sqlite::memory:").await?;
        let (mut manager, session) = editing_while_reconnecting(&db).await?;
        if let Some(entry) = paused_by {
            entry.pause(&mut manager).await;
        }
        assert!(matches!(
            manager.continue_task_edit(session).await?,
            crate::download_manager::task_properties::TaskEditStep::Applied
        ));
        let queued = manager
            .queue
            .pending
            .iter()
            .any(|queued| queued.task_id == ID);
        assert_eq!(queued, paused_by.is_none());
        assert!(manager.edit_resumes.is_empty());
    }
    Ok(())
}

/// 改属性期间先全部暂停再继续：改完照常恢复；单独暂停则取消编辑并保持暂停。
#[tokio::test]
async fn the_last_request_during_an_edit_wins() -> TestResult {
    for batch in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        let (mut manager, session) = editing_while_reconnecting(&db).await?;
        PauseEntry::All.pause(&mut manager).await;
        if batch {
            manager.batch_resume(&[ID.to_owned()]).await;
        } else {
            manager.resume_task(ID).await;
        }
        manager.continue_task_edit(session).await?;
        assert!(
            manager
                .queue
                .pending
                .iter()
                .any(|queued| queued.task_id == ID)
        );
    }

    let db = Db::connect("sqlite::memory:").await?;
    let (mut manager, _session) = editing_while_reconnecting(&db).await?;
    manager.pause_task(ID).await;
    manager.shutdown().await;
    assert_eq!(status(&db).await?.0, 2);

    // 单独暂停取消了编辑，之后的继续仍然有效。
    let db = Db::connect("sqlite::memory:").await?;
    let (mut manager, session) = editing_while_reconnecting(&db).await?;
    manager.pause_task(ID).await;
    manager.resume_task(ID).await;
    assert!(manager.continue_task_edit(session).await.is_err());
    assert!(
        manager
            .queue
            .pending
            .iter()
            .any(|queued| queued.task_id == ID)
    );
    Ok(())
}

/// 给优先任务改属性会重建它的连接，Boost 不因此结束；用户暂停它则照常结束。
#[tokio::test]
async fn editing_the_priority_task_keeps_the_boost() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let (mut manager, _session) = editing_while_reconnecting(&db).await?;
    manager.priority_task_id = Some(ID.to_owned());
    manager.reconcile_priority().await;
    assert_eq!(manager.priority_task_id.as_deref(), Some(ID));
    manager.pause_task(ID).await;
    assert!(manager.priority_task_id.is_none());
    Ok(())
}

/// 失败状态等待补写时「全部暂停 → 全部开始」/「停止队列 → 启动队列」：后一个请求生效。
#[tokio::test]
async fn starting_everything_resumes_a_paused_uncommitted_failure() -> TestResult {
    for queue in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_start_all").await;
        let mut manager = running_in_later_queue(&db).await?;
        let _frames = manager.take_progress_rx();
        sqlx::query("CREATE TRIGGER reject_failed BEFORE UPDATE OF status ON tasks WHEN NEW.status = 4 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
            .execute(&injector)
            .await?;
        finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
        occupy_slot(&mut manager, "other", GENERATION + 1, "", false);
        if queue {
            PauseEntry::Queue.pause(&mut manager).await;
            manager
                .start_queue(crate::model::LATER_QUEUE_ID.to_owned())
                .await;
        } else {
            manager
                .start_queue(crate::model::LATER_QUEUE_ID.to_owned())
                .await;
            manager.stop_all_uncommitted();
            manager.resume_all_eligible().await;
        }
        sqlx::query("DROP TRIGGER reject_failed")
            .execute(&injector)
            .await?;
        let retry = manager.receipts.next().await;
        manager.on_task_done(retry).await;
        assert_eq!(status(&db).await?.0, 0, "queue={queue}");
        assert!(
            manager
                .queue
                .pending
                .iter()
                .any(|queued| queued.task_id == ID)
        );
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 有定时的任务改别的属性：其间点了继续就提前开始，没点则照旧等到时间。
#[tokio::test]
async fn resuming_a_scheduled_task_under_edit_starts_it_early() -> TestResult {
    for resume in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        manager.runs.release(ID);
        db.update_task_status(ID, 2, "").await?;
        let scheduled_at = crate::auth::now_unix() + 3600;
        let edit = crate::task_edit::EditTask {
            task_id: ID.to_owned(),
            expected_revision: crate::task_edit::snapshot(&db, ID).await?.revision,
            scheduled_at: Some(scheduled_at),
            ..Default::default()
        };
        manager.begin_task_edit(edit).await?;

        // 上一轮的 worker 还没退出：编辑要等它。
        occupy_slot(&mut manager, ID, GENERATION, "", false);
        if let Some(run) = manager.runs.active_mut(ID) {
            run.handle = Some(tokio::spawn(async {}));
        }
        manager.runs.stop(ID, false, false);
        let edit = crate::task_edit::EditTask {
            task_id: ID.to_owned(),
            expected_revision: crate::task_edit::snapshot(&db, ID).await?.revision,
            tags: Some(vec!["kept".to_owned()]),
            ..Default::default()
        };
        let crate::download_manager::task_properties::TaskEditStep::Waiting(session) =
            manager.begin_task_edit(edit).await?
        else {
            return Err("the edit must wait for the old worker".into());
        };
        if resume {
            manager.resume_task(ID).await;
        }
        occupy_slot(&mut manager, "other", GENERATION + 1, "", false);
        finish(&mut manager, WorkerOutcome::Cancelled).await;
        manager.continue_task_edit(session).await?;

        let row = db.load_task_by_id(ID).await?.ok_or("task row")?;
        assert_eq!(
            row.properties.scheduled_at,
            if resume { 0 } else { scheduled_at }
        );
        assert_eq!(
            manager.queue.pending.iter().any(|q| q.task_id == ID),
            resume
        );
    }
    Ok(())
}

/// 旧 writer 还在收尾时不能换链，否则它完成的旧文件会记到新地址名下。
#[tokio::test]
async fn a_stopping_download_rejects_a_new_url() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.pause_task(ID).await;
    assert!(manager.runs.is_stopping(ID));
    let changed = manager
        .change_task_url(ID, "https://example.com/other.bin", None)
        .await;
    assert_eq!(changed, Err("task-active".to_owned()));
    Ok(())
}

/// 「立即清理」不得删掉已记完成、还没收尾的任务，否则它的完成通知会丢。
#[tokio::test]
async fn immediate_retention_spares_a_completion_not_settled_yet() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.pause_task(ID).await;
    manager.completed_record_retention_days = -1;
    db.update_task_status(ID, 3, "").await?;
    let purged = manager
        .purge_expired_completed_records_except(true, &[])
        .await;
    assert_eq!(purged, 0);
    assert_eq!(status(&db).await?.0, 3);
    Ok(())
}

/// 旧位置的文件没清完时，自动清理要留着记录：删掉后再没有东西记得那些文件。
#[tokio::test]
async fn retention_keeps_a_task_with_an_unfinished_move() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    manager.runs.release(ID);
    manager.completed_record_retention_days = -1;
    db.update_task_status(ID, 3, "").await?;
    for prefix in [
        crate::db::EDIT_JOURNAL_PREFIX,
        crate::db::BT_MOVE_JOURNAL_PREFIX,
    ] {
        let journal = format!("{prefix}{ID}");
        db.set_config(&journal, "{}").await?;
        assert_eq!(manager.purge_expired_completed_records(true).await, 0);
        assert_eq!(status(&db).await?.0, 3);
        assert!(db.get_config(&journal).await?.is_some());
        sqlx::query("DELETE FROM config WHERE key = $1")
            .bind(&journal)
            .execute(db.pool())
            .await?;
    }
    assert_eq!(manager.purge_expired_completed_records(true).await, 1);
    Ok(())
}

/// 批量开始用掉定时：之后改属性不得再按旧定时停下它。
#[tokio::test]
async fn batch_resume_consumes_the_schedule() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    manager.runs.release(ID);
    db.update_task_status(ID, 2, "").await?;
    let edit = crate::task_edit::EditTask {
        task_id: ID.to_owned(),
        expected_revision: crate::task_edit::snapshot(&db, ID).await?.revision,
        scheduled_at: Some(crate::auth::now_unix() + 3600),
        ..Default::default()
    };
    manager.begin_task_edit(edit).await?;
    assert!(manager.scheduled_tasks.contains_key(ID));
    occupy_slot(&mut manager, "other", GENERATION + 1, "", false);
    manager.batch_resume(&[ID.to_owned()]).await;
    let row = db.load_task_by_id(ID).await?.ok_or("task row")?;
    assert_eq!(row.properties.scheduled_at, 0);
    assert!(!manager.scheduled_tasks.contains_key(ID));
    Ok(())
}

/// 重试到点时搬移还没收拾完：恢复被挡下，但不再算作等待重试。
#[tokio::test]
async fn a_retry_held_by_an_unfinished_move_is_not_pending() -> TestResult {
    for batch in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
        assert_eq!(manager.retry_pending_task_ids(), [ID]);
        let journal = crate::task_edit::storage::MovePlan::journal_key(ID);
        db.set_config(&journal, "{}").await?;
        if batch {
            manager.batch_resume(&[ID.to_owned()]).await;
        } else {
            manager.resume_task(ID).await;
        }
        assert!(manager.retry_pending_task_ids().is_empty());
        assert!(!manager.runs.is_active(ID));
    }
    Ok(())
}

/// 停机时先记下已发布的成品，不等其余还在退出的 worker：系统可能中途强杀进程。
#[tokio::test]
async fn shutdown_records_a_completion_before_slow_workers_exit() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    let release = tokio_util::sync::CancellationToken::new();
    occupy_slot(&mut manager, "slow", GENERATION + 1, "", false);
    if let Some(run) = manager.runs.active_mut("slow") {
        run.handle = Some(tokio::spawn(release.clone().cancelled_owned()));
    }
    manager
        .receipts
        .push(TaskDone::finished(ID.to_owned(), GENERATION, completed()));
    let journal =
        crate::task_activity::JournalSink::start(db.clone(), std::sync::Arc::new(crate::NoopSink));
    let mut events = crate::event_loop::EventLoop::new(&mut manager, &journal);
    let recorded = async {
        while status(&db).await?.0 != 3 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        release.cancel();
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (report, recorded) = tokio::join!(
        events.stop(&mut manager, &journal),
        tokio::time::timeout(std::time::Duration::from_secs(4), recorded)
    );
    recorded??;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    Ok(())
}

/// 失败任务改属性期间点了继续、再批量暂停：自动重试一并撤下。
#[tokio::test]
async fn pausing_a_failed_task_under_edit_cancels_its_retry() -> TestResult {
    for entry in [PauseEntry::Batch, PauseEntry::All, PauseEntry::Queue] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = running_in_later_queue(&db).await?;
        let _frames = manager.take_progress_rx();
        finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
        assert_eq!(manager.retry_pending_task_ids(), [ID]);
        let _edit = manager.edit_jobs.begin(ID).ok_or("edit guard")?;
        manager.resume_task(ID).await;
        assert_eq!(manager.pending_resume_task_ids(), [ID]);
        entry.pause(&mut manager).await;
        assert_eq!(status(&db).await?.0, 2);
        assert!(manager.retry_pending_task_ids().is_empty());
        assert!(manager.edit_resumes.is_empty());
    }
    Ok(())
}

/// 已改成定时开始的任务，停机时不得写回等待，否则下次启动会提前下载。
#[tokio::test]
async fn shutdown_keeps_a_scheduled_task_waiting_for_its_time() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    manager.runs.release(ID);
    db.update_task_status(ID, 2, "").await?;
    let edit = crate::task_edit::EditTask {
        task_id: ID.to_owned(),
        expected_revision: crate::task_edit::snapshot(&db, ID).await?.revision,
        scheduled_at: Some(crate::auth::now_unix() + 3600),
        ..Default::default()
    };
    manager.begin_task_edit(edit).await?;
    manager
        .edit_resumes
        .insert(ID.to_owned(), Some(String::new()));
    manager.shutdown().await;
    assert_eq!(status(&db).await?.0, 2);
    Ok(())
}

/// 改属性期间退出：挂着的恢复写回等待，下次启动继续。
#[tokio::test]
async fn shutdown_during_an_edit_requeues_the_task() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let (mut manager, _session) = editing_while_reconnecting(&db).await?;
    assert_eq!(status(&db).await?.0, 2);
    manager.shutdown().await;
    assert_eq!(status(&db).await?.0, 0);
    Ok(())
}

/// 旧 worker 停止中、恢复请求已挂上时开始只改标签的编辑，随后 worker 退出。
async fn editing_while_reconnecting(
    db: &Db,
) -> Result<
    (
        DownloadManager,
        crate::download_manager::task_properties::TaskEditSession,
    ),
    Box<dyn std::error::Error>,
> {
    use crate::download_manager::task_properties::TaskEditStep;

    let mut manager = running_in_later_queue(db).await?;
    let _frames = manager.take_progress_rx();
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.runs.stop(ID, false, true);
    db.update_task_status(ID, 2, "").await?;
    let edit = crate::task_edit::EditTask {
        task_id: ID.to_owned(),
        expected_revision: crate::task_edit::snapshot(db, ID).await?.revision,
        tags: Some(vec!["kept".to_owned()]),
        ..Default::default()
    };
    let TaskEditStep::Waiting(session) = manager.begin_task_edit(edit).await? else {
        return Err("the edit must wait for the old worker".into());
    };
    // 占满并发：恢复只排队，测试不发起真实下载。
    occupy_slot(&mut manager, "other", GENERATION + 1, "", false);
    finish(&mut manager, WorkerOutcome::Cancelled).await;
    Ok((manager, session))
}

/// 失败等待补写时被暂停、随即退出：下次启动仍是暂停。
#[tokio::test]
async fn shutdown_keeps_a_paused_uncommitted_failure_paused() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_pause_shutdown").await;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    sqlx::query("CREATE TRIGGER reject_failed BEFORE UPDATE OF status ON tasks WHEN NEW.status = 4 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    finish(&mut manager, WorkerOutcome::failed("connection reset")).await;
    manager.pause_task(ID).await;
    sqlx::query("DROP TRIGGER reject_failed")
        .execute(&injector)
        .await?;
    assert!(manager.flush_uncommitted().await);
    assert_eq!(status(&db).await?.0, 2);
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 完成状态等待补写时库里还是暂停：改名与改目录要等它落库，否则补写会认错文件。
#[tokio::test]
async fn an_uncommitted_completion_rejects_path_edits() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_edit_uncommitted").await;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.runs.stop(ID, false, false);
    db.update_task_status(ID, 2, "").await?;
    sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    finish(&mut manager, completed()).await;
    assert_eq!(status(&db).await?.0, 2);

    assert_eq!(
        manager.rename_task(ID, "b.bin").await,
        Err("task-active".to_owned())
    );
    let edit = crate::task_edit::EditTask {
        task_id: ID.to_owned(),
        expected_revision: crate::task_edit::snapshot(&db, ID).await?.revision,
        save_dir: Some(dir.to_string_lossy().into_owned()),
        ..Default::default()
    };
    assert_eq!(
        manager
            .change_task_url(ID, "https://example.com/other.bin", None)
            .await,
        Err("task-active".to_owned())
    );
    let rejected = manager.begin_task_edit(edit).await.err();
    assert_eq!(rejected.as_deref(), Some("edit-busy"));
    #[cfg(feature = "bt")]
    {
        sqlx::query("UPDATE tasks SET url = $1 WHERE id = $2")
            .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
            .bind(ID)
            .execute(db.pool())
            .await?;
        assert!(matches!(
            manager.recheck_bt_task(ID).await,
            Err(crate::bt_task_files::BtTaskOpError::StateConflict(message))
                if message.contains("finalized")
        ));
    }

    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[cfg(feature = "bt")]
async fn pause_uncommitted_completion(entry: PauseEntry) -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_pause_uncommitted").await;
    let mut manager = running_in_later_queue(&db).await?;
    let _frames = manager.take_progress_rx();
    completed_while_reconnecting(&db, &mut manager, crate::model::SEEDING_STATUS_ACTIVE).await?;
    sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    finish(&mut manager, completed()).await;
    entry.pause(&mut manager).await;
    sqlx::query("DROP TRIGGER reject_done")
        .execute(&injector)
        .await?;
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    let task = db.load_task_by_id(ID).await?.ok_or("task row")?;
    assert_eq!(task.status, 3);
    assert_eq!(
        task.seeding_status,
        crate::bt_seeding::SeedingStopReason::UserStopped.as_i32()
    );
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 状态 3 落库即放开成品：自动哈希、插件与改名不等暂存目录清完。
#[cfg(feature = "bt")]
#[tokio::test]
async fn products_are_released_before_staging_cleanup_ends() -> TestResult {
    use crate::downloader::outcome::AfterCommit;

    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    let lease = db.moving_outputs.protect("/tmp/a.bin".into());
    let mut outcome = completed();
    if let WorkerOutcome::Completed(done) = &mut outcome {
        done.after_commit = Some(AfterCommit::new(vec![lease], std::future::pending()));
    }
    finish(&mut manager, outcome).await;
    assert_eq!(status(&db).await?.0, 3);
    assert!(!db.moving_outputs.has_live_paths());
    assert!(
        manager
            .after_commits
            .get(ID)
            .is_some_and(|done| !done.is_cancelled()),
        "cleanup still running"
    );
    Ok(())
}

/// 停机时重试定时器不再触发：没写成的完成状态立即补写。
#[tokio::test]
async fn shutdown_saves_a_completion_that_was_waiting_for_retry() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_flush").await;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    finish(&mut manager, completed()).await;
    assert!(!manager.flush_uncommitted().await);
    assert_eq!(status(&db).await?.0, 1);

    finish_again(&mut manager).await;
    sqlx::query("DROP TRIGGER reject_done")
        .execute(&injector)
        .await?;
    assert!(manager.flush_uncommitted().await);
    assert_eq!(status(&db).await?.0, 3);

    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 停机期间优先任务完成：Boost 留给下次启动恢复让位任务。
#[tokio::test]
async fn a_priority_task_finishing_during_shutdown_keeps_the_boost() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    manager.priority_task_id = Some(ID.to_owned());
    manager.record_auto_paused("yielded");
    drop(manager.runs.shutdown());
    manager
        .settle_after_shutdown(TaskDone::finished(ID.to_owned(), GENERATION, completed()))
        .await;
    assert_eq!(status(&db).await?.0, 3);
    assert_eq!(manager.priority_task_id.as_deref(), Some(ID));
    assert_eq!(manager.auto_paused_ids, ["yielded"]);
    Ok(())
}

/// 退出时唯一在跑的任务恰好收尾、其余还在排队：队列没有下完，不能通知「队列完成」。
#[tokio::test]
async fn a_completion_during_shutdown_does_not_drain_a_waiting_queue() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, ID, "/tmp", "a.bin", 1).await;
    insert_task_at_status(&db, "waiting", "/tmp", "b.bin", 0).await;
    let sink = std::sync::Arc::new(super::RecordingSink::new());
    let mut manager = super::sched_manager_with_sink(&db, 1, sink.clone());
    let _frames = manager.take_progress_rx();
    occupy_slot(&mut manager, ID, GENERATION, "q", false);
    let mut waiting = db.load_task_by_id("waiting").await?.ok_or("task row")?;
    waiting.queue_id = "q".to_owned();
    manager
        .queue
        .pending
        .push_back(crate::download_manager::QueuedTask::for_resume(waiting));
    manager.sync_queue_occupancy();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    manager.begin_shutdown(deadline).await.await;
    manager
        .settle_after_shutdown(TaskDone::finished(ID.to_owned(), GENERATION, completed()))
        .await;
    assert_eq!(status(&db).await?.0, 3);
    let events: Vec<String> = super::collected_notices(&sink)
        .into_iter()
        .map(|notice| notice.event)
        .collect();
    assert_eq!(events, ["queue.started", "task.completed"]);
    Ok(())
}

/// 暂停直播录制后立刻退出、保存失败：重启后要看到失败原因，不能只显示已暂停。
#[tokio::test]
async fn an_unsaved_recording_is_reported_even_during_shutdown() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    if let Some(run) = manager.runs.active_mut(ID) {
        run.recording = Some(crate::recording::Control::new(ID));
    }
    manager.runs.stop(ID, false, false);
    db.update_task_status(ID, 2, "").await?;
    drop(manager.runs.shutdown());
    manager
        .settle_after_shutdown(TaskDone::finished(
            ID.to_owned(),
            GENERATION,
            WorkerOutcome::failed("disk full"),
        ))
        .await;
    assert_eq!(status(&db).await?, (4, "disk full".to_owned()));
    Ok(())
}

/// 为重建连接而停、等着恢复的任务：停机后仍算被中断，下次启动会继续。
#[tokio::test]
async fn a_task_waiting_to_resume_is_requeued_on_shutdown() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.runs.stop(ID, false, true);
    db.update_task_status(ID, 2, "").await?;
    manager.shutdown().await;
    assert_eq!(status(&db).await?.0, 0);
    Ok(())
}

/// 暂停后完成、第一次写库失败：补写之前不当作暂停收尾，挂着的恢复请求也不能重下成品。
#[tokio::test]
async fn a_stopped_completion_waits_for_its_retry() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("settle_stopped").await;
    let mut manager = running(&db).await;
    let mut frames = manager.take_progress_rx().ok_or("frames")?;
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.runs.stop(ID, false, true);
    db.update_task_status(ID, 2, "").await?;
    sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    finish(&mut manager, completed()).await;
    assert!(!manager.runs.is_active(ID) && !manager.runs.is_stopping(ID));
    assert!(
        frames.try_recv().is_err(),
        "no paused frame before the retry"
    );

    sqlx::query("DROP TRIGGER reject_done")
        .execute(&injector)
        .await?;
    let retry = manager.receipts.next().await;
    manager.on_task_done(retry).await;
    assert_eq!(status(&db).await?.0, 3);
    assert_eq!(frames.try_recv()?.status, 3);

    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 「文件已存在」的答复晚于暂停到达：停止中的登记要释放，否则任务再也恢复不了。
#[tokio::test]
async fn a_decision_arriving_after_a_pause_releases_the_run() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = running(&db).await;
    let _frames = manager.take_progress_rx();
    if let Some(run) = manager.runs.active_mut(ID) {
        run.handle = Some(tokio::spawn(async {}));
        run.awaiting_decision = true;
    }
    manager.pause_task(ID).await;
    assert!(manager.runs.is_stopping(ID));
    manager
        .on_task_done(TaskDone {
            task_id: ID.to_owned(),
            generation: GENERATION,
            phase: TaskDonePhase::DecisionReady(crate::selection::FileExistsChoice::Cancel),
        })
        .await;
    assert!(!manager.runs.is_stopping(ID));
    assert_eq!(status(&db).await?.0, 2);
    Ok(())
}

/// 完成时恰好写不了库：槽位照常释放，稍后补写；其间重新起跑则旧结果作废。
#[tokio::test]
async fn a_rejected_completion_write_is_retried() -> TestResult {
    for restarted in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("settle_retry").await;
        let mut manager = running(&db).await;
        let _frames = manager.take_progress_rx();
        let mut receipts = manager.take_done_rx().ok_or("done receiver")?;
        sqlx::query("CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
            .execute(&injector)
            .await?;
        finish(&mut manager, completed()).await;
        assert_eq!(status(&db).await?.0, 1);
        assert!(!manager.runs.is_active(ID));

        sqlx::query("DROP TRIGGER reject_done")
            .execute(&injector)
            .await?;
        if restarted {
            manager.uncommitted.remove(ID);
        }
        let retry = receipts.recv().await.ok_or("retry receipt")?;
        assert!(matches!(retry.phase, TaskDonePhase::RetryCommit));
        manager.on_task_done(retry).await;
        assert_eq!(status(&db).await?.0, if restarted { 1 } else { 3 });

        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

/// 按发生顺序记下核对、终态帧与完成事件；完成事件到来时终态帧必须已在进度通道里。
struct SettleOrder {
    steps: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    frames: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<crate::job::ProgressUpdate>>>,
}

impl SettleOrder {
    fn note(&self, step: &'static str) {
        self.steps.lock().expect("steps").push(step);
    }

    fn drain_frames(&self) {
        let mut frames = self.frames.lock().expect("frames");
        while let Some(frame) = frames.as_mut().and_then(|frames| frames.try_recv().ok()) {
            if frame.task_id == ID && frame.status == 3 {
                self.note("frame");
            }
        }
    }

    fn steps(&self) -> Vec<&'static str> {
        self.drain_frames();
        self.steps.lock().expect("steps").clone()
    }
}

impl crate::events::EventSink for SettleOrder {
    fn emit(&self, event: crate::events::EngineEvent) {
        use crate::events::EngineEvent;
        self.drain_frames();
        match event {
            EngineEvent::TaskChanged(task) if task.status == 3 => self.note("changed"),
            EngineEvent::TaskNotice(_) => self.note("notice"),
            _ => {}
        }
    }
}

/// 来源标记和插件 onDone 会改变成品身份：录制的交付核对做完之前，终态帧、完成事件与
/// 完成钩子都不得开始。正常结束与停止并保存走同一顺序。
#[tokio::test]
async fn recording_reconciliation_precedes_the_frame_and_completion_hooks() -> TestResult {
    use crate::downloader::outcome::AfterCommit;
    for stopped in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, ID, "/tmp", "a.bin", 1).await;
        let steps = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::new(SettleOrder {
            steps: steps.clone(),
            frames: std::sync::Mutex::new(None),
        });
        let mut manager = super::sched_manager_with_sink(&db, 1, sink.clone());
        *sink.frames.lock().expect("frames") = manager.take_progress_rx();
        occupy_slot(&mut manager, ID, GENERATION, "", false);
        if stopped {
            manager.pause_task(ID).await;
        }
        steps.lock().expect("steps").clear();

        let (started, reached) = tokio::sync::oneshot::channel::<()>();
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let mut outcome = completed();
        if let WorkerOutcome::Completed(done) = &mut outcome {
            done.after_commit = Some(AfterCommit::recording(async move {
                started.send(()).expect("announce reconciliation");
                wait.await.expect("release reconciliation");
                steps.lock().expect("steps").push("reconciled");
            }));
        }
        {
            let settling = finish(&mut manager, outcome);
            tokio::pin!(settling);
            tokio::select! {
                () = &mut settling => return Err("settled before reconciliation".into()),
                reached = reached => reached?,
            }
            // 核对未放行：再给收尾一段时间，它也不能越过去。
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), &mut settling)
                    .await
                    .is_err(),
                "stopped={stopped}"
            );
            assert_eq!(status(&db).await?.0, 3, "stopped={stopped}");
            assert!(sink.steps().is_empty(), "stopped={stopped}");
            release
                .send(())
                .map_err(|()| "reconciliation ended early")?;
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut settling).await?;
        }
        assert_eq!(
            sink.steps(),
            ["reconciled", "frame", "changed", "notice"],
            "stopped={stopped}"
        );
    }
    Ok(())
}
