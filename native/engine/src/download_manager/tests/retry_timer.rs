use std::time::Duration;

use super::{insert_task_at_status, sched_manager};
use crate::db::Db;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 排了 60 秒重试后用户手动恢复又失败：只有新一轮的定时器能触发，且按自己的时间。
#[tokio::test]
async fn rescheduling_or_cancelling_a_retry_stops_the_old_timer() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    // 连上库之后再停表：连接池的获取超时也走 tokio 时钟。
    tokio::time::pause();
    let mut manager = sched_manager(&db, 1);
    let mut retries = manager.take_retry_rx().ok_or("retry receiver taken")?;

    manager.retry_schedule("a", String::new(), Duration::from_secs(60));
    tokio::time::sleep(Duration::from_secs(30)).await;
    manager.retry_unschedule("a");
    manager.retry_schedule("a", String::new(), Duration::from_secs(60));
    tokio::time::sleep(Duration::from_secs(45)).await;
    assert!(retries.try_recv().is_err(), "旧定时器不得提前触发");
    tokio::time::sleep(Duration::from_secs(16)).await;
    assert_eq!(retries.try_recv()?, "a");
    assert!(retries.try_recv().is_err());

    manager.retry_schedule("b", String::new(), Duration::from_secs(5));
    manager.retry_schedule("b", String::new(), Duration::from_secs(50));
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(retries.try_recv().is_err(), "覆盖排程要取消旧定时器");
    drop(manager);
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert!(retries.try_recv().is_err(), "manager 释放后不再触发");
    Ok(())
}

#[tokio::test]
async fn changing_the_source_cancels_the_pending_retry() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "a", "/tmp", "file.bin", 4).await;
    let mut manager = sched_manager(&db, 1);
    manager.retry_schedule("a", String::new(), Duration::from_secs(60));

    manager
        .change_task_url("a", "http://example.com/renewed.bin", None)
        .await?;

    assert!(manager.retry_pending_task_ids().is_empty());
    Ok(())
}
