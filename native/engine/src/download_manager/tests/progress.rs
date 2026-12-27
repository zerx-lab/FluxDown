use std::sync::Arc;

use tokio::sync::mpsc;

use super::{RecordingSink, insert_task_at_status, sqlite_fault_fixture};
use crate::db::Db;
use crate::download_manager::{ProgressUpdate, progress_reporter};
use crate::events::EngineEvent;
use crate::job::{FrameSource, ProgressSender};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn uploaded(bytes: i64) -> ProgressUpdate {
    ProgressUpdate {
        task_id: "bt".to_owned(),
        status: 1,
        uploaded_bytes: bytes,
        ..Default::default()
    }
}

async fn report(db: &Db, samples: &[i64]) -> TestResult {
    let (tx, rx) = mpsc::channel(8);
    let reporter = tokio::spawn(progress_reporter(
        rx,
        db.clone(),
        Arc::new(RecordingSink::new()),
    ));
    for bytes in samples {
        tx.send(uploaded(*bytes)).await?;
    }
    drop(tx);
    reporter.await?;
    Ok(())
}

fn frame(status: i32, received: i64) -> ProgressUpdate {
    ProgressUpdate {
        task_id: "bt".to_owned(),
        status,
        downloaded_bytes: received,
        transfer_bytes: (status == 1).then_some(received),
        ..Default::default()
    }
}

/// 按来源依次发帧，返回宿主看到的 `(状态, 字节)` 与累计流量。
async fn replay(
    frames: Vec<(FrameSource, ProgressUpdate)>,
) -> Result<(Vec<(i32, i64)>, i64), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", "/tmp", "file.bin", 1).await;
    let (tx, rx) = mpsc::channel(8);
    let tx = ProgressSender::from(tx);
    let sink = Arc::new(RecordingSink::new());
    let reporter = tokio::spawn(progress_reporter(rx, db, sink.clone()));
    for (source, frame) in frames {
        tx.bound(source).send(frame).await?;
    }
    drop(tx);
    reporter.await?;
    let mut seen = Vec::new();
    let mut transferred = 0;
    for event in sink.events() {
        match event {
            EngineEvent::TaskProgress {
                status,
                downloaded_bytes,
                ..
            } => seen.push((status, downloaded_bytes)),
            EngineEvent::TaskTransferred { bytes, .. } => transferred += bytes,
            _ => {}
        }
    }
    Ok((seen, transferred))
}

/// worker 的子任务可能比终态帧晚一步：不得把已结束或已删除的任务改回下载中。
#[tokio::test]
async fn late_frames_cannot_revive_an_ended_run() -> TestResult {
    for (ending, status) in [
        (FrameSource::RunEnd(3), 2),
        (FrameSource::RunEnd(3), 3),
        (FrameSource::RunEnd(3), 4),
        (FrameSource::Deleted, 4),
    ] {
        let (seen, _) = replay(vec![
            (FrameSource::Run(3), frame(1, 10)),
            (ending, frame(status, 20)),
            (FrameSource::Run(3), frame(1, 15)),
        ])
        .await?;
        assert_eq!(seen, [(1, 10), (status, 20)]);
    }
    Ok(())
}

#[tokio::test]
async fn frames_of_a_new_run_replace_the_old_run() -> TestResult {
    let (seen, transferred) = replay(vec![
        (FrameSource::Run(3), frame(1, 100)),
        (FrameSource::RunEnd(3), frame(2, 100)),
        (FrameSource::Run(4), frame(1, 150)),
        (FrameSource::Run(3), frame(5, 0)),
    ])
    .await?;
    assert_eq!(seen, [(1, 100), (2, 100), (1, 150)]);
    assert_eq!(transferred, 250);
    Ok(())
}

/// 上一轮没有留下终态帧时，新一轮的首个计数不与旧计数相减。
#[tokio::test]
async fn a_new_run_restarts_the_received_byte_counter() -> TestResult {
    let (_, transferred) = replay(vec![
        (FrameSource::Run(3), frame(1, 100)),
        (FrameSource::Run(4), frame(5, 0)),
        (FrameSource::Run(4), frame(1, 150)),
    ])
    .await?;
    assert_eq!(transferred, 250);
    Ok(())
}

/// librqbit 的上传计数随会话归零：归零后的首个样本也是新增上传量。
#[tokio::test]
async fn first_upload_sample_after_a_counter_reset_is_counted() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "bt", "/tmp", "file.bin", 1).await;
    report(&db, &[100, 30, 50]).await?;
    assert_eq!(db.get_task_uploaded_bytes("bt").await?, 150);
    Ok(())
}

#[tokio::test]
async fn upload_bytes_survive_a_failed_database_write() -> TestResult {
    let (dir, db, injector) = sqlite_fault_fixture("upload_write_failure").await;
    insert_task_at_status(&db, "bt", &dir.to_string_lossy(), "file.bin", 1).await;
    sqlx::query("CREATE TRIGGER reject_upload BEFORE UPDATE OF uploaded_bytes ON tasks WHEN NEW.uploaded_bytes = 100 BEGIN SELECT RAISE(FAIL, 'upload rejected'); END")
        .execute(&injector)
        .await?;
    report(&db, &[100, 120]).await?;
    assert_eq!(db.get_task_uploaded_bytes("bt").await?, 120);

    injector.close().await;
    db.close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
