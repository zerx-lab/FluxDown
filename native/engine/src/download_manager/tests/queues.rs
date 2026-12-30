//! 队列、定时与优先下载。

use super::*;

/// `queue.started` / `queue.drained` 是同一队列上的一对边沿：每次空闲 → 占用
/// 只发一次 started，占用 → 空闲只发一次 drained，二者严格交替。
#[tokio::test]
async fn queue_started_and_drained_alternate_once_per_edge() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 4, sink.clone());
    let edges = |sink: &RecordingSink| -> Vec<String> {
        collected_notices(sink)
            .into_iter()
            .filter(|n| n.event.starts_with("queue."))
            .map(|n| format!("{}:{}", n.event, n.queue_id))
            .collect()
    };

    // 空闲时重算不产生任何事件。
    mgr.sync_queue_occupancy();
    assert!(edges(&sink).is_empty());

    // 空闲 → 占用：恰好一条 started，且无任务快照。
    insert_placeholder_active(&mut mgr, "a", "q1");
    mgr.sync_queue_occupancy();
    assert_eq!(edges(&sink), ["queue.started:q1"]);
    let started = collected_notices(&sink).pop().expect("started notice");
    assert!(started.task.is_none());

    // 已占用期间再加任务 / 重复重算：不重复通知。
    insert_placeholder_active(&mut mgr, "b", "q1");
    mgr.sync_queue_occupancy();
    mgr.sync_queue_occupancy();
    assert_eq!(edges(&sink), ["queue.started:q1"]);

    // 只有最后一个任务离开才 drained；其间占用不变。
    mgr.runs.release("a");
    mgr.sync_queue_occupancy();
    assert_eq!(edges(&sink), ["queue.started:q1"]);
    mgr.runs.release("b");
    mgr.sync_queue_occupancy();
    assert_eq!(edges(&sink), ["queue.started:q1", "queue.drained:q1"]);

    // 再次空闲 → 占用：重新发 started；另一个队列独立计边沿。
    insert_placeholder_active(&mut mgr, "c", "q1");
    insert_placeholder_active(&mut mgr, "d", "q2");
    mgr.sync_queue_occupancy();
    let all = edges(&sink);
    assert_eq!(all.len(), 4);
    assert_eq!(all[..2], ["queue.started:q1", "queue.drained:q1"]);
    assert!(all.contains(&"queue.started:q1".to_string()));
    assert!(all.contains(&"queue.started:q2".to_string()));
}

/// 唯一的任务换到别的队列，或它所在的队列被删：两边的边沿当场发出，带着各自的名字。
#[tokio::test]
async fn moving_the_last_task_emits_edges_for_both_queues() -> Result<(), Box<dyn std::error::Error>>
{
    for delete in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        let sink = Arc::new(RecordingSink::new());
        let mut mgr = sched_manager_with_sink(&db, 2, sink.clone());
        mgr.create_queue("Movies".into(), 0, 0, 0, String::new(), 0, String::new())
            .await;
        let movies = mgr
            .queue
            .settings
            .values()
            .find(|queue| queue.name == "Movies")
            .map(|queue| queue.queue_id.clone())
            .ok_or("queue")?;
        insert_paused_task_in_queue(&db, "a", &movies).await;
        insert_placeholder_active(&mut mgr, "a", &movies);
        mgr.sync_queue_occupancy();
        if delete {
            mgr.delete_queue(movies.clone()).await;
        } else {
            assert_eq!(
                mgr.move_task_to_queue("a".to_owned(), MAIN_QUEUE_ID.to_owned())
                    .await,
                Ok(())
            );
        }
        let edges: Vec<(String, String, String)> = collected_notices(&sink)
            .into_iter()
            .filter(|notice| notice.event.starts_with("queue."))
            .map(|notice| (notice.event, notice.queue_id, notice.queue_name))
            .collect();
        assert_eq!(edges.len(), 3, "delete={delete} {edges:?}");
        assert!(edges.contains(&(
            "queue.drained".to_owned(),
            movies.clone(),
            "Movies".to_owned()
        )));
        assert!(
            edges
                .iter()
                .any(|(event, id, _)| event == "queue.started" && id == MAIN_QUEUE_ID)
        );
        cancel_all_active(&mgr);
    }
    Ok(())
}

/// 批量恢复与批量暂停也要发出这对边沿，不论任务直接起跑还是只在排队。
#[tokio::test]
async fn batch_resume_and_pause_emit_queue_edges() -> Result<(), Box<dyn std::error::Error>> {
    for waits in [false, true] {
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        insert_paused_task_in_queue(&db, "a", MAIN_QUEUE_ID).await;
        let sink = Arc::new(RecordingSink::new());
        let mut mgr = sched_manager_with_sink(&db, 1, sink.clone());
        let _frames = mgr.take_progress_rx();
        mgr.load_queues().await;
        if waits {
            insert_placeholder_active(&mut mgr, "busy", "other");
        }
        let edges = || -> Vec<String> {
            collected_notices(&sink)
                .into_iter()
                .filter(|notice| notice.queue_id == MAIN_QUEUE_ID)
                .map(|notice| notice.event)
                .filter(|event| event.starts_with("queue."))
                .collect()
        };

        mgr.batch_resume(&["a".to_owned()]).await;
        assert_eq!(mgr.runs.is_active("a"), !waits);
        assert_eq!(edges(), ["queue.started"]);
        mgr.batch_pause(&["a".to_owned()]).await;
        assert_eq!(edges(), ["queue.started", "queue.drained"]);
        cancel_all_active(&mgr);
    }
    Ok(())
}

/// 优先下载同队列的另一个任务、再批量暂停它：队列一直没空，不得误报清空。
#[tokio::test]
async fn boost_does_not_report_a_drained_queue() -> Result<(), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    for id in ["running", "boosted"] {
        insert_paused_task_in_queue(&db, id, MAIN_QUEUE_ID).await;
    }
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 1, sink.clone());
    let _frames = mgr.take_progress_rx();
    mgr.load_queues().await;
    db.update_task_status("running", 1, "").await?;
    occupy_slot(&mut mgr, "running", 1, MAIN_QUEUE_ID, false);
    mgr.sync_queue_occupancy();
    let edges = || -> Vec<String> {
        collected_notices(&sink)
            .into_iter()
            .map(|notice| notice.event)
            .filter(|event| event.starts_with("queue."))
            .collect()
    };

    mgr.set_priority_task("boosted".to_owned()).await?;
    assert!(mgr.runs.is_active("boosted"));
    assert_eq!(edges(), ["queue.started"]);
    // 旧一轮已退出，让位任务可以立即接上。
    mgr.runs.release("running");
    mgr.batch_pause(&["boosted".to_owned()]).await;
    assert!(mgr.priority_task_id.is_none());
    assert_eq!(edges(), ["queue.started"]);

    mgr.batch_pause_all(&["running".to_owned()]).await;
    assert_eq!(edges(), ["queue.started", "queue.drained"]);
    cancel_all_active(&mgr);
    Ok(())
}

/// 优先任务失败后等待自动重试，同时恢复别的队列的让位任务：它自己的队列不算清空。
#[tokio::test]
async fn a_failed_boost_target_awaiting_retry_keeps_its_queue_busy()
-> Result<(), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    let later = crate::model::LATER_QUEUE_ID;
    db.set_queue_running(later, true).await?;
    insert_paused_task_in_queue(&db, "boosted", MAIN_QUEUE_ID).await;
    insert_paused_task_in_queue(&db, "yielded", later).await;
    db.update_task_status("boosted", 1, "").await?;
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 4, sink.clone());
    let _frames = mgr.take_progress_rx();
    mgr.load_queues().await;
    mgr.set_max_auto_retries(3);
    mgr.set_auto_retry_delay_secs(60);
    occupy_slot(&mut mgr, "boosted", 1, MAIN_QUEUE_ID, false);
    mgr.sync_queue_occupancy();
    mgr.priority_task_id = Some("boosted".to_owned());
    mgr.record_auto_paused("yielded");

    mgr.on_task_done(TaskDone::finished(
        "boosted".to_owned(),
        1,
        crate::downloader::outcome::WorkerOutcome::failed("connection reset"),
    ))
    .await;
    assert_eq!(mgr.retry_pending_task_ids(), ["boosted"]);
    assert!(mgr.runs.is_active("yielded"));
    assert!(
        collected_notices(&sink)
            .iter()
            .all(|notice| notice.event != "queue.drained")
    );
    cancel_all_active(&mgr);
    Ok(())
}

/// 进程启动恢复只是把上次的占用接回来：不发 `queue.started`，但占用已登记，
/// 之后清空仍能触发 `queue.drained`、再次忙碌仍能触发 `queue.started`。
#[tokio::test]
async fn queue_started_is_silent_on_boot_restore() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "was_active", "").await;
    db.update_task_status("was_active", 1, "")
        .await
        .expect("status");
    db.set_config("auto_resume_on_start", "true")
        .await
        .expect("config");

    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 4, sink.clone());
    mgr.load_queues().await;
    mgr.load_and_send_all_tasks().await;

    assert!(
        mgr.runs.is_active("was_active"),
        "auto_resume_on_start 应已拉起被中断的任务"
    );
    assert!(!mgr.restoring_on_start, "恢复结束后必须放开静默开关");
    assert!(
        collected_notices(&sink)
            .iter()
            .all(|n| n.event != "queue.started"),
        "启动恢复不得发 queue.started"
    );
    let restored_queue = mgr
        .runs
        .active("was_active")
        .map(|e| e.queue_id.clone())
        .expect("restored entry");
    assert!(mgr.queue.occupied().contains(&restored_queue));

    // 恢复出的任务离场 → drained；之后再忙碌 → started。
    cancel_all_active(&mgr);
    mgr.runs.release("was_active");
    mgr.sync_queue_occupancy();
    insert_placeholder_active(&mut mgr, "fresh", &restored_queue);
    mgr.sync_queue_occupancy();
    let events: Vec<String> = collected_notices(&sink)
        .into_iter()
        .map(|n| n.event)
        .filter(|e| e.starts_with("queue."))
        .collect();
    assert_eq!(events, ["queue.drained", "queue.started"]);
}

/// 真实建任务：队列的 `queue.started` 必须先于该队列的首个 `task.started`。
#[tokio::test]
async fn queue_started_precedes_first_task_started() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 1, sink.clone());
    mgr.set_max_auto_retries(0);

    mgr.create_task(NewTaskSpec {
        url: "http://127.0.0.1:1/never.bin".to_string(),
        save_dir: std::env::temp_dir().to_string_lossy().into_owned(),
        file_name: "never.bin".to_string(),
        ..Default::default()
    })
    .await
    .expect("create task");
    let events: Vec<String> = collected_notices(&sink)
        .into_iter()
        .map(|n| n.event)
        .collect();
    let position = |name: &str| events.iter().position(|e| e == name);
    let queue_started = position("queue.started").expect("queue.started notice");
    let task_started = position("task.started").expect("task.started notice");
    assert!(queue_started < task_started, "{events:?}");
    assert_eq!(
        events.iter().filter(|e| *e == "queue.started").count(),
        1,
        "{events:?}"
    );
}

/// 重建连接（暂停 → 恢复）挂起期间，该任务仍占着自己的槽位，排队任务不得补位；
/// 用户在 flush 窗口内暂停它（撤销挂起的恢复）则立即让出槽位给排队任务。
#[tokio::test]
async fn pending_reconnect_resume_holds_slot_until_user_pause() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    db.update_task_status("a", 1, "").await.expect("active");
    insert_paused_task_in_queue(&db, "q", "").await;
    let mut mgr = sched_manager(&db, 1);
    occupy_slot(&mut mgr, "a", 3, "", false);
    mgr.resume_task("q").await;
    assert!(mgr.queue.pending.iter().any(|queued| queued.task_id == "q"));

    mgr.pause_task_for_reconnect("a").await;
    mgr.resume_task("a").await;
    assert!(!mgr.has_capacity(), "挂起恢复的任务仍占槽位");
    mgr.drain_queue().await;
    assert!(
        !mgr.runs.is_active("q"),
        "排队任务不得占用重建连接任务的槽位"
    );

    mgr.pause_task("a").await;
    assert!(mgr.runs.is_active("q"), "用户暂停后槽位立即让给排队任务");
    cancel_all_active(&mgr);
}

/// Boost 期间的批量暂停：全局暂停（batch_pause_all）不得恢复让位任务；
/// 停止队列式批量暂停只恢复所在队列仍在运行的让位任务。
#[tokio::test]
async fn batch_pause_with_boost_does_not_resurrect_auto_paused_tasks() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    for id in ["boosted", "p_main"] {
        insert_paused_task_in_queue(&db, id, "").await;
    }
    insert_paused_task_in_queue(&db, "p_later", "later").await;
    db.update_task_status("boosted", 1, "")
        .await
        .expect("active");

    // 全局暂停：让位任务保持暂停。
    let mut mgr = sched_manager(&db, 4);
    mgr.load_queues().await;
    occupy_slot(&mut mgr, "boosted", 1, "", false);
    mgr.priority_task_id = Some("boosted".into());
    mgr.record_auto_paused("p_main");
    mgr.record_auto_paused("p_later");
    mgr.batch_pause_all(&["boosted".to_string()]).await;
    assert!(mgr.priority_task_id.is_none());
    assert!(mgr.auto_paused_ids.is_empty());
    assert!(mgr.runs.is_idle(), "全部暂停后不应有任务被拉起");
    assert!(mgr.queue.pending.is_empty());

    // 停止队列式暂停：运行中队列的让位任务恢复，已停止队列的不恢复。
    mgr.runs.clear_stopping();
    db.update_task_status("boosted", 1, "")
        .await
        .expect("active");
    occupy_slot(&mut mgr, "boosted", 2, "", false);
    mgr.priority_task_id = Some("boosted".into());
    mgr.record_auto_paused("p_main");
    mgr.record_auto_paused("p_later");
    if let Some(q) = mgr.queue.settings.get_mut("later") {
        q.is_running = false;
    }
    mgr.batch_pause(&["boosted".to_string()]).await;
    assert!(mgr.priority_task_id.is_none());
    assert!(
        mgr.runs.is_active("p_main") || mgr.queue.pending.iter().any(|q| q.task_id == "p_main"),
        "运行中队列的让位任务应恢复"
    );
    assert!(!mgr.runs.is_active("p_later"));
    assert!(!mgr.queue.pending.iter().any(|q| q.task_id == "p_later"));
    cancel_all_active(&mgr);
}

/// 已完成 / 失败 / 不存在的任务不能设为优先：直接拒绝，绝不为它们暂停其他任务。
#[tokio::test]
async fn boost_rejects_ended_tasks_without_pausing_others() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    for id in ["done", "failed", "running"] {
        insert_paused_task_in_queue(&db, id, "").await;
    }
    db.update_task_status("done", 3, "").await.expect("done");
    db.update_task_status("failed", 4, "boom")
        .await
        .expect("failed");
    db.update_task_status("running", 1, "")
        .await
        .expect("running");
    let mut mgr = sched_manager(&db, 4);
    mgr.load_queues().await;
    occupy_slot(&mut mgr, "running", 1, "", false);

    assert!(matches!(
        mgr.set_priority_task("done".into()).await,
        Err(BoostError::Completed)
    ));
    assert!(matches!(
        mgr.set_priority_task("failed".into()).await,
        Err(BoostError::Ended)
    ));
    assert!(matches!(
        mgr.set_priority_task("missing".into()).await,
        Err(BoostError::NotFound)
    ));
    assert!(mgr.priority_task_id.is_none());
    assert!(mgr.auto_paused_ids.is_empty());
    assert!(mgr.runs.is_active("running"), "被拒时不得暂停其他任务");
    cancel_all_active(&mgr);
}

/// 优先任务经非常规路径离场（「文件已存在」询问被取消 → 暂停）时 Boost 也必须结束，
/// 让位任务恢复，不能残留「取消优先」。
#[tokio::test]
async fn boost_ends_when_priority_task_leaves_through_decision_cancel() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    for id in ["boosted", "yielded"] {
        insert_paused_task_in_queue(&db, id, "").await;
    }
    let mut mgr = sched_manager(&db, 4);
    mgr.load_queues().await;
    occupy_slot(&mut mgr, "boosted", 3, "", false);
    if let Some(run) = mgr.runs.active_mut("boosted") {
        run.awaiting_decision = true;
    }
    mgr.priority_task_id = Some("boosted".into());
    mgr.record_auto_paused("yielded");

    mgr.on_task_done(TaskDone {
        task_id: "boosted".into(),
        generation: 3,
        phase: TaskDonePhase::DecisionReady(crate::selection::FileExistsChoice::Cancel),
    })
    .await;

    assert!(mgr.priority_task_id.is_none());
    assert!(mgr.auto_paused_ids.is_empty());
    assert!(
        mgr.runs.is_active("yielded") || mgr.queue.pending.iter().any(|q| q.task_id == "yielded"),
        "让位任务应在 Boost 结束时恢复"
    );
    cancel_all_active(&mgr);
}

/// 排队期间插件被卸载（DB 绑定已清）：出队启动时按原始链接直接下载，
/// 不再带着失效 resolver 进入 resolve 而失败。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn queued_task_with_uninstalled_resolver_starts_direct_download() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    let mut mgr = sched_manager(&db, 1);

    mgr.do_start_task(QueuedTask {
        task_id: "a".to_string(),
        url: "http://127.0.0.1:1/file.bin".to_string(),
        save_dir: "/tmp".to_string(),
        file_name: "file.bin".to_string(),
        segments: 0,
        is_resume: false,
        cookies: String::new(),
        referrer: String::new(),
        hint_file_size: 0,
        hls_hint: false,
        record_flv: false,
        torrent_file_bytes: Vec::new(),
        proxy_url: String::new(),
        user_agent: String::new(),
        initial_captured_user_agent: false,
        queue_id: String::new(),
        checksum: String::new(),
        ignore_tls_errors: false,
        extra_headers: std::collections::HashMap::new(),
        selected_file_indices: Vec::new(),
        method: None,
        body: None,
        audio_url: None,
        resolver_plugin_id: "gone@plugin".to_string(),
        resolved: false,
        range_supported: false,
        resolver_item: String::new(),
        source_url: String::new(),
        resolver_patch: None,
    })
    .await;

    assert!(
        !mgr.has_pending_resolve("a"),
        "an unbound resolver must not enter resolve"
    );
    assert!(mgr.runs.is_active("a"));
    cancel_all_active(&mgr);
}

/// 队列里唯一的任务解析失败：队列已空，须发出 `queue.drained`。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn a_failed_resolve_drains_its_queue() -> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::resolve::{PendingResolve, ResolveKind, ResolveOutcome};

    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    insert_paused_task_in_queue(&db, "a", MAIN_QUEUE_ID).await;
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 4, sink.clone());
    let _frames = mgr.take_progress_rx();
    mgr.load_queues().await;
    let row = db.load_task_by_id("a").await?.ok_or("task row")?;
    occupy_slot(&mut mgr, "a", 3, MAIN_QUEUE_ID, false);
    mgr.pending_resolve.insert(
        "a".to_owned(),
        PendingResolve::Start {
            queued: Box::new(QueuedTask::for_resume(row)),
            generation: 3,
            site_user_agent_rules: Default::default(),
        },
    );
    mgr.sync_queue_occupancy();
    let protocol_overrides = mgr.protocol_proxies.clone();
    mgr.on_resolve_ready(ResolveOutcome {
        task_id: "a".to_owned(),
        identity: "acme@plugin".to_owned(),
        kind: ResolveKind::Start,
        generation: 3,
        result: Err(crate::plugin::PluginError::Timeout),
        cancelled: None,
        subject_url: "http://127.0.0.1:1/file.bin".to_owned(),
        egress: crate::plugin::call_egress::EgressOutcome {
            host: None,
            failed: Vec::new(),
            used: None,
        },
        protocol_overrides,
    })
    .await;
    assert!(!mgr.runs.is_active("a"));
    let events: Vec<String> = collected_notices(&sink)
        .into_iter()
        .map(|notice| notice.event)
        .collect();
    // 解析失败不会自动重试，用户只能靠这条通知得知。
    assert_eq!(events, ["queue.started", "task.failed", "queue.drained"]);
    Ok(())
}

/// 解析回来时读不出任务或请求头：任务要记为失败，不能一直停在「准备中」。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn a_resolve_that_cannot_load_its_task_fails_it() -> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::resolve::{PendingResolve, ResolveKind, ResolveOutcome};
    use crate::plugin::runtime::{ManifestItem, ResolveManifest, ResolveResult};

    for corrupt in [
        "UPDATE tasks SET downloaded_bytes = 'broken' WHERE id = 'a'",
        "UPDATE tasks SET extra_headers = 'broken' WHERE id = 'a'",
    ] {
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        insert_paused_task_in_queue(&db, "a", MAIN_QUEUE_ID).await;
        db.update_task_status("a", 5, "").await?;
        let mut mgr = sched_manager(&db, 4);
        let _frames = mgr.take_progress_rx();
        mgr.load_queues().await;
        let row = db.load_task_by_id("a").await?.ok_or("task row")?;
        occupy_slot(&mut mgr, "a", 3, MAIN_QUEUE_ID, false);
        mgr.pending_resolve.insert(
            "a".to_owned(),
            PendingResolve::Start {
                queued: Box::new(QueuedTask::for_resume(row)),
                generation: 3,
                site_user_agent_rules: Default::default(),
            },
        );
        sqlx::query(corrupt).execute(db.pool()).await?;
        let protocol_overrides = mgr.protocol_proxies.clone();
        mgr.on_resolve_ready(ResolveOutcome {
            task_id: "a".to_owned(),
            identity: "acme@plugin".to_owned(),
            kind: ResolveKind::Start,
            generation: 3,
            result: Ok(Some(ResolveResult {
                manifest: Some(ResolveManifest {
                    items: vec![ManifestItem {
                        id: "one".to_owned(),
                        name: "one.bin".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            })),
            cancelled: None,
            subject_url: "http://127.0.0.1:1/file.bin".to_owned(),
            egress: crate::plugin::call_egress::EgressOutcome {
                host: None,
                failed: Vec::new(),
                used: None,
            },
            protocol_overrides,
        })
        .await;
        let receipt = tokio::time::timeout(Duration::from_secs(5), mgr.receipts.next()).await?;
        mgr.on_task_done(receipt).await;

        let status: i32 = sqlx::query_scalar("SELECT status FROM tasks WHERE id = 'a'")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(status, 4, "{corrupt}");
        assert!(!mgr.runs.is_active("a"), "{corrupt}");
    }
    Ok(())
}

/// 插件的失败回调还在跑时停了队列或全部暂停：迟到的重试请求不得再拉起任务。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn a_late_plugin_retry_does_not_restart_a_stopped_task()
-> Result<(), Box<dyn std::error::Error>> {
    let later = crate::model::LATER_QUEUE_ID;
    for stopped_by in ["nothing", "queue", "all"] {
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        insert_paused_task_in_queue(&db, "a", later).await;
        db.update_task_status("a", 4, "server rejected probe")
            .await?;
        db.set_queue_running(later, true).await?;
        let mut mgr = sched_manager(&db, 4);
        mgr.load_queues().await;
        mgr.defer_failure_diagnostic(
            "a",
            1,
            vec![tokio::spawn(std::future::pending::<()>())],
            tokio::time::Instant::now() + Duration::from_secs(60),
        );
        match stopped_by {
            "queue" => mgr.stop_queue(later.to_owned()).await,
            "all" => mgr.batch_pause_all(&[]).await,
            _ => {}
        }
        mgr.plugin_request_retry("a", 60_000).await;

        assert_eq!(
            mgr.retry.is_scheduled("a"),
            stopped_by == "nothing",
            "{stopped_by}"
        );
        let row = db.load_task_by_id("a").await?.ok_or("task row")?;
        assert_eq!(row.status, 4, "{stopped_by}: 失败原因要保留");
    }
    Ok(())
}

/// 批量删除没删成的任务停在暂停：迟到的插件解析不得让它重新开始。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn a_failed_batch_delete_drops_the_pending_resolve() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::download_manager::resolve::PendingResolve;

    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    insert_paused_task_in_queue(&db, "a", MAIN_QUEUE_ID).await;
    sqlx::query(
        "CREATE TRIGGER reject_deletion BEFORE DELETE ON tasks
             BEGIN SELECT RAISE(ABORT, 'injected error'); END",
    )
    .execute(db.pool())
    .await?;
    let mut mgr = sched_manager(&db, 4);
    let _frames = mgr.take_progress_rx();
    mgr.load_queues().await;
    let row = db.load_task_by_id("a").await?.ok_or("task row")?;
    occupy_slot(&mut mgr, "a", 3, MAIN_QUEUE_ID, false);
    mgr.pending_resolve.insert(
        "a".to_owned(),
        PendingResolve::Start {
            queued: Box::new(QueuedTask::for_resume(row)),
            generation: 3,
            site_user_agent_rules: Default::default(),
        },
    );
    assert!(
        mgr.delete_tasks_batch(&["a".to_owned()], false)
            .await
            .is_err()
    );
    assert!(!mgr.has_pending_resolve("a"));
    let row = db.load_task_by_id("a").await?.ok_or("task row")?;
    assert_eq!(row.status, 2);
    Ok(())
}

/// 排队中的任务改名：起跑时用新名，不按排队项里的旧名下载。
#[tokio::test]
async fn renaming_a_queued_task_updates_its_start_name() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "a", &dir.path().to_string_lossy(), "a.zip", 0).await;
    let row = db.load_task_by_id("a").await?.ok_or("task row")?;
    let mut mgr = sched_manager(&db, 1);
    let mut queued = QueuedTask::for_resume(row);
    queued.is_resume = false;
    queued.file_name = "a.zip".to_owned();
    mgr.queue.pending.push_back(queued);
    mgr.rename_task("a", "b.zip").await?;
    let queued = mgr.queue.pending.get_mut("a").ok_or("queued item")?;
    assert_eq!(queued.file_name, "b.zip");
    Ok(())
}

/// 解析期间把任务移到别的队列：起跑后算在新队列上。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn a_task_moved_while_resolving_starts_in_its_new_queue()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::resolve::{PendingResolve, ResolveKind, ResolveOutcome};

    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    insert_paused_task_in_queue(&db, "a", MAIN_QUEUE_ID).await;
    let mut mgr = sched_manager(&db, 4);
    let _frames = mgr.take_progress_rx();
    mgr.load_queues().await;
    let row = db.load_task_by_id("a").await?.ok_or("task row")?;
    let mut queued = QueuedTask::for_resume(row);
    queued.url = "http://127.0.0.1:1/file.bin".to_owned();
    queued.is_resume = false;
    occupy_slot(&mut mgr, "a", 3, MAIN_QUEUE_ID, false);
    mgr.pending_resolve.insert(
        "a".to_owned(),
        PendingResolve::Start {
            queued: Box::new(queued),
            generation: 3,
            site_user_agent_rules: Default::default(),
        },
    );

    assert_eq!(
        mgr.move_task_to_queue("a".to_owned(), crate::model::LATER_QUEUE_ID.to_owned())
            .await,
        Ok(())
    );
    let protocol_overrides = mgr.protocol_proxies.clone();
    mgr.on_resolve_ready(ResolveOutcome {
        task_id: "a".to_owned(),
        identity: "gone@plugin".to_owned(),
        kind: ResolveKind::Start,
        generation: 3,
        result: Ok(None),
        cancelled: None,
        subject_url: "http://127.0.0.1:1/file.bin".to_owned(),
        egress: crate::plugin::call_egress::EgressOutcome {
            host: None,
            failed: Vec::new(),
            used: None,
        },
        protocol_overrides,
    })
    .await;

    let run = mgr.runs.active("a").ok_or("the task must start")?;
    assert_eq!(run.queue_id, crate::model::LATER_QUEUE_ID);
    cancel_all_active(&mgr);
    Ok(())
}

/// 解析插件给出磁力链接：库里也要变成磁力任务，否则之后的做种、删除都按普通下载处理。
#[cfg(all(feature = "plugins", feature = "bt"))]
#[tokio::test]
async fn a_resolved_magnet_becomes_the_task_address() -> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::resolve::{PendingResolve, ResolveKind, ResolveOutcome};

    const PAGE: &str = "http://127.0.0.1:1/share";
    const MAGNET: &str = "magnet:?xt=urn:btih:0123456789012345678901234567890123456789";
    // 插件已解绑，或 BT 关着下不了磁力时，任务原样不动。
    for (kind, bound, bt_on) in [
        (ResolveKind::Start, true, true),
        (ResolveKind::Resume, true, true),
        (ResolveKind::Start, false, true),
        (ResolveKind::Start, true, false),
        (ResolveKind::Resume, true, false),
    ] {
        let (work, port) = bt_test_dir("resolved_magnet");
        let db = Db::connect("sqlite::memory:").await?;
        let save_dir = work.to_string_lossy().into_owned();
        db.insert_task("a", PAGE, "share", &save_dir, 1, 0, "", "", "", 0)
            .await?;
        if bound {
            db.set_task_resolver("a", "acme@plugin").await?;
            db.set_task_resolver_item("a", "item-1").await?;
        }
        // 上一次插件给的是直链，留下了残片。
        db.update_task_progress("a", 5).await?;
        let partial = work.join(format!("share{}", crate::path_guard::TEMP_EXT));
        std::fs::write(&partial, b"bytes")?;
        let config = crate::bt_config::BtConfig {
            enabled: bt_on,
            ..bt_test_config(port)
        };
        let mut mgr = bt_test_manager(db.clone(), &work, config);
        let _frames = mgr.take_progress_rx();
        let row = db.load_task_by_id("a").await?.ok_or("task row")?;
        occupy_slot(&mut mgr, "a", 3, "", false);
        let mut queued = QueuedTask::for_resume(row);
        queued.is_resume = false;
        let pending = match kind {
            ResolveKind::Start => PendingResolve::Start {
                queued: Box::new(queued),
                generation: 3,
                site_user_agent_rules: Default::default(),
            },
            ResolveKind::Resume => PendingResolve::Resume {
                generation: 3,
                site_user_agent_rules: Default::default(),
            },
        };
        mgr.pending_resolve.insert("a".to_owned(), pending);
        let protocol_overrides = mgr.protocol_proxies.clone();
        mgr.on_resolve_ready(ResolveOutcome {
            task_id: "a".to_owned(),
            identity: "acme@plugin".to_owned(),
            kind,
            generation: 3,
            result: Ok(Some(crate::plugin::ResolveResult {
                url: MAGNET.to_owned(),
                ..Default::default()
            })),
            cancelled: None,
            subject_url: PAGE.to_owned(),
            egress: crate::plugin::call_egress::EgressOutcome {
                host: None,
                failed: Vec::new(),
                used: None,
            },
            protocol_overrides,
        })
        .await;

        let row = db.load_task_by_id("a").await?.ok_or("task row")?;
        if bound && bt_on {
            assert_eq!((row.url.as_str(), row.origin_url.as_str()), (MAGNET, PAGE));
            assert_eq!(db.get_task_resolver("a").await?, "");
            assert_eq!(db.get_task_resolver_item("a").await?, "");
            assert!(!partial.exists());
            // 原链接与同一分享里的条目仍能认出这个任务。
            assert!(db.active_task_urls().await?.contains(&(
                "a".to_owned(),
                PAGE.to_owned(),
                "item-1".to_owned()
            )));
            // 原站点的凭据失效不妨碍磁力任务恢复。
            let mut row = row.clone();
            row.properties.auth_ref = "gone@plugin::example.com".to_owned();
            crate::task_edit::request_context(&db, &row).await?;
        } else {
            assert_eq!((row.url.as_str(), row.origin_url.as_str()), (PAGE, ""));
        }
        if !bt_on {
            assert_eq!(db.get_task_resolver("a").await?, "acme@plugin");
            assert_eq!(
                (std::fs::read(&partial)?, row.downloaded_bytes),
                (b"bytes".to_vec(), 5)
            );
        }
        assert!(!mgr.has_pending_resolve("a"));
        cancel_all_active(&mgr);
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 换成磁力后：迅雷链接按解码后的地址认重复，重新下载的标记要清掉；
/// 磁力链接本身拆出的清单成员仍保留条目标识。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn an_adopted_magnet_keeps_its_source_identity() -> Result<(), Box<dyn std::error::Error>> {
    use base64::Engine as _;

    const PAGE: &str = "http://127.0.0.1:1/share";
    const MAGNET: &str = "magnet:?xt=urn:btih:0123456789012345678901234567890123456789";
    let db = Db::connect("sqlite::memory:").await?;
    let thunder = format!(
        "thunder://{}",
        base64::engine::general_purpose::STANDARD.encode(format!("AA{PAGE}ZZ"))
    );
    db.insert_task("a", PAGE, "share", "/tmp", 1, 0, "", "", "", 0)
        .await?;
    db.set_task_origin_url("a", &thunder).await?;
    sqlx::query("UPDATE tasks SET file_missing = 4, exists_decision = 'skip' WHERE id = 'a'")
        .execute(db.pool())
        .await?;
    db.adopt_resolved_magnet("a", MAGNET).await?;
    let urls: Vec<String> = db
        .active_task_urls()
        .await?
        .into_iter()
        .map(|(_, url, _)| url)
        .collect();
    assert_eq!(urls, [PAGE, MAGNET]);
    let row = db.load_task_by_id("a").await?.ok_or("task row")?;
    assert_eq!(row.origin_url, thunder);
    assert_eq!(row.file_clear_state, crate::model::FileClearState::None);
    assert_eq!(db.get_exists_decision("a").await?, "");

    db.insert_task("member", MAGNET, "e1", "/tmp", 1, 0, "", "", "", 2)
        .await?;
    db.set_task_resolver_item("member", "ep-1").await?;
    assert_eq!(db.get_task_resolver_item("member").await?, "ep-1");
    Ok(())
}

/// 等待自动重试时移到别的队列：停止新队列要撤下这次重试。
#[tokio::test]
async fn stopping_the_new_queue_cancels_a_moved_retry() -> Result<(), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    insert_paused_task_in_queue(&db, "a", MAIN_QUEUE_ID).await;
    db.update_task_status("a", 4, "connection reset").await?;
    let mut mgr = sched_manager(&db, 4);
    mgr.load_queues().await;
    mgr.retry_schedule("a", MAIN_QUEUE_ID.to_owned(), Duration::from_secs(60));

    let later = crate::model::LATER_QUEUE_ID.to_owned();
    assert_eq!(
        mgr.move_task_to_queue("a".to_owned(), later.clone()).await,
        Ok(())
    );
    assert_eq!(mgr.retry_pending_task_ids(), ["a"]);
    mgr.stop_queue(later).await;
    assert!(mgr.retry_pending_task_ids().is_empty());
    let row = db.load_task_by_id("a").await?.ok_or("task row")?;
    assert_eq!(row.status, 2);
    Ok(())
}

/// 让位期间又被用户停下（停止所在队列 / 批量暂停）的任务，Boost 结束后不恢复。
#[tokio::test]
async fn ending_boost_leaves_tasks_the_user_stopped() -> Result<(), Box<dyn std::error::Error>> {
    for stopped_by in ["batch", "queue", "single", "schedule"] {
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        let later = crate::model::LATER_QUEUE_ID;
        insert_paused_task_in_queue(&db, "boosted", MAIN_QUEUE_ID).await;
        insert_paused_task_in_queue(&db, "yielded", later).await;
        db.update_task_status("boosted", 1, "").await?;
        db.set_queue_running(later, true).await?;
        let mut mgr = sched_manager(&db, 4);
        mgr.load_queues().await;
        occupy_slot(&mut mgr, "boosted", 1, MAIN_QUEUE_ID, false);
        mgr.priority_task_id = Some("boosted".to_owned());
        mgr.record_auto_paused("yielded");

        match stopped_by {
            "queue" => mgr.stop_queue(later.to_owned()).await,
            "single" => mgr.pause_task("yielded").await,
            "schedule" => {
                let edit = crate::task_edit::EditTask {
                    task_id: "yielded".to_owned(),
                    expected_revision: crate::task_edit::snapshot(&db, "yielded").await?.revision,
                    scheduled_at: Some(crate::auth::now_unix() + 3600),
                    ..Default::default()
                };
                mgr.begin_task_edit(edit).await?;
            }
            _ => mgr.pause_selected(&["yielded".to_owned()]).await,
        }
        assert_eq!(mgr.priority_task_id.as_deref(), Some("boosted"));
        mgr.set_priority_task(String::new()).await?;
        assert!(
            !mgr.runs.is_active("yielded")
                && !mgr.queue.pending.iter().any(|q| q.task_id == "yielded"),
            "stopped_by={stopped_by}"
        );
        assert_eq!(
            mgr.scheduled_tasks.contains_key("yielded"),
            stopped_by == "schedule"
        );
        cancel_all_active(&mgr);
    }
    Ok(())
}

/// 队列限速改回 0：在跑任务持有的队列 limiter 必须回落到全局限速，
/// 且之后全局限速变化也要同步过来。
#[tokio::test]
async fn zeroed_queue_limiter_follows_global_limit() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let mut mgr = sched_manager(&db, 1);
    mgr.set_speed_limit(5_000);
    assert_eq!(mgr.limits.queue_bps(2), 2 * 1024);
    assert_eq!(mgr.limits.queue_bps(0), 5_000);

    let mut q = sched_queue("q", true, "", "", 0x7f);
    q.speed_limit_kbps = 10;
    mgr.queue.settings.insert("q".into(), q);
    let limiter = mgr.limits.for_queue("q", 10);
    assert_eq!(limiter.limit(), 10 * 1024);

    if let Some(q) = mgr.queue.settings.get_mut("q") {
        q.speed_limit_kbps = 0;
    }
    mgr.set_speed_limit(7_000);
    assert_eq!(limiter.limit(), 7_000);
}

/// 调大队列并发上限必须立即放行被旧上限卡住的排队任务，
/// 而不是等到别的任务结束。
#[tokio::test]
async fn raising_queue_limit_starts_blocked_pending_task() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    db.insert_queue("work", "Work", 0, 0, 1, "", 2, 0, "")
        .await
        .expect("insert queue");
    insert_paused_task_in_queue(&db, "p1", "work").await;
    let mut mgr = sched_manager(&db, 8);
    mgr.load_queues().await;
    occupy_slot(&mut mgr, "occupier", 1, "work", false);

    mgr.resume_task("p1").await;
    assert_eq!(mgr.queue.pending.len(), 1, "队列已满，任务必须排队");

    mgr.update_queue(
        "work".into(),
        "Work".into(),
        0,
        0,
        2,
        String::new(),
        0,
        String::new(),
    )
    .await;
    assert!(mgr.queue.pending.is_empty(), "上限调大后应立即出队");
    assert!(mgr.runs.is_active("p1"));
    cancel_all_active(&mgr);
}

/// 把排队任务移入有空位的队列必须立即起跑。
#[tokio::test]
async fn moving_pending_task_into_free_queue_starts_it() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    for id in ["full", "free"] {
        db.insert_queue(id, id, 0, 0, 1, "", 2, 0, "")
            .await
            .expect("insert queue");
    }
    insert_paused_task_in_queue(&db, "p1", "full").await;
    let mut mgr = sched_manager(&db, 8);
    mgr.load_queues().await;
    occupy_slot(&mut mgr, "occupier", 1, "full", false);
    mgr.resume_task("p1").await;
    assert_eq!(mgr.queue.pending.len(), 1);

    assert_eq!(
        mgr.move_task_to_queue("p1".into(), "free".into()).await,
        Ok(())
    );
    assert!(mgr.queue.pending.is_empty());
    assert!(mgr.runs.is_active("p1"));
    cancel_all_active(&mgr);
}

/// 移动后补发的任务事实带着它在目标队列里的新次序；正在下载的不补发，免得进度倒跳；
/// 等自动重试的也不补发，免得「失败」被当成最终结果。
#[tokio::test]
async fn moving_a_waiting_task_publishes_its_new_order() -> Result<(), Box<dyn std::error::Error>> {
    let later = crate::model::LATER_QUEUE_ID;
    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    for (id, queue) in [
        ("first", later),
        ("moved", MAIN_QUEUE_ID),
        ("running", MAIN_QUEUE_ID),
        ("retrying", MAIN_QUEUE_ID),
    ] {
        insert_paused_task_in_queue(&db, id, queue).await;
    }
    db.reorder_queue_tasks(later, &["first".to_owned()]).await?;
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 2, sink.clone());
    mgr.load_queues().await;
    insert_placeholder_active(&mut mgr, "running", MAIN_QUEUE_ID);
    db.update_task_status("retrying", 4, "HTTP 503").await?;
    mgr.retry.schedule(
        "retrying",
        MAIN_QUEUE_ID.to_owned(),
        std::time::Duration::from_secs(60),
    );

    for id in ["moved", "running", "retrying"] {
        mgr.move_task_to_queue(id.to_owned(), later.to_owned())
            .await?;
    }
    let published: Vec<(String, String, i32)> = sink
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            EngineEvent::TaskChanged(task) => Some((
                task.task_id.clone(),
                task.queue_id.clone(),
                task.queue_order,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(published, [("moved".to_owned(), later.to_owned(), 2)]);
    cancel_all_active(&mgr);
    Ok(())
}

/// 改计划只让改过的时刻当天重新触发：没改的时刻、以及刚勾上的今天里已经过去的时刻，
/// 都不能把用户手动启动的队列停掉。
#[tokio::test]
async fn editing_a_schedule_replays_only_the_changed_time() -> Result<(), Box<dyn std::error::Error>>
{
    let later = || crate::model::LATER_QUEUE_ID.to_owned();
    let (_, today, _) = crate::download_manager::queues::schedule_now();
    let running = |mgr: &DownloadManager| mgr.queue.settings[&later()].is_running;
    // 00:00 任何时候都已经过去；23:59 只有当天最后一分钟才算过去，那时启动与否都不影响断言。
    for days in [0x7f, 0x7f & !today] {
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        let mut mgr = sched_manager(&db, 2);
        mgr.load_queues().await;
        mgr.set_queue_schedule(later(), true, String::new(), "00:00".into(), days)
            .await;
        mgr.tick_queue_schedules().await;
        mgr.start_queue(later()).await;

        mgr.set_queue_schedule(later(), true, String::new(), "00:00".into(), 0x7f)
            .await;
        mgr.tick_queue_schedules().await;
        assert!(
            running(&mgr),
            "changing the weekdays replayed a passed stop"
        );

        mgr.set_queue_schedule(later(), true, "23:59".into(), "00:00".into(), 0x7f)
            .await;
        mgr.tick_queue_schedules().await;
        assert!(
            running(&mgr),
            "changing the start time replayed a passed stop"
        );
    }

    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    let mut mgr = sched_manager(&db, 2);
    mgr.load_queues().await;
    mgr.set_queue_schedule(later(), true, String::new(), "23:59".into(), 0x7f)
        .await;
    mgr.tick_queue_schedules().await;
    mgr.start_queue(later()).await;
    mgr.set_queue_schedule(later(), true, String::new(), "00:00".into(), 0x7f)
        .await;
    mgr.tick_queue_schedules().await;
    assert!(!running(&mgr), "a changed time still takes effect today");
    Ok(())
}

/// 主队列恒运行：停止与定时（含定时 tick）都不能让它停下或暂停其中的活跃任务；
/// 其他队列照常可停。
#[tokio::test]
async fn main_queue_rejects_stop_and_schedule() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    let mut mgr = sched_manager(&db, 8);
    mgr.load_queues().await;
    occupy_slot(&mut mgr, "running", 1, MAIN_QUEUE_ID, false);

    mgr.stop_queue(MAIN_QUEUE_ID.into()).await;
    mgr.set_queue_schedule(
        MAIN_QUEUE_ID.into(),
        true,
        String::new(),
        "00:00".into(),
        0x7f,
    )
    .await;
    mgr.tick_queue_schedules().await;

    let main = &mgr.queue.settings[MAIN_QUEUE_ID];
    assert!(main.is_running && !main.schedule_enabled && main.schedule_stop.is_empty());
    assert!(mgr.runs.is_active("running"));
    let stored = db.load_all_queues().await.expect("load");
    let stored = stored
        .iter()
        .find(|queue| queue.queue_id == MAIN_QUEUE_ID)
        .expect("main row");
    assert!(stored.is_running && !stored.schedule_enabled);

    mgr.stop_queue(crate::model::LATER_QUEUE_ID.into()).await;
    mgr.start_queue(crate::model::LATER_QUEUE_ID.into()).await;
    mgr.stop_queue(crate::model::LATER_QUEUE_ID.into()).await;
    assert!(!mgr.queue.settings[crate::model::LATER_QUEUE_ID].is_running);
    cancel_all_active(&mgr);
}

/// 内部「暂停 + 立即恢复」（改分段数）必须保住槽位：旧下载器收尾时，
/// 任务自己恢复，而不是槽位被排队头部抢走、自己被挂到队尾。
#[tokio::test]
async fn changing_segments_keeps_slot_against_pending_head() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    db.update_task_status("a", 1, "").await.expect("active");
    insert_paused_task_in_queue(&db, "b", "").await;
    let mut mgr = sched_manager(&db, 1);
    let _progress_rx = mgr.take_progress_rx().expect("progress receiver");
    occupy_slot(&mut mgr, "a", 7, "", false);
    mgr.resume_task("b").await;
    assert_eq!(mgr.queue.pending.len(), 1, "b 在队列里等待唯一槽位");

    assert!(mgr.set_task_segments("b", 6).await.expect("set segments"));
    assert_eq!(
        mgr.queue.pending.iter().map(|q| q.segments).next(),
        Some(6),
        "排队项起跑时不再读库"
    );

    let updated = mgr.set_task_segments("a", 4).await.expect("set segments");
    assert!(updated);
    assert_eq!(
        mgr.queue
            .pending
            .iter()
            .map(|q| q.task_id.as_str())
            .collect::<Vec<_>>(),
        ["b"],
        "暂停-恢复期间槽位不得被排队头部提前拿走"
    );

    mgr.on_task_done(TaskDone {
        task_id: "a".to_string(),
        generation: 7,
        phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
    })
    .await;
    assert!(mgr.runs.is_active("a"), "旧下载器退出后 a 必须自己恢复");
    assert_eq!(
        mgr.queue
            .pending
            .iter()
            .map(|q| q.task_id.as_str())
            .collect::<Vec<_>>(),
        ["b"]
    );
    cancel_all_active(&mgr);
}

/// 用户暂停仍然立即把槽位让给排队头部。
#[tokio::test]
async fn user_pause_still_frees_slot_immediately() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    db.update_task_status("a", 1, "").await.expect("active");
    insert_paused_task_in_queue(&db, "b", "").await;
    let mut mgr = sched_manager(&db, 1);
    occupy_slot(&mut mgr, "a", 7, "", false);
    mgr.resume_task("b").await;
    assert_eq!(mgr.queue.pending.len(), 1);

    mgr.pause_task("a").await;
    assert!(mgr.queue.pending.is_empty());
    assert!(mgr.runs.is_active("b"));
    cancel_all_active(&mgr);
}

/// 取消 Boost 必须按暂停顺序恢复：先前活跃的先拿回槽位，
/// 其余按原顺序排队，而不是 HashSet 的随机顺序。
#[tokio::test]
async fn clear_priority_resumes_in_pause_order() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    let ids = ["t0", "t1", "t2", "t3", "t4", "t5"];
    for id in ids {
        insert_paused_task_in_queue(&db, id, "").await;
    }
    let mut mgr = sched_manager(&db, 1);
    mgr.priority_task_id = Some("boosted".into());
    for id in ids {
        mgr.record_auto_paused(id);
    }
    mgr.record_auto_paused("t3"); // 重复登记不改变顺序、不重复

    mgr.clear_priority().await;
    assert!(mgr.runs.is_active("t0"), "最先暂停的任务先拿回槽位");
    assert_eq!(
        mgr.queue
            .pending
            .iter()
            .map(|q| q.task_id.as_str())
            .collect::<Vec<_>>(),
        ["t1", "t2", "t3", "t4", "t5"]
    );
    assert!(mgr.auto_paused_ids.is_empty());
    cancel_all_active(&mgr);
}

/// 让位期间成品已落盘、只是没能记录完成：Boost 结束不得把它重下一遍。
#[tokio::test]
async fn clear_priority_skips_an_unrecorded_completion() -> Result<(), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    for id in ["finished", "failed"] {
        insert_paused_task_in_queue(&db, id, "").await;
    }
    let message = format!(
        "{}connection timed out",
        crate::net_failure::COMPLETION_NOT_RECORDED_PREFIX
    );
    db.update_task_status("finished", 4, &message).await?;
    db.update_task_status("failed", 4, "connection reset")
        .await?;
    let mut mgr = sched_manager(&db, 2);
    mgr.priority_task_id = Some("boosted".into());
    mgr.record_auto_paused("finished");
    mgr.record_auto_paused("failed");

    mgr.clear_priority().await;
    assert!(!mgr.runs.is_active("finished"));
    assert!(mgr.runs.is_active("failed"));
    cancel_all_active(&mgr);
    Ok(())
}

/// 重建连接（换全局出口 / 改线程数）暂停 Boost 目标后挂起恢复：旧 writer 收尾前若有
/// 别的任务回流触发 `reconcile_priority`，Boost 不得被当作「目标已离场」结束；
/// 用户暂停（无挂起恢复）照常结束 Boost。
#[tokio::test]
async fn reconcile_priority_keeps_boost_while_reconnect_resume_is_pending() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "yielded", "").await;
    let mut mgr = sched_manager(&db, 1);
    mgr.priority_task_id = Some("boosted".into());
    mgr.record_auto_paused("yielded");
    mgr.runs.insert_stopping(
        "boosted".into(),
        run_registry::StoppingRun {
            intent: StopIntent::Pause,
            recording: None,
            generation: 1,
            handle: None,
            notify: false,
            resume_requested: true,
            handed_off: false,
            queue_id: String::new(),
            is_bt: false,
        },
    );

    mgr.reconcile_priority().await;
    assert_eq!(mgr.priority_task_id.as_deref(), Some("boosted"));
    assert_eq!(mgr.auto_paused_ids, vec!["yielded".to_string()]);
    assert!(!mgr.runs.is_active("yielded"));

    if let Some(pending) = mgr.runs.stopping_mut("boosted") {
        pending.resume_requested = false;
    }
    mgr.reconcile_priority().await;
    assert!(
        mgr.priority_task_id.is_none(),
        "no pending resume → boost ends"
    );
    assert!(mgr.runs.is_active("yielded"));
    cancel_all_active(&mgr);
}

#[cfg(feature = "bt")]
#[test]
fn effective_upload_bps_prefers_task_then_queue_then_unlimited() {
    // 任务级 > 0 直接生效，无视队列级。
    assert_eq!(effective_upload_bps(256_000, Some(512)), 256_000);
    // 任务级未设 → 队列级 KB/s ×1024。
    assert_eq!(effective_upload_bps(0, Some(512)), 512 * 1024);
    // 两级都未设 / 队列未知 → 0（不设 torrent 级限制）。
    assert_eq!(effective_upload_bps(0, Some(0)), 0);
    assert_eq!(effective_upload_bps(0, None), 0);
    // 防御：负值一律视为未设。
    assert_eq!(effective_upload_bps(-5, Some(-3)), 0);
}

#[test]
fn schedule_edge_fires_once_per_day() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
    let queues = [sched_queue("q", false, "10:00", "", 0x7f)];
    let mut fired = HashMap::new();

    // 到点：start 边沿触发。
    let (passed, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 600);
    assert_eq!(actions, vec![("q".to_string(), true)]);
    for (k, d) in passed {
        fired.insert(k, d);
    }

    // 同日再 tick（含用户手动停止后）：同一边沿不再触发。
    let (_, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 601);
    assert!(actions.is_empty(), "an edge fires at most once per day");

    // 次日：重新触发。
    let tomorrow = today.succ_opt().unwrap();
    let (_, actions) = due_schedule_actions(queues.iter(), &fired, tomorrow, 1, 600);
    assert_eq!(actions.len(), 1, "a new day re-arms the edge");
}

/// 只改其中一个时刻，两个时刻今天都已过：较晚的那个处理过了，就不回头执行较早的。
#[test]
fn a_changed_earlier_time_does_not_override_the_handled_later_one() {
    let today = chrono::NaiveDate::default();
    for (start, stop, start_handled, now_min, action) in [
        // 20:00 启动后正在下载，把停止改为 01:00：今晚继续下载。
        ("20:00", "01:00", true, 21 * 60 + 30, None),
        // 07:00 停止后，把启动改为 02:00：白天不启动。
        ("02:00", "07:00", false, 10 * 60, None),
        // 改过的时刻更晚，照常执行。
        ("08:00", "07:00", false, 10 * 60, Some(true)),
    ] {
        let queues = [sched_queue("q", true, start, stop, 0x7f)];
        let fired = HashMap::from([(("q".to_string(), start_handled), today)]);
        let (passed, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, now_min);
        assert_eq!(
            passed,
            vec![(("q".to_string(), !start_handled), today)],
            "{start}-{stop}"
        );
        assert_eq!(
            actions.first().map(|(_, is_start)| *is_start),
            action,
            "{start}-{stop}"
        );
    }
}

#[test]
fn schedule_catchup_prefers_latest_edge() {
    // start=10:00 与 stop=11:00 都已越过（休眠唤醒补触发场景）：
    // 两个边沿都记账，但只执行时间靠后的 stop。
    let today = chrono::NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
    let queues = [sched_queue("q", true, "10:00", "11:00", 0x7f)];
    let fired = HashMap::new();
    let (passed, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 720);
    assert_eq!(passed.len(), 2, "both passed edges must be recorded");
    assert_eq!(actions, vec![("q".to_string(), false)]);
}

#[test]
fn schedule_respects_day_mask_disabled_and_future_times() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
    let fired = HashMap::new();

    // 仅周一（bit0）生效；tick 处于周四（bit3）→ 不触发。
    let queues = [sched_queue("q", false, "10:00", "", 0b000_0001)];
    let (_, actions) = due_schedule_actions(queues.iter(), &fired, today, 1 << 3, 600);
    assert!(actions.is_empty());

    // 定时未启用 → 不触发。
    let mut disabled = sched_queue("q", false, "10:00", "", 0x7f);
    disabled.schedule_enabled = false;
    let (_, actions) = due_schedule_actions([disabled].iter(), &fired, today, 1, 600);
    assert!(actions.is_empty());

    // 尚未到点 → 不触发。
    let queues = [sched_queue("q", false, "10:00", "", 0x7f)];
    let (_, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 599);
    assert!(actions.is_empty());
}

#[test]
fn schedule_tie_prefers_stop() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
    let queues = [sched_queue("q", true, "10:00", "10:00", 0x7f)];
    let fired = HashMap::new();
    let (_, actions) = due_schedule_actions(queues.iter(), &fired, today, 1, 600);
    assert_eq!(
        actions,
        vec![("q".to_string(), false)],
        "start == stop resolves to stop"
    );
}
