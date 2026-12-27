//! 换源、单个删除、批量删除对按任务 ID 记的内存状态清理一致。

use std::time::Duration;

use super::{insert_task_at_status, sched_manager};
use crate::db::Db;
use crate::download_manager::DownloadManager;
use crate::download_manager::retry_state::AutoFailoverTarget;
use crate::route::CandidateSource;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fill(manager: &mut DownloadManager, id: &str) {
    manager.limits.for_task(id.into(), "", 0, 1024);
    manager.retry.consume(id);
    let target = AutoFailoverTarget::Proxy(CandidateSource::System);
    manager.retry.set_failover(id, target);
    manager.retry.attempted_mut(id);
    manager.retry_schedule(id, String::new(), Duration::from_secs(600));
    #[cfg(feature = "plugins")]
    {
        manager.retry.consume_interceptor(id);
        manager.resolved_egress.insert(
            id.to_owned(),
            crate::download_manager::ResolvedEgress {
                subject_url: "http://old.test/file".to_owned(),
                pin: None,
                protocol_overrides: std::sync::Arc::default(),
                site_user_agent_rules: None,
            },
        );
    }
}

fn leftovers(manager: &DownloadManager, id: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    if manager.limits.tracks(id) {
        found.push("limiter");
    }
    if manager.retry.tracks(id) {
        found.push("retry");
    }
    #[cfg(feature = "plugins")]
    if manager.resolved_egress.contains_key(id) {
        found.push("resolved egress");
    }
    if manager.scheduled_tasks.contains_key(id) {
        found.push("schedule");
    }
    found
}

#[tokio::test]
async fn every_cleanup_path_forgets_the_same_state() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    for id in ["source", "single", "batch", "kept"] {
        insert_task_at_status(&db, id, "/tmp", id, 4).await;
    }
    let mut manager = sched_manager(&db, 1);
    for id in ["source", "single", "batch", "kept"] {
        fill(&mut manager, id);
    }
    for id in ["single", "batch"] {
        manager.scheduled_tasks.insert(id.to_owned(), i64::MAX);
    }

    manager
        .change_task_url("source", "http://new.test/file", None)
        .await?;
    assert_eq!(leftovers(&manager, "source"), Vec::<&str>::new());

    manager
        .delete_task("single", false)
        .await
        .map_err(|error| format!("{error:?}"))?;
    assert_eq!(leftovers(&manager, "single"), Vec::<&str>::new());

    let outcome = manager.delete_tasks_batch(&["batch".into()], false).await?;
    assert_eq!((outcome.deleted, outcome.failed), (1, 0));
    assert_eq!(leftovers(&manager, "batch"), Vec::<&str>::new());

    assert_eq!(manager.retry_pending_task_ids(), ["kept"]);
    assert!(manager.limits.tracks("kept"));
    Ok(())
}
