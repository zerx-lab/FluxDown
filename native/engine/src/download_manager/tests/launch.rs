//! 起跑与恢复共用一个失败出口：恰好一次结束回执，事件一致。

use super::{insert_task_at_status, sched_manager, sqlite_fault_fixture};
use crate::db::Db;
use crate::download_manager::{DownloadManager, QueuedTask, TaskDonePhase};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 一次失败起跑对外可见的结果：库内状态、结束回执数、进度帧（状态, 错误）。
#[derive(Debug, PartialEq)]
struct Observed {
    status: i32,
    receipts: usize,
    frames: Vec<(i32, String)>,
}

fn idle_manager(db: &Db) -> DownloadManager {
    let mut manager = sched_manager(db, 1);
    manager.set_max_auto_retries(0);
    manager
}

#[tokio::test]
async fn start_and_resume_report_the_same_failure() -> TestResult {
    let mut outcomes = Vec::new();
    for resume in [false, true] {
        let (dir, db, injector) = sqlite_fault_fixture("launch_parity").await;
        insert_task_at_status(&db, "t", &dir.to_string_lossy(), "file.bin", 2).await;
        sqlx::query("CREATE TRIGGER reject_claim BEFORE UPDATE OF status ON tasks WHEN NEW.status = 5 BEGIN SELECT RAISE(FAIL, 'claim rejected'); END")
            .execute(&injector)
            .await?;
        let mut manager = idle_manager(&db);
        let mut progress = manager.take_progress_rx().ok_or("progress taken")?;
        if resume {
            manager.do_resume_task("t").await;
        } else {
            let task = db.load_task_by_id("t").await?.ok_or("row missing")?;
            manager.do_start_task(QueuedTask::for_resume(task)).await;
        }

        let mut receipts = 0;
        while let Some(receipt) = manager.receipts.try_next() {
            assert!(matches!(receipt.phase, TaskDonePhase::Finished(_)));
            receipts += 1;
            manager.on_task_done(receipt).await;
        }
        let mut frames = Vec::new();
        while let Ok(update) = progress.try_recv() {
            frames.push((update.status, update.error_message));
        }
        assert!(!manager.runs.is_active("t"));
        assert!(manager.has_capacity());
        let status = db.load_task_by_id("t").await?.ok_or("row missing")?.status;
        outcomes.push(Observed {
            status,
            receipts,
            frames,
        });
        drop(manager);
        injector.close().await;
        db.pool().close().await;
        std::fs::remove_dir_all(&dir)?;
    }
    assert_eq!(outcomes[0].status, 4);
    assert_eq!(outcomes[0].receipts, 1);
    assert_eq!(outcomes[0], outcomes[1]);
    Ok(())
}

/// 恢复时读不出任务行：任务落失败并留下可对账的回执，不能只发一帧界面进度。
#[tokio::test]
async fn unreadable_task_row_fails_the_resume_with_a_receipt() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("launch_unreadable").await;
    insert_task_at_status(&db, "t", &dir.to_string_lossy(), "file.bin", 2).await;
    let mut manager = idle_manager(&db);
    let _progress = manager.take_progress_rx();
    sqlx::query("ALTER TABLE tasks RENAME COLUMN hls_hint TO hls_hint_gone")
        .execute(&injector)
        .await?;

    manager.do_resume_task("t").await;

    let receipt = manager.receipts.try_next().ok_or("receipt")?;
    assert!(manager.receipts.try_next().is_none());
    assert_eq!(receipt.task_id, "t");
    manager.on_task_done(receipt).await;
    let (status,): (i32,) = sqlx::query_as("SELECT status FROM tasks WHERE id = 't'")
        .fetch_one(&injector)
        .await?;
    assert_eq!(status, 4);

    drop(manager);
    injector.close().await;
    db.pool().close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
