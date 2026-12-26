//! 像真实宿主一样驱动引擎：只经 `Engine::next` / `Engine::handle`。

#![allow(clippy::expect_used)]

use std::path::Path;
use std::time::Duration;

use fluxdown_engine::model::TaskInfo;
use fluxdown_engine::{Engine, FinishedRun};

/// 在等待 `until` 期间持续驱动引擎。
pub async fn drive<T>(engine: &mut Engine, until: impl Future<Output = T>) -> T {
    tokio::pin!(until);
    loop {
        tokio::select! {
            wake = engine.next() => {
                engine.handle(wake).await;
            }
            output = &mut until => return output,
        }
    }
}

/// 驱动引擎直到任意一轮运行收尾；`limit` 内没有收尾则 panic。
pub async fn next_finished(engine: &mut Engine, limit: Duration) -> FinishedRun {
    let finished = async {
        loop {
            let wake = engine.next().await;
            if let Some(run) = engine.handle(wake).await.finished {
                return run;
            }
        }
    };
    tokio::time::timeout(limit, finished)
        .await
        .expect("no download run finished in time")
}

/// 归档浏览器已落盘的文件：搬移在独立任务里执行，与 daemon 相同。
pub async fn archive_browser_download(
    engine: &mut Engine,
    task_id: &str,
    source: &Path,
    file_name: Option<&str>,
) -> Result<TaskInfo, String> {
    let job = engine
        .manager
        .begin_browser_archive(task_id, source, file_name)
        .await?;
    let outcome = tokio::spawn(job.run()).await.expect("archive job");
    engine.manager.finish_browser_archive(outcome).await
}

/// 驱动引擎直到 `task_id` 的状态满足 `wanted`，返回该状态。
pub async fn until_status(
    engine: &mut Engine,
    task_id: &str,
    limit: Duration,
    wanted: impl Fn(i32) -> bool,
) -> i32 {
    let db = engine.db.clone();
    let reached = async {
        loop {
            if let Some(task) = db.load_task_by_id(task_id).await.expect("load task")
                && wanted(task.status)
            {
                return task.status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(limit, drive(engine, reached))
        .await
        .expect("task did not reach the expected status in time")
}
