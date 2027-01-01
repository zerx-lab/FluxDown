//! 运行状态收尾：暂停与完成竞争、迟到的运行阶段写入、起跑失败回执、删除失败后的落态。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{
    RecordingSink, collected_notices, insert_task_at_status, occupy_slot, sched_manager,
    sched_manager_with_sink, sqlite_fault_fixture,
};
use crate::db::Db;
use crate::download_manager::run_registry::ActiveRun;
use crate::download_manager::{DownloadManager, TaskDone, TaskDonePhase};
use crate::downloader::outcome::WorkerOutcome;
use crate::events::EngineEvent;

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn status_of(db: &Db, id: &str) -> Result<i32, Box<dyn std::error::Error>> {
    Ok(db
        .load_task_by_id(id)
        .await?
        .ok_or("task row missing")?
        .status)
}

#[tokio::test]
async fn late_run_phase_write_cannot_revive_a_stopped_task() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    for status in [2, 3, 4] {
        let id = format!("stopped-{status}");
        insert_task_at_status(&db, &id, "/tmp", "file.bin", status).await;
        for phase in [5, 1] {
            assert!(!db.enter_run_phase(&id, phase).await?);
            assert_eq!(status_of(&db, &id).await?, status);
        }
    }
    for status in [0, 1, 5] {
        let id = format!("running-{status}");
        insert_task_at_status(&db, &id, "/tmp", "file.bin", status).await;
        assert!(db.enter_run_phase(&id, 1).await?);
        assert_eq!(status_of(&db, &id).await?, 1);
    }
    assert!(!db.enter_run_phase("deleted", 1).await?);
    Ok(())
}

/// 起跑认领后立刻播「准备中」，不等 worker 联网探测：客户端手上的旧「失败」要马上让位。
#[tokio::test]
async fn claiming_a_run_announces_that_the_old_failure_is_over() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "retry", "/tmp", "file.bin", 4).await;
    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());

    assert!(manager.claim_run("retry", "", false).await);
    let announced: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::TaskProgress {
                task_id,
                status,
                error_message,
                ..
            } => Some((task_id, status, error_message)),
            _ => None,
        })
        .collect();
    assert_eq!(announced, [("retry".to_owned(), 5, String::new())]);
    Ok(())
}

/// 暂停到达时文件已定稿：任务保持完成，完成通知恰好一次，不发暂停通知。
#[tokio::test]
async fn completion_racing_a_pause_is_announced_exactly_once() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "race", "/tmp", "file.bin", 1).await;
    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());
    let _progress = manager.take_progress_rx();
    occupy_slot(&mut manager, "race", 7, "", false);

    manager.pause_task("race").await;
    db.update_task_status("race", 3, "").await?;
    for _ in 0..2 {
        manager
            .on_task_done(TaskDone {
                task_id: "race".to_owned(),
                generation: 7,
                phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
            })
            .await;
    }

    let events: Vec<_> = collected_notices(&sink)
        .into_iter()
        .map(|notice| notice.event)
        .collect();
    assert_eq!(events, ["task.completed"]);
    assert_eq!(status_of(&db, "race").await?, 3);
    Ok(())
}

/// 起跑认领写库失败：任务失败并留下一次可对账的回执，槽位随回执释放。
#[tokio::test]
async fn failed_claim_settles_through_one_matching_done() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("claim_failure").await;
    insert_task_at_status(&db, "claim", &dir.to_string_lossy(), "file.bin", 2).await;
    sqlx::query("CREATE TRIGGER reject_claim BEFORE UPDATE OF status ON tasks WHEN NEW.status = 5 BEGIN SELECT RAISE(FAIL, 'claim rejected'); END")
        .execute(&injector)
        .await?;
    let mut manager = sched_manager(&db, 1);
    manager.set_max_auto_retries(0);
    let _progress = manager.take_progress_rx();

    assert!(!manager.claim_run("claim", "", false).await);
    let done = manager.receipts.try_next().ok_or("receipt")?;
    assert!(manager.receipts.try_next().is_none());
    manager.on_task_done(done).await;
    assert_eq!(status_of(&db, "claim").await?, 4);
    assert!(!manager.runs.is_active("claim"));
    assert!(manager.has_capacity());

    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 被取消后还要一段时间才写完尾部进度的 worker。
fn occupy_with_slow_flush(manager: &mut DownloadManager, id: &str, is_bt: bool) -> Arc<AtomicBool> {
    let flushed = Arc::new(AtomicBool::new(false));
    let token = CancellationToken::new();
    let (stop, done) = (token.clone(), flushed.clone());
    let handle = tokio::spawn(async move {
        stop.cancelled().await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        done.store(true, Ordering::SeqCst);
    });
    manager.runs.insert_active(
        id.to_owned(),
        ActiveRun {
            awaiting_decision: false,
            token,
            recording: None,
            generation: 1,
            handle: Some(handle),
            is_bt,
            queue_id: String::new(),
            site_user_agent_rules: None,
            active_identity: None,
        },
    );
    flushed
}

/// 刚暂停、仍在落盘的 worker 也要等完再关停。
#[tokio::test]
async fn shutdown_waits_for_a_paused_worker_to_flush() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "paused", "/tmp", "a.bin", 1).await;
    let mut manager = sched_manager(&db, 1);
    let _progress = manager.take_progress_rx();
    let flushed = occupy_with_slow_flush(&mut manager, "paused", false);
    manager.pause_task("paused").await;
    assert!(!flushed.load(Ordering::SeqCst));
    manager.shutdown().await;
    assert!(flushed.load(Ordering::SeqCst));
    Ok(())
}

/// 重建会话要等旧 worker 退出，且恢复请求留给它的结束回执，不会两个 writer 并存。
#[cfg(feature = "bt")]
#[tokio::test]
async fn session_rebuild_waits_for_the_old_worker() -> TestResult {
    let (work, port) = super::bt_test_dir("rebuild_slow_worker");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 1).await;
    let mut manager = super::bt_test_manager(db, &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    manager.ensure_bt_session().await?;
    let flushed = occupy_with_slow_flush(&mut manager, "bt", true);

    manager.invalidate_bt_session().await;
    assert!(!flushed.load(Ordering::SeqCst), "actor 不等待旧 worker");
    super::settle_bt_rebuild(&mut manager).await;

    assert!(flushed.load(Ordering::SeqCst));
    assert!(!manager.runs.is_active("bt"));
    assert!(manager.runs.is_resuming("bt"));
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 重建时还没有 worker 的任务（等插件解析）没有回执来恢复它，必须排队等新会话；已写成完成、
/// 回执还在排队的任务不能改写成暂停。
#[cfg(feature = "bt")]
#[tokio::test]
async fn session_rebuild_requeues_placeholders_and_keeps_completions() -> TestResult {
    let (work, port) = super::bt_test_dir("rebuild_placeholder");
    let db = Db::connect("sqlite::memory:").await?;
    for (id, status) in [("resolving", 5), ("finished", 3)] {
        insert_task_at_status(&db, id, &work.to_string_lossy(), "a.bin", status).await;
        sqlx::query("UPDATE tasks SET url = $1 WHERE id = $2")
            .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
            .bind(id)
            .execute(db.pool())
            .await?;
    }
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    manager.ensure_bt_session().await?;
    occupy_slot(&mut manager, "resolving", 7, "", true);
    occupy_slot(&mut manager, "finished", 8, "", true);
    if let Some(run) = manager.runs.active_mut("resolving") {
        run.handle = None;
    }

    manager.invalidate_bt_session().await;
    assert_eq!(status_of(&db, "resolving").await?, 0);
    assert_eq!(status_of(&db, "finished").await?, 3);
    assert!(manager.runs.is_active("finished"), "由它的回执收尾");

    super::settle_bt_rebuild(&mut manager).await;
    assert!(manager.runs.is_active("resolving"));
    assert_eq!(status_of(&db, "finished").await?, 3);
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 分类结果在会话重建期间返回：授权已消费，重建结束后仍要搬到分类目录。
#[cfg(all(feature = "bt", feature = "plugins"))]
#[tokio::test]
async fn a_bt_archive_waits_for_the_session_rebuild() -> TestResult {
    use crate::download_manager::bt_archive::WorkResult;

    let (work, port) = super::bt_test_dir("archive_rebuild");
    let save_dir = work.to_string_lossy().into_owned();
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &save_dir, "a.bin", 3).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    std::fs::write(work.join("a.bin"), b"product")?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    manager.ensure_bt_session().await?;
    manager.invalidate_bt_session().await;

    let target = work.join("Videos");
    manager.bt_archive_results.lock().await.insert(
        "bt".to_owned(),
        WorkResult::Plan {
            from: save_dir,
            target: Ok(Some(target.to_string_lossy().into_owned())),
        },
    );
    manager
        .on_task_done(TaskDone {
            task_id: "bt".to_owned(),
            generation: 0,
            phase: TaskDonePhase::BtArchiveWorkReady,
        })
        .await;
    assert!(work.join("a.bin").exists(), "重建期间不搬");
    super::settle_bt_rebuild(&mut manager).await;

    while !manager.bt_archive_results.lock().await.is_empty() {
        let done = tokio::time::timeout(Duration::from_secs(20), manager.receipts.next()).await?;
        manager.on_task_done(done).await;
    }
    assert_eq!(std::fs::read(target.join("a.bin"))?, b"product");
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!(std::path::Path::new(&row.save_dir), target);
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 为搬移暂停的下载：停机时写回等待，下次启动继续；用户在搬移期间暂停则保持暂停。
#[cfg(feature = "bt")]
#[tokio::test]
async fn shutdown_during_a_bt_move_keeps_the_download_going() -> TestResult {
    use crate::download_manager::BtMoveStart;

    for user_paused in [false, true] {
        let (work, port) = super::bt_test_dir("move_intent");
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 1).await;
        sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
            .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
            .execute(db.pool())
            .await?;
        let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
        let _progress = manager.take_progress_rx();
        occupy_slot(&mut manager, "bt", 7, "", true);
        if let Some(run) = manager.runs.active_mut("bt") {
            run.handle = Some(tokio::spawn(async {}));
        }
        let target = work.join("moved").to_string_lossy().into_owned();
        assert!(matches!(
            manager.begin_bt_move("bt", &target).await?,
            BtMoveStart::Wait
        ));
        manager
            .on_task_done(TaskDone::finished(
                "bt".to_owned(),
                7,
                WorkerOutcome::Cancelled,
            ))
            .await;
        let BtMoveStart::Started(job) = manager.begin_bt_move("bt", &target).await? else {
            return Err("the move must start once the worker is gone".into());
        };
        if user_paused {
            manager.pause_task("bt").await;
        }
        manager.shutdown().await;
        let expected = if user_paused { 2 } else { 0 };
        assert_eq!(status_of(&db, "bt").await?, expected);
        drop(job);
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 上次改目录没收拾完：不能连文件一起删，但仅删记录必须放行，并带走搬移日志。
#[cfg(feature = "bt")]
#[tokio::test]
async fn an_unfinished_move_still_allows_removing_the_record() -> TestResult {
    let (work, port) = super::bt_test_dir("move_lockout");
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    for batch in [false, true] {
        insert_task_at_status(&db, "kept", &work.to_string_lossy(), "a.bin", 3).await;
        std::fs::write(work.join("a.bin"), b"product")?;
        let key = format!("{}kept", crate::db::EDIT_JOURNAL_PREFIX);
        db.set_config(&key, "{}").await?;
        let ids = ["kept".to_owned()];
        if batch {
            assert_eq!(manager.delete_tasks_batch(&ids, true).await?.failed, 1);
            assert_eq!(manager.delete_tasks_batch(&ids, false).await?.deleted, 1);
        } else {
            assert!(manager.delete_task("kept", true).await.is_err());
            assert!(manager.delete_task("kept", false).await.is_ok());
        }
        assert!(db.load_task_by_id("kept").await?.is_none());
        assert_eq!(db.get_config(&key).await?, None);
        assert_eq!(std::fs::read(work.join("a.bin"))?, b"product");
    }
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 启动清理只删空壳：有数据的、正在改目录的暂存目录都留下。
#[cfg(feature = "bt")]
#[tokio::test]
async fn startup_cleanup_keeps_staging_dirs_in_use() -> TestResult {
    use crate::download_manager::startup_cleanup::{StageGate, remove_stale_stage_dirs};

    let root = tempfile::tempdir()?;
    let db = Db::connect("sqlite::memory:").await?;
    let save_dir = root.path().to_string_lossy().into_owned();
    let stage = |id: &str| {
        root.path()
            .join(format!("{}{id}", crate::bt_downloader::BT_STAGE_PREFIX))
    };
    for id in ["data", "moving", "empty"] {
        insert_task_at_status(&db, id, &save_dir, "a.bin", 2).await;
        std::fs::create_dir(stage(id))?;
    }
    std::fs::create_dir(stage("gone"))?;
    std::fs::write(stage("data").join("piece"), b"data")?;
    let journal = format!("{}moving", crate::db::EDIT_JOURNAL_PREFIX);
    db.set_config(&journal, "{}").await?;

    remove_stale_stage_dirs(db, StageGate::default(), [save_dir].into()).await;
    assert_eq!(std::fs::read(stage("data").join("piece"))?, b"data");
    assert!(stage("moving").exists());
    assert!(!stage("empty").exists());
    assert!(!stage("gone").exists());
    Ok(())
}

#[tokio::test]
async fn startup_restores_only_saved_segments_in_track_coordinates() -> TestResult {
    let work = tempfile::tempdir()?;
    let db = Db::connect("sqlite::memory:").await?;
    let dir = work.path().to_string_lossy();
    for id in ["audio", "video", "plain", "empty"] {
        insert_task_at_status(&db, id, &dir, id, 2).await;
        db.update_task_total_bytes(id, 17).await?;
        if id != "empty" {
            db.insert_segments(id, &[(1, 4, 7), (0, 0, 3)]).await?;
            db.update_segment_progress(id, 1, 2).await?;
        }
        if matches!(id, "audio" | "video") {
            db.save_audio_url(id, "https://example.test/audio").await?;
            std::fs::write(work.path().join(id), b"123456789")?;
        }
    }
    std::fs::write(super::download_temp_path(&dir, "video"), b"partial")?;
    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());
    manager.load_and_send_all_tasks().await;
    let mut seen = Vec::new();
    let mut snapshot_sent = false;
    for event in sink.events() {
        match event {
            EngineEvent::TasksSnapshot(tasks) => snapshot_sent = tasks.len() == 4,
            EngineEvent::SegmentProgress {
                task_id,
                total_bytes,
                segment_count,
                segments,
            } => {
                assert!(snapshot_sent);
                assert_eq!(total_bytes, 17);
                assert_eq!(usize::try_from(segment_count)?, segments.len());
                let rows: Vec<_> = segments
                    .iter()
                    .map(|s| (s.index, s.start_byte, s.end_byte, s.downloaded_bytes))
                    .collect();
                if task_id == "audio" {
                    assert_eq!(rows, [(-1, 0, 8, 9), (0, 9, 12, 0), (1, 13, 16, 2)]);
                } else {
                    assert_eq!(rows, [(0, 0, 3, 0), (1, 4, 7, 2)]);
                }
                seen.push(task_id);
            }
            _ => {}
        }
    }
    seen.sort();
    assert_eq!(seen, ["audio", "plain", "video"]);
    manager.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn startup_restores_segment_groups_across_batch_boundaries() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    sqlx::query(
        "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<501)
         INSERT INTO tasks (id, url, file_name, save_dir, status, created_at)
         SELECT printf('%03d', n), 'https://example.test/file', 'f', '/tmp', 2, printf('%03d', n)
         FROM seq",
    )
    .execute(db.pool())
    .await?;
    for id in ["001", "002", "501"] {
        db.insert_segments(id, &[(0, 0, 10)]).await?;
    }
    db.insert_segments("003", &[(0, 0, 10), (1, 11, 20)])
        .await?;
    sqlx::query(
        "UPDATE task_segments SET downloaded_bytes = 'broken'
         WHERE task_id = '003' AND segment_index = 1",
    )
    .execute(db.pool())
    .await?;
    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());
    manager.startup_reset_done = true;
    manager.load_and_send_all_tasks().await;
    let restored: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::SegmentProgress { task_id, .. } => Some(task_id),
            _ => None,
        })
        .collect();
    assert_eq!(restored, ["501", "002", "001"]);
    manager.shutdown().await;
    Ok(())
}

/// 启动装载只有一次机会：库短暂被占用时要重试，不能整个会话都不矫正状态。
#[tokio::test]
async fn startup_retries_a_busy_database() -> TestResult {
    let (dir, db, injector) = super::sqlite_fault_fixture("startup_busy").await;
    insert_task_at_status(&db, "a", "/tmp", "a.bin", 1).await;
    sqlx::query("CREATE TRIGGER busy BEFORE UPDATE OF status ON tasks BEGIN SELECT RAISE(FAIL, 'database is locked'); END")
        .execute(&injector)
        .await?;
    let mut manager = sched_manager(&db, 1);
    let recover = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query("DROP TRIGGER busy").execute(&injector).await
    };
    let ((), dropped) = tokio::join!(manager.load_and_send_all_tasks(), recover);
    dropped?;
    assert_eq!(db.load_task_by_id("a").await?.ok_or("task row")?.status, 2);
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 成品被用户移走：暂存里剩的是未选文件的边界字节，启动时不能拿它顶替成品。
#[cfg(feature = "bt")]
#[tokio::test]
async fn startup_never_replaces_a_moved_product_with_leftovers() -> TestResult {
    for finished in [true, false] {
        let work = tempfile::tempdir()?;
        let app_data = work.path().to_string_lossy().into_owned();
        let save = work.path().join("save");
        let stage = save.join(format!("{}bt", crate::bt_downloader::BT_STAGE_PREFIX));
        std::fs::create_dir_all(&stage)?;
        std::fs::write(stage.join("B.mkv"), b"\0\0edge")?;
        if finished {
            let sidecar = crate::bt_partfile::sidecar_path(&app_data, "bt");
            std::fs::create_dir_all(sidecar.parent().ok_or("sidecar folder")?)?;
            std::fs::write(sidecar, b"parts")?;
        }
        let db = Db::connect("sqlite::memory:").await?;
        let save_dir = save.to_string_lossy();
        insert_task_at_status(&db, "bt", &save_dir, "A.mkv", 3).await;
        sqlx::query("UPDATE tasks SET url = 'torrent-file://local' WHERE id = 'bt'")
            .execute(db.pool())
            .await?;
        let mut manager = super::bt_test_manager(db.clone(), work.path(), Default::default());
        manager.load_and_send_all_tasks().await;
        let row = db.load_task_by_id("bt").await?.ok_or("task row")?;
        // 没有边车的旧任务可能还没搬完，照旧救出。
        assert_eq!(row.file_name == "A.mkv", finished);
        assert_eq!(save.join("B.mkv").exists(), !finished);
        manager.shutdown().await;
    }
    Ok(())
}

/// 已完成任务的暂存目录只有逐字节核对过都已落位才删：旧版本先记完成再搬文件，剩下的可能是
/// 唯一一份。
#[cfg(feature = "bt")]
#[tokio::test]
async fn startup_cleanup_never_drops_the_only_copy() -> TestResult {
    use crate::download_manager::startup_cleanup::{StageGate, remove_stale_stage_dirs};

    // (成品名, 已落位, 暂存里剩下的, 保存目录里对应的内容, 暂存目录可删)
    for (name, landed, left, present, removable) in [
        ("Pack", "Pack/a.bin", "a.bin", None, true),
        ("a.bin", "a.bin", "a.bin", None, true),
        ("Top", "Top/a.bin", "Top/b.bin", None, false),
        ("x.r00", "x.r00", "x.r01", Some(&b"other!"[..]), false),
        ("movie.mkv", "movie.mkv", ".cover.jpg", None, false),
        ("A.mkv", "A.mkv", "B.mkv", None, false),
    ] {
        let root = tempfile::tempdir()?;
        let db = Db::connect("sqlite::memory:").await?;
        let save = root.path();
        let save_dir = save.to_string_lossy().into_owned();
        let stage = save.join(format!("{}bt", crate::bt_downloader::BT_STAGE_PREFIX));
        insert_task_at_status(&db, "bt", &save_dir, name, 3).await;
        for (path, bytes) in [
            (save.join(landed), Some(&b"finish"[..])),
            (stage.join(left), Some(&b"finish"[..])),
            (stage.join(".pad/16"), Some(&b"\0\0"[..])),
            (
                stage.join(format!(
                    "{}-{}",
                    crate::naming::FLAT_STORAGE_ANCHOR,
                    uuid::Uuid::new_v4()
                )),
                Some(&[7; 16][..]),
            ),
            (save.join(left), present),
        ] {
            if let (Some(bytes), Some(parent)) = (bytes, path.parent()) {
                std::fs::create_dir_all(parent)?;
                std::fs::write(path, bytes)?;
            }
        }
        remove_stale_stage_dirs(db, StageGate::default(), [save_dir].into()).await;
        assert_eq!(stage.exists(), !removable, "{left}");
        assert_eq!(std::fs::read(save.join(landed))?, b"finish");
        if !removable {
            assert_eq!(std::fs::read(stage.join(left))?, b"finish");
        }
    }
    Ok(())
}

/// 搬移会带上暂存目录：清理正在删就等它删完，搬移开始后与停机后都不得再删。
#[cfg(feature = "bt")]
#[tokio::test]
async fn startup_cleanup_yields_to_moves_and_shutdown() -> TestResult {
    use crate::download_manager::BtMoveStart;
    use crate::download_manager::startup_cleanup::{StageGate, remove_stale_stage_dirs};

    let (work, port) = super::bt_test_dir("cleanup_yields");
    let db = Db::connect("sqlite::memory:").await?;
    let save_dir = work.to_string_lossy().into_owned();
    insert_task_at_status(&db, "bt", &save_dir, "a.bin", 3).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    let stage = work.join(format!("{}bt", crate::bt_downloader::BT_STAGE_PREFIX));
    std::fs::create_dir(&stage)?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let gate = manager.stage_gate.clone();
    let claim = gate.claim("bt").ok_or("claim")?;
    let to = work.join("moved").to_string_lossy().into_owned();
    assert!(matches!(
        manager.begin_bt_move("bt", &to).await?,
        BtMoveStart::Wait
    ));
    drop(claim);
    remove_stale_stage_dirs(db.clone(), gate, [save_dir.clone()].into()).await;
    assert!(stage.exists(), "reserved by the move");

    let gate = StageGate::default();
    gate.close();
    remove_stale_stage_dirs(db.clone(), gate, [save_dir.clone()].into()).await;
    assert!(stage.exists(), "the engine has stopped");

    let journal = crate::bt_move::journal_key("bt");
    db.set_config(&journal, "{}").await?;
    remove_stale_stage_dirs(db.clone(), StageGate::default(), [save_dir.clone()].into()).await;
    assert!(stage.exists(), "an unfinished move needs it");
    db.delete_config(&journal).await?;
    remove_stale_stage_dirs(db, StageGate::default(), [save_dir].into()).await;
    assert!(!stage.exists());
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 启动清理卡在慢盘上：只挡住它正在清理的任务，且那个任务仍能暂停。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_stuck_startup_cleanup_only_holds_its_own_task() -> TestResult {
    let (work, port) = super::bt_test_dir("stuck_cleanup");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 2).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    let gate = manager.stage_gate.clone();
    let claim = gate.claim("bt").ok_or("claim")?;
    tokio::time::timeout(Duration::from_secs(1), gate.released("other")).await?;

    manager.resume_task("bt").await;
    assert!(manager.runs.is_active("bt"));
    manager.pause_task("bt").await;
    let done = tokio::time::timeout(Duration::from_secs(5), manager.receipts.next()).await?;
    manager.on_task_done(done).await;
    assert_eq!(status_of(&db, "bt").await?, 2);
    drop(claim);
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 会话重建后优先任务接着下载，Boost 保留；重建期间 BT 被禁用则结束 Boost。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_session_rebuild_keeps_the_boost_while_its_target_resumes() -> TestResult {
    for disabled in [false, true] {
        let (work, port) = super::bt_test_dir("rebuild_boost");
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 2).await;
        sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
            .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
            .execute(db.pool())
            .await?;
        let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
        let _progress = manager.take_progress_rx();
        manager.resume_task("bt").await;
        assert!(manager.runs.is_active("bt"));
        manager.priority_task_id = Some("bt".to_owned());

        manager.invalidate_bt_session().await;
        assert_eq!(manager.priority_task_id.as_deref(), Some("bt"));
        let done = tokio::time::timeout(Duration::from_secs(10), manager.receipts.next()).await?;
        manager.on_task_done(done).await;
        assert_eq!(manager.priority_task_id.as_deref(), Some("bt"));
        if disabled {
            let mut config = super::bt_test_config(port);
            config.enabled = false;
            manager.set_bt_config(config);
        }
        super::settle_bt_rebuild(&mut manager).await;
        assert_eq!(manager.runs.is_active("bt"), !disabled);
        assert_eq!(manager.priority_task_id.is_none(), disabled);
        manager.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 重建期间普通链接解析成磁力：占位让给排队项，会话就绪后真正起跑，不能停在「准备中」。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_link_resolved_to_bt_during_a_rebuild_starts_afterwards() -> TestResult {
    let (work, port) = super::bt_test_dir("rebuild_resolved");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "resolved", &work.to_string_lossy(), "a.bin", 5).await;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    manager.ensure_bt_session().await?;
    occupy_slot(&mut manager, "resolved", 7, "", false);
    if let Some(run) = manager.runs.active_mut("resolved") {
        run.handle = None;
    }
    manager.invalidate_bt_session().await;

    let row = db
        .load_task_by_id("resolved")
        .await?
        .ok_or("task row missing")?;
    let mut queued = crate::download_manager::QueuedTask::for_resume(row);
    queued.url = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_owned();
    queued.is_resume = false;
    #[cfg(feature = "plugins")]
    {
        queued.resolved = true;
    }
    manager.do_start_task(queued).await;
    manager.drain_queue().await;
    assert_eq!(status_of(&db, "resolved").await?, 0);
    assert_eq!(manager.queue.pending.len(), 1);

    super::settle_bt_rebuild(&mut manager).await;
    assert!(
        manager
            .runs
            .active("resolved")
            .is_some_and(|run| run.is_bt && run.handle.is_some())
    );
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 重建期间搬移排队中的下载：等重建结束再搬，不报「尚未开始」，搬完继续下载。
#[cfg(feature = "bt")]
#[tokio::test]
async fn moving_a_queued_download_waits_for_the_session_rebuild() -> TestResult {
    use crate::download_manager::BtMoveStart;

    let (work, port) = super::bt_test_dir("rebuild_move");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 2).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    manager.ensure_bt_session().await?;
    manager.invalidate_bt_session().await;
    manager.resume_task("bt").await;
    assert_eq!(status_of(&db, "bt").await?, 0);

    let target = work.join("moved");
    let target_dir = target.to_string_lossy().into_owned();
    assert!(matches!(
        manager.begin_bt_move("bt", &target_dir).await?,
        BtMoveStart::Wait
    ));
    super::settle_bt_rebuild(&mut manager).await;
    assert!(!manager.runs.is_active("bt"), "搬移前不得启动");
    let BtMoveStart::Started(job) = manager.begin_bt_move("bt", &target_dir).await? else {
        return Err("the move must start after the rebuild".into());
    };
    let outcome = job.await;
    // 搬移期间点了「全部开始」：提前开始，定时随之用掉。
    let mut scheduled = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    scheduled.properties.scheduled_at = crate::auth::now_unix() + 3600;
    sqlx::query("UPDATE tasks SET edit_properties = $1 WHERE id = 'bt'")
        .bind(serde_json::to_string(&scheduled.properties)?)
        .execute(db.pool())
        .await?;
    manager
        .scheduled_tasks
        .insert("bt".to_owned(), scheduled.properties.scheduled_at);
    manager.batch_resume(&["bt".to_owned()]).await;
    manager.finish_bt_move(outcome).await?;
    assert!(manager.runs.is_active("bt"));
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!(row.properties.scheduled_at, 0);
    assert_eq!(std::path::Path::new(&row.save_dir), target);
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 搬移下载中的优先任务：队列不误报清空，Boost 不结束；新位置没能落库时 Boost 不得一直等它。
#[cfg(feature = "bt")]
#[tokio::test]
async fn moving_the_priority_download_keeps_boost_until_it_fails() -> TestResult {
    use crate::download_manager::{BtMoveStart, TaskDone};
    use crate::downloader::outcome::WorkerOutcome;

    let (work, _) = super::bt_test_dir("boost_move");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 1).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    let sink = std::sync::Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 4, sink.clone());
    let _progress = manager.take_progress_rx();
    occupy_slot(&mut manager, "bt", 5, "", true);
    if let Some(run) = manager.runs.active_mut("bt") {
        run.handle = Some(tokio::spawn(async {}));
    }
    manager.sync_queue_occupancy();
    manager.priority_task_id = Some("bt".to_owned());

    let target = work.join("moved").to_string_lossy().into_owned();
    assert!(matches!(
        manager.begin_bt_move("bt", &target).await?,
        BtMoveStart::Wait
    ));
    manager
        .on_task_done(TaskDone::finished(
            "bt".to_owned(),
            5,
            WorkerOutcome::Cancelled,
        ))
        .await;
    assert_eq!(manager.priority_task_id.as_deref(), Some("bt"));
    assert!(
        collected_notices(&sink)
            .iter()
            .all(|notice| notice.event != "queue.drained")
    );

    let BtMoveStart::Started(job) = manager.begin_bt_move("bt", &target).await? else {
        return Err("the move must start once the worker is gone".into());
    };
    let outcome = job.await;
    sqlx::query("CREATE TRIGGER reject_move BEFORE UPDATE OF save_dir ON tasks BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(db.pool())
        .await?;
    assert!(manager.finish_bt_move(outcome).await.is_err());
    assert!(manager.edit_resumes.is_empty());
    assert!(manager.priority_task_id.is_none());

    // 搬移途中用户暂停优先任务：Boost 立即结束，不等搬完。
    let _moving = manager.bt_moves.begin("bt").ok_or("move guard")?;
    manager
        .edit_resumes
        .insert("bt".to_owned(), Some(String::new()));
    manager.priority_task_id = Some("bt".to_owned());
    manager.pause_task("bt").await;
    assert!(manager.priority_task_id.is_none());
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 改属性期间批量暂停做种：改完不接回；随后又恢复的则接回。
#[cfg(feature = "bt")]
#[tokio::test]
async fn pausing_a_seeder_under_edit_is_honoured() -> TestResult {
    use crate::download_manager::bt_rebuild::wants_seeding;

    for resumed in [false, true] {
        let (work, port) = super::bt_test_dir("edit_pause");
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 3).await;
        db.set_task_seeding_active("bt", 0).await?;
        let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
        let _progress = manager.take_progress_rx();
        let _edit = manager.edit_jobs.begin("bt").ok_or("edit guard")?;
        manager.batch_pause(&["bt".to_owned()]).await;
        if resumed {
            manager.resume_task("bt").await;
        }
        let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
        assert_eq!(wants_seeding(&row), resumed);
        manager.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 改属性期间请求做种的已完成任务不是下载：Boost 让位与停止队列都不得停掉它。
#[cfg(feature = "bt")]
#[tokio::test]
async fn boost_and_stop_queue_leave_a_seeder_under_edit_alone() -> TestResult {
    use crate::download_manager::bt_rebuild::wants_seeding;
    use crate::model::LATER_QUEUE_ID;

    for boost in [false, true] {
        let (work, port) = super::bt_test_dir("edit_boost");
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        let save_dir = work.to_string_lossy().into_owned();
        insert_task_at_status(&db, "bt", &save_dir, "a.bin", 3).await;
        insert_task_at_status(&db, "other", &save_dir, "b.bin", 2).await;
        db.set_task_seeding_active("bt", 0).await?;
        sqlx::query("UPDATE tasks SET queue_id = $1 WHERE id = 'bt'")
            .bind(LATER_QUEUE_ID)
            .execute(db.pool())
            .await?;
        sqlx::query("UPDATE tasks SET url = 'http://127.0.0.1:9/b.bin' WHERE id = 'other'")
            .execute(db.pool())
            .await?;
        let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
        let _progress = manager.take_progress_rx();
        manager.load_queues().await;
        let _edit = manager.edit_jobs.begin("bt").ok_or("edit guard")?;
        manager.batch_pause(&["bt".to_owned()]).await;
        manager.resume_task("bt").await;
        assert!(manager.edit_resumes.contains_key("bt"));
        if boost {
            manager.set_priority_task("other".to_owned()).await?;
        } else {
            manager.stop_queue(LATER_QUEUE_ID.to_owned()).await;
        }
        let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
        assert!(wants_seeding(&row), "boost={boost}");
        manager.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 排队任务改属性期间开启 Boost：移出队列让位，改完不与优先任务并行；Boost 结束后恢复。
#[tokio::test]
async fn boost_yields_a_queued_task_under_edit() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    for (id, status) in [("boosted", 1), ("queued", 0)] {
        insert_task_at_status(&db, id, "/tmp", "a.bin", status).await;
    }
    let mut manager = sched_manager(&db, 4);
    let _progress = manager.take_progress_rx();
    occupy_slot(&mut manager, "boosted", 1, "", false);
    let row = db.load_task_by_id("queued").await?.ok_or("task row")?;
    manager.queue_resume(row).await;
    let _edit = manager.edit_jobs.begin("queued").ok_or("edit guard")?;

    manager.set_priority_task("boosted".to_owned()).await?;
    assert!(manager.queue.pending.is_empty());
    assert_eq!(status_of(&db, "queued").await?, 2);

    manager.set_priority_task(String::new()).await?;
    assert!(manager.edit_resumes.contains_key("queued"));
    manager.shutdown().await;
    Ok(())
}

/// 等待自动重试的任务也要给优先任务让位，否则到点自行起跑抢带宽。
#[tokio::test]
async fn boost_yields_a_task_waiting_for_its_retry() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    for (id, status) in [("boosted", 1), ("failed", 4)] {
        insert_task_at_status(&db, id, "/tmp", "a.bin", status).await;
    }
    let mut manager = sched_manager(&db, 4);
    let _progress = manager.take_progress_rx();
    occupy_slot(&mut manager, "boosted", 1, "", false);
    let wait = std::time::Duration::from_secs(300);
    manager.retry.schedule("failed", String::new(), wait);

    manager.set_priority_task("boosted".to_owned()).await?;
    assert!(!manager.retry.is_scheduled("failed"));
    assert_eq!(status_of(&db, "failed").await?, 2);
    assert!(manager.auto_paused_ids.iter().any(|id| id == "failed"));
    manager.shutdown().await;
    Ok(())
}

/// 等待自动重试时退出：重试排程只在内存里，写回等待才能在下次启动继续；已放弃的失败不动。
#[tokio::test]
async fn shutdown_requeues_tasks_waiting_for_their_retry() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    for id in ["waiting", "given-up"] {
        insert_task_at_status(&db, id, "/tmp", "a.bin", 4).await;
    }
    let mut manager = sched_manager(&db, 4);
    let wait = std::time::Duration::from_secs(300);
    manager.retry.schedule("waiting", String::new(), wait);
    manager.shutdown().await;
    assert_eq!(status_of(&db, "waiting").await?, 0);
    assert_eq!(status_of(&db, "given-up").await?, 4);
    Ok(())
}

/// 成品已落名、长收尾期间被强杀：恢复时接着收尾，不重下，也不多出「(1)」。
#[tokio::test]
async fn a_landed_product_is_finished_without_downloading_it_again() -> TestResult {
    let dir = tempfile::tempdir()?;
    let save_dir = dir.path().to_string_lossy();
    std::fs::write(dir.path().join("a.bin"), b"finished")?;
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "a", &save_dir, "a.bin", 2).await;
    // 任何下载请求都会失败。
    sqlx::query("UPDATE tasks SET url = 'http://127.0.0.1:1/a.bin' WHERE id = 'a'")
        .execute(db.pool())
        .await?;
    let record =
        serde_json::json!({ "dir": save_dir, "name": "a.bin", "size": 8, "row_name": "a.bin" });
    db.set_config("landed_output_a", &record.to_string())
        .await?;
    let mut manager = sched_manager(&db, 1);
    let _progress = manager.take_progress_rx();

    manager.resume_task("a").await;
    let receipt = tokio::time::timeout(Duration::from_secs(10), manager.receipts.next()).await?;
    manager.on_task_done(receipt).await;
    let task = db.load_task_by_id("a").await?.ok_or("task row")?;
    assert_eq!((task.status, task.file_name.as_str()), (3, "a.bin"));
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
    assert_eq!(db.get_config("landed_output_a").await?, None);
    manager.shutdown().await;
    Ok(())
}

/// 改目录期间换队列不能假装成功。
#[tokio::test]
async fn moving_a_task_under_edit_to_another_queue_is_refused() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "a", "/tmp", "a.bin", 2).await;
    let mut manager = sched_manager(&db, 4);
    let _edit = manager.edit_jobs.begin("a").ok_or("edit guard")?;
    let moved = manager
        .move_task_to_queue("a".to_owned(), crate::model::LATER_QUEUE_ID.to_owned())
        .await;
    assert_eq!(moved, Err("edit-busy".to_owned()));
    Ok(())
}

/// 会话重建期间恢复搬移未完成的任务：不排队，状态与失败原因保持不变。
#[cfg(feature = "bt")]
#[tokio::test]
async fn resuming_an_unfinished_move_during_rebuild_keeps_its_error() -> TestResult {
    let (work, port) = super::bt_test_dir("rebuild_pending_move");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 4).await;
    sqlx::query("UPDATE tasks SET url = $1, error_message = 'data split' WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    db.set_config(&crate::bt_move::journal_key("bt"), "{}")
        .await?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    manager.ensure_bt_session().await?;
    manager.invalidate_bt_session().await;
    manager.resume_task("bt").await;
    super::settle_bt_rebuild(&mut manager).await;
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!((row.status, row.error_message.as_str()), (4, "data split"));
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 改属性期间请求做种、收尾前 BT 被禁用：落成会话已释放，不停在排队。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_seeder_left_out_of_a_disabled_session_is_stopped() -> TestResult {
    use crate::bt_seeding::SeedingStopReason;

    let (work, port) = super::bt_test_dir("disabled_orphan");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 3).await;
    db.set_task_seeding_queued("bt").await?;
    let mut config = super::bt_test_config(port);
    config.enabled = false;
    let mut manager = super::bt_test_manager(db.clone(), &work, config);
    let _progress = manager.take_progress_rx();
    manager.remount_orphan_seeder("bt").await;
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!(
        row.seeding_status,
        SeedingStopReason::SessionReleased.as_i32()
    );

    // 重启时 BT 仍被禁用：同样不停在排队。
    db.set_task_seeding_queued("bt").await?;
    let stale = manager.reset_stale_seeding().await;
    assert_eq!(stale.len(), 1);
    assert!(manager.auto_reseed_on_start(stale).await.is_empty());
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!(
        row.seeding_status,
        SeedingStopReason::SessionReleased.as_i32()
    );
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 启动时续完上次失败的搬移：因失败停下的做种接回，用户自己停止的不接回。
#[cfg(feature = "bt")]
#[tokio::test]
async fn finishing_a_failed_move_at_startup_restores_seeding() -> TestResult {
    use crate::bt_move::{MoveJournal, journal_key};
    use crate::bt_seeding::SeedingStopReason;
    use crate::download_manager::bt_rebuild::wants_seeding;

    for user_stopped in [false, true] {
        let (work, port) = super::bt_test_dir("startup_move_seed");
        let (from, to) = (work.join("from"), work.join("to"));
        std::fs::create_dir_all(&from)?;
        std::fs::create_dir_all(&to)?;
        std::fs::write(from.join("a.bin"), b"product")?;
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "bt", &from.to_string_lossy(), "a.bin", 3).await;
        let stopped = SeedingStopReason::UserStopped;
        let message = if user_stopped {
            stopped.message()
        } else {
            "moving the data did not finish"
        };
        db.update_task_seeding_status("bt", stopped.as_i32(), message)
            .await?;
        let journal = MoveJournal {
            from: from.to_string_lossy().into_owned(),
            to: to.to_string_lossy().into_owned(),
            names: vec!["a.bin".to_owned()],
            reseed: true,
            track_flat: Some(false),
        };
        db.set_config(&journal_key("bt"), &journal.encode()).await?;
        let manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
        manager.recover_bt_moves().await;
        assert!(to.join("a.bin").exists());
        let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
        assert_eq!(std::path::Path::new(&row.save_dir), to);
        assert_eq!(wants_seeding(&row), !user_stopped);
        drop(manager);
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 启动续搬太久时转到后台：引擎先就绪，任务算搬移中，搬完落库新位置并接回做种。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_long_startup_move_finishes_in_the_background() -> TestResult {
    use crate::bt_move::{MoveJournal, journal_key};
    use crate::download_manager::bt_rebuild::wants_seeding;

    let (work, port) = super::bt_test_dir("startup_move_background");
    let (from, to) = (work.join("from"), work.join("to"));
    std::fs::create_dir_all(&from)?;
    std::fs::create_dir_all(&to)?;
    std::fs::write(from.join("a.bin"), b"product")?;
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &from.to_string_lossy(), "a.bin", 3).await;
    db.set_task_seeding_active("bt", 0).await?;
    let journal = MoveJournal {
        from: from.to_string_lossy().into_owned(),
        to: to.to_string_lossy().into_owned(),
        names: vec!["a.bin".to_owned()],
        reseed: true,
        track_flat: Some(false),
    };
    db.set_config(&journal_key("bt"), &journal.encode()).await?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    let mut moves = manager.take_startup_move_rx().ok_or("move receiver")?;

    // 挡住搬移，模拟搬不完的大文件。
    let publication = db.lock_bt_publication().await?;
    manager.recover_bt_moves_within(Duration::ZERO).await;
    assert!(manager.bt_move_running("bt"));
    let stale = manager.reset_stale_seeding().await;
    assert!(manager.auto_reseed_on_start(stale).await.is_empty());
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert!(wants_seeding(&row));
    assert_eq!(std::path::Path::new(&row.save_dir), from);

    drop(publication);
    let outcome = tokio::time::timeout(Duration::from_secs(10), moves.recv())
        .await?
        .ok_or("move outcome")?;
    manager.finish_startup_move(outcome).await;
    assert!(!manager.bt_move_running("bt"));
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!(std::path::Path::new(&row.save_dir), to);
    assert!(db.get_config(&journal_key("bt")).await?.is_none());
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 启动时等着数据收拾完的任务被用户暂停：之后重启不得自动恢复。
#[tokio::test]
async fn pausing_a_task_waiting_at_startup_survives_a_restart() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    for id in ["paused", "waiting"] {
        insert_task_at_status(&db, id, "/tmp", id, 2).await;
        manager.hold_resume(id, String::new()).await;
    }
    manager.pause_task("paused").await;
    drop(manager);
    assert_eq!(db.reset_incomplete_tasks_to_paused().await?, ["waiting"]);
    Ok(())
}

/// 停机打断的搬移不算失败：任务状态不变，日志留给下次启动。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_move_stopped_by_shutdown_is_kept_for_the_next_start() -> TestResult {
    use crate::download_manager::BtMoveStart;

    let (work, port) = super::bt_test_dir("shutdown_move");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 3).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    db.set_task_seeding_active("bt", 0).await?;
    std::fs::write(work.join("a.bin"), b"product")?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    let target = work.join("moved").to_string_lossy().into_owned();
    let BtMoveStart::Started(job) = manager.begin_bt_move("bt", &target).await? else {
        return Err("an idle task must move at once".into());
    };
    manager.shutdown().await;
    assert!(manager.finish_bt_move(job.await).await.is_err());
    assert!(work.join("a.bin").exists());
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!(
        (row.status, row.seeding_status),
        (3, crate::model::SEEDING_STATUS_QUEUED)
    );
    let key = crate::bt_move::journal_key("bt");
    assert!(db.get_config(&key).await?.is_some());
    drop(manager);
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 搬移期间点的继续要落库：此时被强杀，下次启动仍会恢复；又暂停则撤下。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_resume_held_by_a_move_survives_a_kill() -> TestResult {
    for paused_again in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = sched_manager(&db, 1);
        insert_task_at_status(&db, "bt", "/tmp", "a.bin", 2).await;
        let _moving = manager.bt_moves.begin("bt").ok_or("move guard")?;
        manager.resume_task("bt").await;
        if paused_again {
            manager.pause_task("bt").await;
        }
        drop(manager);
        let expected: &[&str] = if paused_again { &[] } else { &["bt"] };
        assert_eq!(db.reset_incomplete_tasks_to_paused().await?, expected);
    }
    Ok(())
}

/// 重建连接要等旧 writer 退出，恢复请求须落库：此时被强杀，下次启动仍会恢复；
/// 其间或重新起跑后被用户暂停的，不得再自动恢复。
#[tokio::test]
async fn a_reconnect_survives_a_kill_until_the_user_pauses() -> TestResult {
    for (restarted, pause) in [
        (false, None),
        (false, Some(false)),
        (false, Some(true)),
        (true, Some(false)),
        (true, Some(true)),
    ] {
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "task", "/tmp", "a.bin", 1).await;
        let mut manager = sched_manager(&db, 1);
        occupy_slot(&mut manager, "task", 1, "", false);
        manager.pause_task_for_reconnect("task").await;
        if restarted {
            manager
                .on_task_done(TaskDone::finished(
                    "task".into(),
                    1,
                    WorkerOutcome::Cancelled,
                ))
                .await;
            assert!(manager.runs.is_active("task"));
        }
        match pause {
            Some(true) => manager.batch_pause(&["task".to_owned()]).await,
            Some(false) => manager.pause_task("task").await,
            None => {}
        }
        drop(manager);
        assert_eq!(status_of(&db, "task").await?, 2);
        let expected: &[&str] = if pause.is_some() { &[] } else { &["task"] };
        assert_eq!(db.reset_incomplete_tasks_to_paused().await?, expected);
    }
    Ok(())
}

/// 重建连接期间删除任务却没删成：任务停在暂停，重启不得把它拉起来。
#[tokio::test]
async fn a_failed_delete_is_not_resumed_on_restart() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "task", "/tmp", "a.bin", 1).await;
    let mut manager = sched_manager(&db, 1);
    occupy_slot(&mut manager, "task", 1, "", false);
    manager.pause_task_for_reconnect("task").await;
    let ids = ["task".to_owned()];
    manager
        .stop_batch_downloads(&ids, tokio::time::Instant::now())
        .await;
    drop(manager);
    assert!(db.reset_incomplete_tasks_to_paused().await?.is_empty());
    Ok(())
}

/// 放弃搬移时旧下载还在退出：恢复请求转挂到结束回执，被强杀后仍会恢复。
#[cfg(feature = "bt")]
#[tokio::test]
async fn abandoning_a_move_keeps_a_pending_resume_listed() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", "/tmp", "a.bin", 1).await;
    let mut manager = sched_manager(&db, 1);
    occupy_slot(&mut manager, "bt", 1, "", true);
    manager.pause_task_for_reconnect("bt").await;
    manager.hold_resume("bt", String::new()).await;
    manager.abandon_bt_move("bt").await;
    assert!(manager.runs.is_resuming("bt"));
    drop(manager);
    assert_eq!(db.reset_incomplete_tasks_to_paused().await?, ["bt"]);
    Ok(())
}

/// 搬移只完成一半（目标盘未挂载）：重新校验会在旧目录重建空白文件，续搬时盖掉已搬走的数据。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_half_moved_task_refuses_recheck_and_rename() -> TestResult {
    use crate::bt_task_files::BtTaskOpError;

    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", "/tmp", "a.bin", 4).await;
    sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
        .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        .execute(db.pool())
        .await?;
    db.set_config(&crate::bt_move::journal_key("bt"), "{}")
        .await?;
    let mut manager = sched_manager(&db, 1);
    for result in [
        manager.recheck_bt_task("bt").await,
        manager.rename_bt_file("bt", 0, "b.bin").await,
    ] {
        assert!(
            matches!(&result, Err(BtTaskOpError::StateConflict(why)) if why.contains("moved")),
            "{result:?}"
        );
    }
    // 已完成的任务同样如此：完整性校验会把已搬走的文件报成缺失。
    db.update_task_status("bt", 3, "").await?;
    assert!(matches!(
        manager.bt_integrity_check_future("bt").await.err(),
        Some(crate::bt_verify::BtIntegrityError::Busy)
    ));
    Ok(())
}

/// 启动续搬失败的做种任务：保持排队，不从旧目录挂载。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_seeder_with_an_unfinished_move_is_not_remounted() -> TestResult {
    let (work, port) = super::bt_test_dir("pending_move_seed");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 3).await;
    db.set_task_seeding_active("bt", 0).await?;
    db.set_config(&crate::bt_move::journal_key("bt"), "{}")
        .await?;
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    let stale = vec![db.load_task_by_id("bt").await?.ok_or("task row missing")?];
    assert!(manager.auto_reseed_on_start(stale).await.is_empty());
    let bt = manager.bt_session.clone().ok_or("BT session")?;
    assert!(!bt.is_reseeding("bt"));
    drop(bt);
    let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
    assert_eq!(row.seeding_status, crate::model::SEEDING_STATUS_QUEUED);
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 搬移期间的暂停与恢复：以最后一次为准，搬完不得按搬移前的状态接回。
#[cfg(feature = "bt")]
#[tokio::test]
async fn pausing_during_a_bt_move_is_honoured() -> TestResult {
    use crate::bt_seeding::SeedingStopReason;
    use crate::download_manager::BtMoveStart;
    use crate::download_manager::bt_rebuild::wants_seeding;

    for (status, resumed) in [(4, false), (3, false), (3, true)] {
        let (work, port) = super::bt_test_dir("move_pause");
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", status).await;
        sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
            .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
            .execute(db.pool())
            .await?;
        if status == 3 {
            db.set_task_seeding_active("bt", 0).await?;
        }
        std::fs::write(work.join("a.bin"), b"product")?;
        let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
        let _progress = manager.take_progress_rx();
        let target = work.join("moved").to_string_lossy().into_owned();
        let BtMoveStart::Started(job) = manager.begin_bt_move("bt", &target).await? else {
            return Err("an idle task must move at once".into());
        };
        manager.pause_task("bt").await;
        if resumed {
            manager.batch_resume(&["bt".to_owned()]).await;
            let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
            assert!(wants_seeding(&row));
        } else {
            let outcome = job.await;
            manager.finish_bt_move(outcome).await?;
            let row = db.load_task_by_id("bt").await?.ok_or("task row missing")?;
            if status == 3 {
                assert_eq!(row.seeding_status, SeedingStopReason::UserStopped.as_i32());
            } else {
                assert_eq!(row.status, 2);
            }
            assert!(!manager.runs.is_active("bt"));
        }
        manager.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 重建期间恢复 BT 任务：留在队列，不因会话未就绪而失败；用户随后暂停就不再启动。
#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_resume_waits_for_the_session_rebuild() -> TestResult {
    let (work, port) = super::bt_test_dir("rebuild_parks_resume");
    let db = Db::connect("sqlite::memory:").await?;
    for id in ["kept", "paused"] {
        insert_task_at_status(&db, id, &work.to_string_lossy(), "a.bin", 2).await;
        sqlx::query("UPDATE tasks SET url = $1 WHERE id = $2")
            .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
            .bind(id)
            .execute(db.pool())
            .await?;
    }
    let mut manager = super::bt_test_manager(db.clone(), &work, super::bt_test_config(port));
    let _progress = manager.take_progress_rx();
    manager.ensure_bt_session().await?;
    manager.invalidate_bt_session().await;

    manager.resume_task("kept").await;
    manager.resume_task("paused").await;
    assert_eq!(status_of(&db, "kept").await?, 0);
    assert_eq!(manager.runs.active_len(), 0);
    manager.pause_task("paused").await;

    super::settle_bt_rebuild(&mut manager).await;
    assert!(manager.runs.is_active("kept"));
    assert!(!manager.runs.is_active("paused"));
    assert_eq!(status_of(&db, "paused").await?, 2);
    manager.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 浏览器已落盘、即将归档到另一个目录的任务。
async fn hosted_download(
    manager: &mut DownloadManager,
    work: &std::path::Path,
) -> Result<(String, std::path::PathBuf, std::path::PathBuf), Box<dyn std::error::Error>> {
    let target = work.join("target");
    std::fs::create_dir_all(&target)?;
    let source = work.join("a.bin");
    std::fs::write(&source, b"payload")?;
    let task_id = manager
        .start_browser_download(super::super::BrowserDownloadStartSpec {
            url: "blob:https://example.com/1".to_owned(),
            file_name: "a.bin".to_owned(),
            save_dir: target.to_string_lossy().into_owned(),
            queue_id: String::new(),
            referrer: String::new(),
            total_bytes: 7,
            request_method: String::new(),
            category_route: None,
        })
        .await?;
    Ok((task_id, source, target.join("a.bin")))
}

/// 失败的浏览器下载没有写过文件：同名的别人的成品仍归原任务，能随它一起删掉。
#[tokio::test]
async fn a_failed_browser_download_does_not_claim_a_same_name_file() -> TestResult {
    let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    let (hosted, _, product) = hosted_download(&mut manager, &work).await?;
    std::fs::write(&product, b"finished")?;
    let target = work.join("target");
    insert_task_at_status(&db, "done", &target.to_string_lossy(), "a.bin", 3).await;
    assert!(
        manager
            .report_browser_download_progress(&hosted, 3, 7, None)
            .await
    );
    manager
        .fail_browser_download(&hosted, "interrupted", false)
        .await?;
    let failed = db.load_task_by_id(&hosted).await?.ok_or("task row")?;
    assert_eq!((failed.status, failed.downloaded_bytes), (4, 3));

    manager.delete_task("done", true).await?;
    assert!(!product.exists());
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 归档已落位、结果还没交回时删除任务和文件：成品必须一起删掉，归属当时没写进库也一样。
#[tokio::test]
async fn deleting_files_right_after_the_archive_removes_the_product() -> TestResult {
    for (batch, owned) in [(false, true), (true, true), (false, false), (true, false)] {
        let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = sched_manager(&db, 1);
        let (task_id, source, product) = hosted_download(&mut manager, &work).await?;
        let outcome = manager
            .begin_browser_archive(&task_id, &source, None)
            .await?
            .run()
            .await;
        assert!(product.exists());
        db.set_browser_output_placed(&task_id, owned).await?;
        if batch {
            let deleted = manager
                .delete_tasks_batch(std::slice::from_ref(&task_id), true)
                .await?;
            assert_eq!(deleted.deleted, 1);
        } else {
            manager.delete_task(&task_id, true).await?;
        }
        assert!(!product.exists(), "batch={batch} owned={owned}");
        assert!(manager.finish_browser_archive(outcome).await.is_err());
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 删除与归档交错：不论谁先拿到发布锁，记录删掉后都不能留下无主成品。
#[tokio::test]
async fn deleting_files_while_archiving_leaves_no_orphan() -> TestResult {
    for round in 0..24 {
        let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = sched_manager(&db, 1);
        let (task_id, source, product) = hosted_download(&mut manager, &work).await?;
        let job = manager
            .begin_browser_archive(&task_id, &source, None)
            .await?;
        let archive = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_micros(150 * (round / 2))).await;
            job.run().await
        });
        if round % 2 == 0 {
            if let Err(error) = manager.delete_task(&task_id, true).await {
                tracing::debug!(?error, "deletion refused while the archive publishes");
            }
        } else {
            let batch = manager
                .delete_tasks_batch(std::slice::from_ref(&task_id), true)
                .await?;
            let removed = db.load_task_by_id(&task_id).await?.is_none();
            assert_eq!(batch.deleted == 1, removed, "round {round}");
        }
        let outcome = archive.await?;
        if db.load_task_by_id(&task_id).await?.is_none() {
            assert!(!product.exists(), "round {round}");
            assert!(manager.finish_browser_archive(outcome).await.is_err());
        } else {
            assert_eq!(manager.finish_browser_archive(outcome).await?.status, 3);
            assert!(product.exists(), "round {round}");
        }
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 已完成任务的文件被外部删掉后，归档把成品落在同一路径、还没登记归属：改名与改目录要等它
/// 放锁再核对，不能带走别人的成品。
#[tokio::test]
async fn renaming_and_relocating_never_take_a_file_being_archived() -> TestResult {
    use crate::download_manager::task_properties::TaskEditStep;

    for (relocate, slash) in [(false, ""), (true, ""), (true, "/")] {
        let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = sched_manager(&db, 1);
        let (hosted, source, product) = hosted_download(&mut manager, &work).await?;
        let target = format!("{}{slash}", work.join("target").to_string_lossy());
        insert_task_at_status(&db, "done", &target, "a.bin", 3).await;
        sqlx::query("UPDATE tasks SET save_dir = $1")
            .bind(&target)
            .execute(db.pool())
            .await?;

        let publication = db.lock_reuse_publication().await;
        std::fs::rename(&source, &product)?;
        let archive = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let owned = db.set_browser_output_placed(&hosted, true).await;
            drop(publication);
            owned
        };
        let refused = if relocate {
            let edit = crate::task_edit::EditTask {
                task_id: "done".to_owned(),
                expected_revision: crate::task_edit::snapshot(&db, "done").await?.revision,
                save_dir: Some(work.join("moved").to_string_lossy().into_owned()),
                ..Default::default()
            };
            let TaskEditStep::Started(job) = manager.begin_task_edit(edit).await? else {
                return Err("the relocation must run".into());
            };
            let (outcome, owned) = tokio::join!(job, archive);
            owned?;
            manager.finish_task_edit(outcome).await
        } else {
            let (renamed, owned) = tokio::join!(manager.rename_task("done", "b.bin"), archive);
            owned?;
            renamed
        };
        assert_eq!(
            refused,
            Err("shared-source-file".to_owned()),
            "{relocate} {slash}"
        );
        assert_eq!(std::fs::read(&product)?, b"payload");
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 同一链接又建了还没起跑的任务：它的名字只是候选，不妨碍已完成任务改目录。
#[tokio::test]
async fn a_queued_duplicate_does_not_block_relocating_a_finished_file() -> TestResult {
    relocate_finished_file(false).await
}

/// 停机要叫停改目录的复制：进程租约放开后，接替的进程会按日志处理同一批文件。
#[tokio::test]
async fn shutdown_cancels_a_running_relocation() -> TestResult {
    relocate_finished_file(true).await
}

async fn relocate_finished_file(shutdown: bool) -> TestResult {
    use crate::download_manager::task_properties::TaskEditStep;

    let work = tempfile::tempdir()?;
    let dir = work.path().to_string_lossy().into_owned();
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    std::fs::write(work.path().join("a.bin"), b"finished")?;
    insert_task_at_status(&db, "done", &dir, "a.bin", 3).await;
    insert_task_at_status(&db, "queued", &dir, "a.bin", 0).await;
    let moved = work.path().join("moved");
    let edit = crate::task_edit::EditTask {
        task_id: "done".to_owned(),
        expected_revision: crate::task_edit::snapshot(&db, "done").await?.revision,
        save_dir: Some(moved.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let TaskEditStep::Started(job) = manager.begin_task_edit(edit).await? else {
        return Err("the relocation must run".into());
    };
    if shutdown {
        manager.shutdown().await;
        job.await;
        assert!(!moved.join("a.bin").exists());
        assert_eq!(std::fs::read(work.path().join("a.bin"))?, b"finished");
        let row = db.load_task_by_id("done").await?.ok_or("task row")?;
        assert_eq!(row.save_dir, dir);
        return Ok(());
    }
    let outcome = job.await;
    manager.finish_task_edit(outcome).await?;
    assert_eq!(std::fs::read(moved.join("a.bin"))?, b"finished");
    assert!(!work.path().join("a.bin").exists());
    Ok(())
}

/// 并发已满时恢复浏览器代管的任务：不排队，否则归档完成后会被改成失败。
#[tokio::test]
async fn resuming_a_hosted_download_does_not_queue_it() -> TestResult {
    for batch in [false, true] {
        let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = sched_manager(&db, 1);
        occupy_slot(&mut manager, "busy", 7, "", false);
        let (hosted, source, _) = hosted_download(&mut manager, &work).await?;
        if batch {
            manager.batch_resume(std::slice::from_ref(&hosted)).await;
        } else {
            manager.resume_task(&hosted).await;
        }
        assert!(manager.queue.pending.is_empty(), "batch={batch}");
        let outcome = manager
            .begin_browser_archive(&hosted, &source, None)
            .await?
            .run()
            .await;
        assert_eq!(manager.finish_browser_archive(outcome).await?.status, 3);
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 停机等不到归档结果：已落位的记为完成，没落位的把浏览器文件留在原处。
#[tokio::test]
async fn shutdown_settles_archives_that_did_not_report_back() -> TestResult {
    for published in [true, false] {
        let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = sched_manager(&db, 1);
        let (task_id, source, product) = hosted_download(&mut manager, &work).await?;
        let mut job = Some(
            manager
                .begin_browser_archive(&task_id, &source, None)
                .await?,
        );
        if published && let Some(job) = job.take() {
            drop(job.run().await);
        }
        manager
            .abandon_browser_archives(std::time::Duration::from_secs(5))
            .await;
        assert!(!manager.is_archiving());
        if let Some(job) = job.take() {
            drop(job.run().await);
        }
        assert_eq!(product.exists(), published);
        assert_eq!(source.exists(), !published);
        let task = db.load_task_by_id(&task_id).await?.ok_or("task row")?;
        assert_eq!(task.status == 3, published);
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 目标盘没有响应、发布锁一直不放：停机不能跟着等。
#[tokio::test]
async fn abandoning_archives_does_not_wait_for_a_stuck_publication() -> TestResult {
    let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    let (task_id, source, _) = hosted_download(&mut manager, &work).await?;
    let _job = manager
        .begin_browser_archive(&task_id, &source, None)
        .await?;
    let stuck = db.lock_reuse_publication().await;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.abandon_browser_archives(std::time::Duration::from_millis(20)),
    )
    .await?;
    assert!(!manager.is_archiving());
    assert!(source.exists());
    drop(stuck);
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 搬移途中任务行已被删除：文件还给用户，不在目标目录留下无主文件。
#[tokio::test]
async fn an_archive_without_a_task_row_restores_the_source() -> TestResult {
    let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    let (task_id, source, product) = hosted_download(&mut manager, &work).await?;
    let job = manager
        .begin_browser_archive(&task_id, &source, None)
        .await?;
    sqlx::query("DELETE FROM tasks WHERE id = $1")
        .bind(&task_id)
        .execute(db.pool())
        .await?;
    let outcome = job.run().await;
    assert!(source.exists());
    assert!(!product.exists());
    assert!(manager.finish_browser_archive(outcome).await.is_err());
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 归档期间拒绝改属性；迟到的进度不取消归档。
#[tokio::test]
async fn an_archive_blocks_edits_and_survives_late_progress() -> TestResult {
    let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
    let (dir, db, injector) = sqlite_fault_fixture("archive_progress").await;
    let mut manager = sched_manager(&db, 1);
    let (task_id, source, product) = hosted_download(&mut manager, &work).await?;
    let job = manager
        .begin_browser_archive(&task_id, &source, None)
        .await?;
    let edit = manager
        .begin_task_edit(crate::task_edit::EditTask {
            task_id: task_id.clone(),
            file_name: Some("b.bin".to_owned()),
            ..Default::default()
        })
        .await;
    assert_eq!(edit.err().as_deref(), Some("edit-busy"));

    sqlx::query("ALTER TABLE tasks RENAME COLUMN hls_hint TO hls_hint_gone")
        .execute(&injector)
        .await?;
    assert!(
        manager
            .report_browser_download_progress(&task_id, 7, 7, None)
            .await
    );
    sqlx::query("ALTER TABLE tasks RENAME COLUMN hls_hint_gone TO hls_hint")
        .execute(&injector)
        .await?;

    let done = manager.finish_browser_archive(job.run().await).await?;
    assert_eq!(done.status, 3);
    assert!(product.exists());
    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 归档在 actor 外进行时任务被删除：结果不得复活任务，源文件留给用户。
#[tokio::test]
async fn deleting_a_task_cancels_its_browser_archive() -> TestResult {
    let work = std::env::temp_dir().join(format!("fluxdown_archive_{}", uuid::Uuid::new_v4()));
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    let (task_id, source, product) = hosted_download(&mut manager, &work).await?;
    let job = manager
        .begin_browser_archive(&task_id, &source, None)
        .await?;
    assert!(
        manager
            .begin_browser_archive(&task_id, &source, None)
            .await
            .is_err(),
        "一次只允许一个归档"
    );
    manager.delete_task(&task_id, false).await?;
    let outcome = job.run().await;
    assert!(source.exists());
    assert!(!product.exists());
    assert!(manager.finish_browser_archive(outcome).await.is_err());
    assert!(db.load_task_by_id(&task_id).await?.is_none());
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 暂停没写进库、下载器已退出：再次暂停要能落下，不能一直显示下载中。
#[tokio::test]
async fn a_pause_that_was_not_saved_can_be_repeated() -> TestResult {
    for batch in [false, true] {
        repeat_an_unsaved_pause(batch).await?;
    }
    Ok(())
}

async fn repeat_an_unsaved_pause(batch: bool) -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("unsaved_pause").await;
    insert_task_at_status(&db, "a", &dir.to_string_lossy(), "a.bin", 1).await;
    sqlx::query("CREATE TRIGGER reject_pause BEFORE UPDATE OF status ON tasks WHEN NEW.status = 2 BEGIN SELECT RAISE(FAIL, 'rejected'); END")
        .execute(&injector)
        .await?;
    let mut manager = sched_manager(&db, 1);
    let _progress = manager.take_progress_rx();
    occupy_slot(&mut manager, "a", 3, "", false);
    manager.pause_task("a").await;
    manager
        .on_task_done(TaskDone::finished(
            "a".to_owned(),
            3,
            WorkerOutcome::Cancelled,
        ))
        .await;
    assert_eq!(status_of(&db, "a").await?, 1);

    sqlx::query("DROP TRIGGER reject_pause")
        .execute(&injector)
        .await?;
    if batch {
        manager.batch_pause_all(&["a".to_owned()]).await;
    } else {
        manager.pause_task("a").await;
    }
    assert_eq!(status_of(&db, "a").await?, 2);

    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn undeleted_task_without_a_worker_returns_to_paused() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "orphan", "/tmp", "a.bin", 1).await;
    insert_task_at_status(&db, "live", "/tmp", "b.bin", 1).await;
    let mut manager = sched_manager(&db, 2);
    let _progress = manager.take_progress_rx();
    occupy_slot(&mut manager, "live", 3, "", false);

    manager.settle_undeleted_task("orphan").await;
    manager.settle_undeleted_task("live").await;

    assert_eq!(status_of(&db, "orphan").await?, 2);
    assert_eq!(status_of(&db, "live").await?, 1);
    Ok(())
}
