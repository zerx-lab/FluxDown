//! 暂停、恢复与关停。

use super::*;

#[tokio::test]
async fn full_get_fallback_interruption_requires_manual_resume() {
    const ID: &str = "interrupted-full-get";
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, ID, "").await;
    db.set_task_auto_route(ID, crate::route::DIRECT)
        .await
        .expect("set direct route");
    let cause = crate::error::DownloadError::Other("download stalled: no body bytes".into());
    let error = crate::error::DownloadError::RangeRestartFailed(Box::new(cause));
    db.update_task_status(ID, 4, &error.to_string())
        .await
        .expect("set fallback failure");

    let mut mgr = sched_manager(&db, 1);
    mgr.proxy_config = ProxyConfig {
        mode: ProxyMode::Auto,
        host: "127.0.0.1".into(),
        port: 7890,
        ..Default::default()
    };
    mgr.set_max_auto_retries(-1);
    mgr.runs.insert_active(
        ID.into(),
        ActiveRun {
            awaiting_decision: false,
            hls_discard: None,
            token: CancellationToken::new(),
            generation: 1,
            handle: None,
            is_bt: false,
            queue_id: String::new(),
            site_user_agent_rules: None,
            active_identity: None,
        },
    );
    mgr.on_task_done(TaskDone {
        task_id: ID.into(),
        generation: 1,
        phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
    })
    .await;
    assert!(mgr.retry_pending_task_ids().is_empty());
    assert!(!mgr.is_task_in_error(ID).await);

    #[cfg(feature = "plugins")]
    {
        mgr.plugin_request_retry(ID, 0).await;
        assert!(mgr.retry_pending_task_ids().is_empty());

        mgr.retry
            .interceptor_marks()
            .lock()
            .expect("marks")
            .insert(ID.into());
        mgr.plugin_request_retry(ID, 0).await;
        assert!(mgr.retry_pending_task_ids().is_empty());
    }
}

/// 因分享率达标停止做种的任务被用户手动恢复后，求值 tick 不得再按同一限制把它
/// 停回去（对齐 qBittorrent 强制继续）；用户再次停止做种即撤销豁免。
#[cfg(feature = "bt")]
#[tokio::test]
async fn manual_resume_after_ratio_stop_is_exempt_from_limits_until_stopped_again() {
    let (work, port) = bt_test_dir("resume_exempt");
    let save = work.join("save");
    std::fs::create_dir_all(&save).expect("save dir");
    let payload: Vec<u8> = (0..1024 * 1024_u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    std::fs::write(save.join("payload.bin"), &payload).expect("payload");
    let torrent = librqbit::create_torrent(
        &save.join("payload.bin"),
        librqbit::CreateTorrentOptions {
            piece_length: Some(64 * 1024),
            ..Default::default()
        },
        &librqbit::spawn_utils::BlockingSpawner::new(1),
    )
    .await
    .expect("create torrent")
    .as_bytes()
    .expect("torrent bytes");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.insert_task(
        "seed",
        "torrent-file://local",
        "payload.bin",
        &save.to_string_lossy(),
        1,
        payload.len() as i64,
        "",
        "",
        "",
        3,
    )
    .await
    .expect("insert task");
    db.save_torrent_file_bytes("seed", &torrent)
        .await
        .expect("save torrent bytes");
    // 已上传 = 一倍体积，全局分享率上限 0.5：达标停止。
    db.add_task_uploaded_bytes("seed", payload.len() as i64)
        .await
        .expect("uploaded");
    let stopped = SeedingStopReason::RatioReached;
    db.update_task_seeding_status("seed", stopped.as_i32(), stopped.message())
        .await
        .expect("mark ratio stop");

    let config = BtConfig {
        seed_ratio_limit: 0.5,
        ..bt_test_config(port)
    };
    let mut mgr = bt_test_manager(db, &work, config);
    mgr.resume_task("seed").await;
    assert!(
        mgr.db
            .list_seed_limits_exempt_ids()
            .await
            .expect("exempt ids")
            .contains("seed"),
        "manual resume of a limit-stopped seed must be exempted"
    );

    let seeding_status = |mgr: &DownloadManager| {
        let db = mgr.db.clone();
        async move {
            db.load_task_by_id("seed")
                .await
                .expect("load task")
                .expect("task row")
                .seeding_status
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while seeding_status(&mgr).await != SEEDING_STATUS_ACTIVE {
        assert!(
            std::time::Instant::now() < deadline,
            "resumed seed must become active"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    mgr.tick_seeding_evaluation().await;
    assert_eq!(
        seeding_status(&mgr).await,
        SEEDING_STATUS_ACTIVE,
        "an exempt seed must survive the limit evaluation tick"
    );

    mgr.pause_task("seed").await;
    assert_eq!(
        seeding_status(&mgr).await,
        SeedingStopReason::UserStopped.as_i32()
    );
    assert!(
        mgr.db
            .list_seed_limits_exempt_ids()
            .await
            .expect("exempt ids")
            .is_empty(),
        "stopping seeding again must clear the exemption"
    );

    mgr.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT resume exemption test directory cleanup skipped");
    }
}

/// 暂停终态必须等下载器 flush + 最终进度落库后再进入 progress_reporter。
/// 否则暂停帧会携带 3 秒周期内的旧 DB 快照，恢复时表现为百分比前跳。
#[tokio::test]
async fn pause_publishes_flushed_progress_after_matching_task_done() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "pause-flush", "/tmp", "file.bin", 1).await;
    db.update_task_total_bytes("pause-flush", 215_020_021)
        .await
        .expect("set total");
    db.update_task_progress("pause-flush", 30_000_000)
        .await
        .expect("set stale persisted progress");

    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: "/tmp".to_string(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink.clone(),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    let mut progress_rx = mgr.take_progress_rx().expect("progress receiver");
    let token = CancellationToken::new();
    let waiter = token.clone();
    let handle = tokio::spawn(async move {
        waiter.cancelled().await;
    });
    mgr.runs.insert_active(
        "pause-flush".to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            hls_discard: None,
            token,
            generation: 41,
            handle: Some(handle),
            is_bt: false,
            queue_id: String::new(),
        },
    );

    mgr.pause_task("pause-flush").await;
    assert!(
        !sink.events().iter().any(|event| matches!(
            event,
            EngineEvent::TaskProgress {
                task_id,
                status: 2,
                ..
            } if task_id == "pause-flush"
        )),
        "active pause must not publish the stale DB snapshot directly"
    );
    assert!(
        progress_rx.try_recv().is_err(),
        "progress_reporter must wait for the downloader's final flush"
    );

    db.update_task_progress("pause-flush", 31_513_021)
        .await
        .expect("persist flushed progress");
    mgr.on_task_done(TaskDone {
        task_id: "pause-flush".to_string(),
        generation: 41,
        phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
    })
    .await;

    let paused = tokio::time::timeout(std::time::Duration::from_secs(1), progress_rx.recv())
        .await
        .expect("paused progress should be published")
        .expect("progress channel should stay open");
    assert_eq!(paused.status, 2);
    assert_eq!(paused.downloaded_bytes, 31_513_021);
    assert_eq!(paused.total_bytes, 215_020_021);
}

/// 快速暂停→恢复不得在旧下载器尚未退出时启动新一代；旧世代迟到的
/// TaskDone 也不得把已经运行的新世代覆盖成 paused。
#[tokio::test]
async fn resume_waits_for_pause_flush_and_stale_done_cannot_pause_new_generation() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "pause-race", "/tmp", "file.bin", 1).await;
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: "/tmp".to_string(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink.clone(),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    let mut progress_rx = mgr.take_progress_rx().expect("progress receiver");
    let old_token = CancellationToken::new();
    let old_waiter = old_token.clone();
    let old_handle = tokio::spawn(async move {
        old_waiter.cancelled().await;
    });
    mgr.runs.insert_active(
        "pause-race".to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            hls_discard: None,
            token: old_token,
            generation: 51,
            handle: Some(old_handle),
            is_bt: false,
            queue_id: String::new(),
        },
    );

    mgr.pause_task("pause-race").await;
    mgr.resume_task("pause-race").await;
    assert!(
        !mgr.runs.is_active("pause-race"),
        "resume must be deferred until the cancelled writer exits"
    );
    assert!(
        mgr.runs
            .stopping("pause-race")
            .is_some_and(|pending| pending.resume_requested),
        "resume intent must be retained while cancellation finishes"
    );

    // Model a newer generation installed by another actor operation before
    // the old TaskDone is consumed. The stale completion must be harmless.
    let new_token = CancellationToken::new();
    let new_waiter = new_token.clone();
    let new_handle = tokio::spawn(async move {
        new_waiter.cancelled().await;
    });
    mgr.runs.insert_active(
        "pause-race".to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            hls_discard: None,
            token: new_token,
            generation: 52,
            handle: Some(new_handle),
            is_bt: false,
            queue_id: String::new(),
        },
    );
    db.update_task_status("pause-race", 1, "")
        .await
        .expect("mark newer generation active");

    mgr.on_task_done(TaskDone {
        task_id: "pause-race".to_string(),
        generation: 51,
        phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
    })
    .await;

    assert_eq!(
        mgr.runs.active("pause-race").map(|entry| entry.generation),
        Some(52),
        "stale TaskDone must not remove the newer generation"
    );
    assert!(
        progress_rx.try_recv().is_err(),
        "stale pause completion must not publish a terminal paused frame"
    );
    assert!(
        !sink.events().iter().any(|event| matches!(
            event,
            EngineEvent::TaskProgress {
                task_id,
                status: 2,
                ..
            } if task_id == "pause-race"
        )),
        "newer running generation must stay visible"
    );
}

/// worker 还在收尾（如封装录制）时，「全部暂停」的整表不能先说已暂停。
#[tokio::test]
async fn bulk_pause_shows_a_task_as_paused_only_after_its_worker_stops() {
    let (dir, db, _injector) = sqlite_fault_fixture("bulk_pause_flush").await;
    insert_task_at_status(&db, "recording", &dir.to_string_lossy(), "live.ts", 1).await;
    let sink = Arc::new(RecordingSink::new());
    let mut manager = sched_manager_with_sink(&db, 1, sink.clone());
    occupy_slot(&mut manager, "recording", 17, "", false);
    let shown = || {
        sink.events()
            .into_iter()
            .rev()
            .find_map(|event| match event {
                EngineEvent::TasksSnapshot(tasks) => tasks.first().map(|task| task.status),
                _ => None,
            })
    };

    manager.batch_pause_all(&["recording".to_owned()]).await;
    assert!(manager.runs.is_stopping("recording"));
    assert_eq!(shown(), Some(1));

    assert!(manager.runs.retire_stopping("recording", 17).is_some());
    manager.send_tasks_snapshot().await;
    assert_eq!(shown(), Some(2));
}

#[tokio::test]
async fn pause_database_failure_keeps_barrier_until_matching_done() {
    let (dir, db, injector) = sqlite_fault_fixture("pause_barrier_failure").await;
    insert_task_at_status(&db, "pause-db", &dir.to_string_lossy(), "file.bin", 1).await;
    sqlx::query("CREATE TRIGGER reject_pause BEFORE UPDATE OF status ON tasks WHEN NEW.status = 2 BEGIN SELECT RAISE(FAIL, 'pause write rejected'); END")
            .execute(&injector).await.expect("install pause write failure");
    let mut manager = sched_manager(&db, 1);
    let mut progress = manager.take_progress_rx().expect("progress receiver");
    occupy_slot(&mut manager, "pause-db", 17, "", false);

    manager.pause_task("pause-db").await;
    manager.resume_task("pause-db").await;
    assert!(!manager.runs.is_active("pause-db"));
    assert!(
        manager
            .runs
            .stopping("pause-db")
            .is_some_and(|pending| { pending.generation == 17 && pending.resume_requested })
    );
    assert_eq!(
        db.load_task_by_id("pause-db")
            .await
            .expect("load task")
            .expect("task exists")
            .status,
        1
    );
    assert!(matches!(
        progress.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    manager
        .on_task_done(TaskDone {
            task_id: "pause-db".to_string(),
            generation: 16,
            phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
        })
        .await;
    assert!(
        manager.runs.is_stopping("pause-db"),
        "a stale done must not release the cancelled writer's barrier"
    );
    let pending = manager
        .runs
        .retire_stopping("pause-db", 17)
        .expect("matching generation");
    assert!(
        manager
            .finish_pending_pause("pause-db", &pending, false)
            .await
            .resume,
        "only the matching completion may release the explicit resume intent"
    );
    assert!(!manager.runs.is_stopping("pause-db"));
    assert!(
        matches!(progress.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
        "a failed pause must not publish a false paused frame"
    );

    drop(manager);
    injector.close().await;
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning(
            "download-manager-test",
            "remove pause failure fixture",
            &error,
        );
    }
}

/// flush 窗口内「暂停→恢复→暂停」：最后一次意图是暂停，挂起的恢复请求必须撤销，
/// 否则旧 spawn 的 TaskDone 到达后任务会自己重新开始下载。
#[tokio::test]
async fn repeated_pause_cancels_pending_resume_request() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    db.update_task_status("a", 1, "").await.expect("active");
    let mut mgr = sched_manager(&db, 2);
    occupy_slot(&mut mgr, "a", 3, "", false);

    mgr.pause_task("a").await;
    mgr.resume_task("a").await;
    assert!(
        mgr.runs.stopping("a").is_some_and(|p| p.resume_requested),
        "flush 窗口内的恢复应被挂起"
    );
    mgr.pause_task("a").await;
    assert!(
        mgr.runs.stopping("a").is_some_and(|p| !p.resume_requested),
        "再次暂停必须撤销挂起的恢复请求"
    );
}

/// 重建连接 flush 窗口内的任务已离开 `active_tasks`：批量暂停、停止队列、Boost 让位都必须
/// 撤销它挂起的恢复，否则旧 writer 的 TaskDone 到达后任务又自己跑起来。
#[tokio::test]
async fn batch_pauses_cancel_pending_reconnect_resume() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    for (id, queue) in [("a", ""), ("b", "later"), ("x", ""), ("t", "")] {
        insert_paused_task_in_queue(&db, id, queue).await;
        db.update_task_status(id, 1, "").await.expect("active");
    }
    let mut mgr = sched_manager(&db, 8);
    mgr.load_queues().await;
    for (generation, (id, queue)) in [("a", ""), ("b", "later"), ("x", ""), ("t", "")]
        .into_iter()
        .enumerate()
    {
        occupy_slot(&mut mgr, id, generation as u64 + 1, queue, false);
        mgr.pause_task_for_reconnect(id).await;
        mgr.resume_task(id).await;
        assert!(mgr.runs.is_resuming(id), "{id} 应挂着重建连接的恢复");
    }

    mgr.batch_pause(&["a".to_string()]).await;
    assert!(!mgr.runs.is_resuming("a"), "批量暂停必须撤销挂起的恢复");

    mgr.stop_queue("later".to_string()).await;
    assert!(!mgr.runs.is_resuming("b"), "停止队列必须撤销挂起的恢复");

    // Boost 处于窗口内的 t：t 视为已在途（不取消 Boost），窗口内的 x 让位暂停。
    mgr.set_priority_task("t".to_string()).await.expect("boost");
    assert_eq!(mgr.priority_task_id.as_deref(), Some("t"));
    assert!(mgr.runs.is_resuming("t"));
    assert!(!mgr.runs.is_resuming("x"), "Boost 让位必须撤销挂起的恢复");
    assert!(mgr.auto_paused_ids.iter().any(|id| id == "x"));
}

/// 下载器已写入完成态、TaskDone 尚未消费时，暂停不得把成品改写成
/// paused，也不得摘掉 active 条目（完成收尾要靠它的世代匹配）。
#[tokio::test]
async fn pause_does_not_clobber_completed_task() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "done", "").await;
    db.update_task_status("done", 3, "")
        .await
        .expect("complete");
    let mut mgr = sched_manager(&db, 2);
    occupy_slot(&mut mgr, "done", 5, "", false);

    mgr.pause_task("done").await;
    assert!(mgr.runs.is_active("done"));
    assert!(mgr.runs.none_stopping());
    let row = db
        .load_task_by_id("done")
        .await
        .expect("load")
        .expect("row");
    assert_eq!(row.status, 3);
    cancel_all_active(&mgr);
}

/// #935：完成态任务的「继续」一律忽略——单任务、批量（与可恢复任务混选）都不得
/// 把它送进下载流水线（会从头重下），状态与进度保持不变；同批的暂停任务照常恢复。
#[tokio::test]
async fn resume_ignores_completed_tasks() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "done", "").await;
    db.update_task_progress("done", 1024)
        .await
        .expect("progress");
    db.update_task_status("done", 3, "")
        .await
        .expect("complete");
    insert_paused_task_in_queue(&db, "paused", "").await;
    let mut mgr = sched_manager(&db, 4);

    mgr.resume_task("done").await;
    mgr.batch_resume(&["done".to_string(), "paused".to_string()])
        .await;

    assert!(!mgr.runs.is_active("done"));
    assert!(mgr.queue.pending.iter().all(|q| q.task_id != "done"));
    let done = db
        .load_task_by_id("done")
        .await
        .expect("load")
        .expect("done row");
    assert_eq!((done.status, done.downloaded_bytes), (3, 1024));
    assert!(mgr.runs.is_active("paused"));
    cancel_all_active(&mgr);
}

/// 完成帧尚未被 actor 消费（活跃条目仍在、DB 已是 3）时恢复：保留条目让完成收尾
/// 照常进行，不得摘除后重新起飞；失败态（4）的同类残留仍按原语义摘除并重试。
#[tokio::test]
async fn resume_keeps_pending_completion_entry() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "done", "").await;
    db.update_task_status("done", 3, "")
        .await
        .expect("complete");
    insert_paused_task_in_queue(&db, "failed", "").await;
    db.update_task_status("failed", 4, "boom")
        .await
        .expect("fail");
    let mut mgr = sched_manager(&db, 4);
    occupy_slot(&mut mgr, "done", 7, "", false);
    occupy_slot(&mut mgr, "failed", 7, "", false);

    mgr.resume_task("done").await;
    mgr.batch_resume(&["done".to_string()]).await;
    mgr.resume_task("failed").await;

    assert_eq!(mgr.runs.active("done").map(|e| e.generation), Some(7));
    let failed_generation = mgr.runs.active("failed").map(|e| e.generation);
    assert!(failed_generation.is_some_and(|generation| generation != 7));
    cancel_all_active(&mgr);
}

/// resolve 窗口内插件被卸载（DB 绑定已清）：Resume 再入留下的 `resume_applied` 条目
/// 必须被 `do_resume_task` 取走（按原始链接继续），不能滞留到下一次 resume 被误用。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn resume_applied_is_consumed_when_binding_was_cleared() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    let mut mgr = sched_manager(&db, 1);
    mgr.resume_applied.insert(
        "a".to_string(),
        crate::plugin::ResolveResult {
            url: "http://127.0.0.1:1/stale-resolved.bin".to_string(),
            ..Default::default()
        },
    );

    mgr.do_resume_task("a").await;

    assert!(
        !mgr.resume_applied.contains_key("a"),
        "a re-entry result must never outlive the resume that consumed it"
    );
    cancel_all_active(&mgr);
}

/// 启动恢复只拉起启动矫正时被复位的任务：用户手动暂停的不动，
/// 开关关闭时完全不恢复。
#[tokio::test]
async fn auto_resume_on_start_resumes_only_reset_tasks() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "was_active", "").await;
    db.update_task_status("was_active", 1, "")
        .await
        .expect("status");
    insert_paused_task_in_queue(&db, "manual_paused", "").await;

    let ids = db.reset_incomplete_tasks_to_paused().await.expect("reset");
    assert_eq!(ids, vec!["was_active".to_string()]);

    let mut mgr = sched_manager(&db, 4);
    mgr.load_queues().await;
    mgr.auto_resume_on_start(ids.clone()).await;
    assert!(mgr.runs.is_idle(), "开关默认关闭：不恢复");

    db.set_config("auto_resume_on_start", "true")
        .await
        .expect("config");
    mgr.auto_resume_on_start(ids).await;
    assert!(mgr.runs.is_active("was_active"));
    assert!(!mgr.runs.is_active("manual_paused"));
    cancel_all_active(&mgr);
}

/// 批量事件契约：批量恢复/暂停 N 个排队任务 = 常数条事件
/// （1 × QueuePositionsChanged + 1 × TasksSnapshot），零逐任务
/// TaskProgress；状态经批量 SQL 落库（恢复排队 → 0，暂停 → 2）。
#[tokio::test]
async fn batch_resume_and_pause_emit_constant_event_count() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    for id in ["q1", "q2", "q3"] {
        insert_task_at_status(&db, id, "/tmp", "f.bin", 2).await;
    }
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: "/tmp".to_string(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink.clone(),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    // 占满唯一并发槽：三个任务全部走排队分支，不触发真实下载。
    mgr.runs.insert_active(
        "occupier".to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            hls_discard: None,
            token: CancellationToken::new(),
            generation: 0,
            handle: None,
            is_bt: false,
            queue_id: String::new(),
        },
    );

    let count = |events: &[EngineEvent]| {
        let progress = events
            .iter()
            .filter(|e| matches!(e, EngineEvent::TaskProgress { .. }))
            .count();
        let positions = events
            .iter()
            .filter(|e| matches!(e, EngineEvent::QueuePositionsChanged(_)))
            .count();
        let snapshots = events
            .iter()
            .filter(|e| matches!(e, EngineEvent::TasksSnapshot(_)))
            .count();
        (progress, positions, snapshots)
    };

    let ids: Vec<String> = ["q1", "q2", "q3"].iter().map(|s| s.to_string()).collect();
    mgr.batch_resume(&ids).await;

    let (progress, positions, snapshots) = count(&sink.events());
    assert_eq!(progress, 0, "批量恢复不得逐任务发 TaskProgress");
    assert_eq!(positions, 1, "批量恢复只广播一次队列位置");
    assert_eq!(snapshots, 1, "批量恢复只广播一次任务快照");
    assert_eq!(mgr.queue.pending.len(), 3);
    for id in ["q1", "q2", "q3"] {
        let t = db.load_task_by_id(id).await.expect("load").expect("task");
        assert_eq!(t.status, 0, "排队任务必须批量持久化为 pending");
    }

    // 批量暂停：同样常数条事件，排队任务全部摘除并落库 paused。
    mgr.batch_pause(&ids).await;

    let (progress, positions, snapshots) = count(&sink.events());
    assert_eq!(progress, 0, "批量暂停排队任务不得逐任务发 TaskProgress");
    assert_eq!(positions, 2, "批量暂停只追加一次队列位置广播");
    assert_eq!(snapshots, 2, "批量暂停只追加一次任务快照");
    assert!(mgr.queue.pending.is_empty());
    for id in ["q1", "q2", "q3"] {
        let t = db.load_task_by_id(id).await.expect("load").expect("task");
        assert_eq!(t.status, 2, "排队任务必须批量持久化为 paused");
    }
}

#[tokio::test]
async fn moving_task_with_unresolved_journal_blocks_manual_resume() {
    let dir = FiletrackTestDir::new("unresolved_move");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    insert_task_at_status(&db, "paused", dir.0.to_str().unwrap(), "partial.bin", 2).await;
    let key = crate::task_edit::storage::MovePlan::journal_key("paused");
    db.set_config(&key, "unresolved").await.unwrap();
    manager.resume_task_inner("paused").await;
    assert!(!manager.runs.is_active("paused"));
    assert_eq!(
        db.load_task_by_id("paused").await.unwrap().unwrap().status,
        2
    );
    assert_eq!(
        db.get_config(&key).await.unwrap().as_deref(),
        Some("unresolved")
    );
}

/// 上次改目录没收拾完：批量恢复、改名、清除文件、重下都不能动文件；后台比对结束后补上恢复。
#[tokio::test]
async fn an_unresolved_journal_blocks_every_file_operation()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = FiletrackTestDir::new("unresolved_move_gates");
    let save_dir = dir.0.to_str().ok_or("non-UTF-8 directory")?;
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    insert_task_at_status(&db, "paused", save_dir, "partial.bin", 2).await;
    insert_task_at_status(&db, "done", save_dir, "done.bin", 3).await;
    std::fs::write(dir.0.join("done.bin"), b"done")?;
    let key = crate::task_edit::storage::MovePlan::journal_key;
    for id in ["paused", "done"] {
        db.set_config(&key(id), "unresolved").await?;
    }

    manager.batch_resume(&["paused".to_owned()]).await;
    assert!(!manager.runs.is_active("paused"));
    assert!(manager.edit_resumes.is_empty());
    for id in ["paused", "done"] {
        assert_eq!(
            manager.rename_task(id, "other.bin").await,
            Err("edit-busy".to_owned())
        );
    }
    assert!(manager.clear_task_file("done").await.is_err());
    assert!(manager.try_restart_missing_task_file("done").await.is_err());
    assert_eq!(std::fs::read(dir.0.join("done.bin"))?, b"done");

    let comparing = manager
        .relocation_jobs
        .begin("paused")
        .ok_or("job already running")?;
    manager.batch_resume(&["paused".to_owned()]).await;
    assert!(!manager.runs.is_active("paused"));
    drop(comparing);
    db.delete_config(&key("paused")).await?;
    manager.on_relocation_settled("paused").await;
    assert!(manager.runs.is_active("paused"));
    manager.shutdown().await;
    Ok(())
}

/// 轮到排队任务时不能去写正在搬的文件：改目录期间原位等待，改完启动；日志没收拾完则落回暂停。
#[tokio::test]
async fn a_queued_task_does_not_start_while_its_files_are_moving()
-> Result<(), Box<dyn std::error::Error>> {
    for editing in [true, false] {
        let dir = FiletrackTestDir::new("queued_move_gate");
        let save_dir = dir.0.to_str().ok_or("non-UTF-8 directory")?;
        let db = Db::connect("sqlite::memory:").await?;
        let mut manager = sched_manager(&db, 1);
        insert_task_at_status(&db, "queued", save_dir, "partial.bin", 2).await;
        occupy_slot(&mut manager, "other", 1, "", false);
        manager.batch_resume(&["queued".to_owned()]).await;
        assert_eq!(manager.queue.pending.len(), 1);

        let key = crate::task_edit::storage::MovePlan::journal_key("queued");
        let edit = editing.then(|| manager.edit_jobs.begin("queued")).flatten();
        if !editing {
            db.set_config(&key, "unresolved").await?;
        }
        manager.runs.release("other");
        manager.drain_queue().await;
        assert!(!manager.runs.is_active("queued"));
        assert!(manager.edit_resumes.is_empty());
        assert_eq!(manager.queue.pending.is_empty(), !editing);
        let task = db.load_task_by_id("queued").await?.ok_or("task row")?;
        assert_eq!(task.status, if editing { 0 } else { 2 });
        drop(edit);
        manager.drain_queue().await;
        assert_eq!(manager.runs.is_active("queued"), editing);
        manager.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn moving_paused_dash_audio_preserves_final_video_and_checkpoint() {
    let dir = FiletrackTestDir::new("paused_dash_move");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    insert_task_at_status(&db, "pair", dir.0.to_str().unwrap(), "movie.mp4", 2).await;
    let audio = "movie.audio.m4a.fdownloading";
    db.record_audio_partial("pair", audio).await.unwrap();
    db.update_task_progress("pair", 7).await.unwrap();
    db.insert_segments("pair", &[(0, 0, 9)]).await.unwrap();
    db.update_segment_progress("pair", 0, 2).await.unwrap();
    std::fs::write(dir.0.join("movie.mp4"), b"video").unwrap();
    std::fs::write(dir.0.join(audio), b"au").unwrap();
    let to = dir.0.join("moved");
    let patch = crate::task_edit::storage_move(&db, "pair", to.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let TaskEditStep::Started(job) = manager.begin_task_edit(patch).await.unwrap() else {
        panic!("paused track pair must relocate");
    };
    manager.finish_task_edit(job.await).await.unwrap();
    assert_eq!(std::fs::read(to.join("movie.mp4")).unwrap(), b"video");
    assert_eq!(std::fs::read(to.join(audio)).unwrap(), b"au");
    assert_eq!(
        db.load_segments("pair").await.unwrap()[0].downloaded_bytes,
        2
    );
}

#[tokio::test]
async fn paused_pair_relocation_preserves_audio_and_rebinds_the_video_checkpoint() {
    assert_paused_pair_path_edit_preserves_checkpoint(true).await;
}

#[tokio::test]
async fn hls_terminal_progress_publishes_unsampled_checkpoint_before_resume() {
    for terminal in [2, 4] {
        let db = Db::connect("sqlite::memory:")
            .await
            .expect("connect mem db");
        let sink = Arc::new(RecordingSink::new());
        let (tx, rx) = mpsc::channel(8);
        let runtime = |written| TaskRuntime {
            task_id: "vod".into(),
            sampled_at_ms: 1,
            sample_sequence: crate::transfer_activity::next_sample_sequence(),
            active_transfers: Some(0),
            connected_peers: None,
            parallelism_limit: Some(1),
            total_bytes: 0,
            segments: Vec::new(),
            hls_fragments: Some((written, 4)),
            source_bytes: None,
            ..Default::default()
        };
        for update in [
            ProgressUpdate {
                status: 1,
                runtime: Some(runtime(1)),
                ..Default::default()
            },
            ProgressUpdate {
                runtime: Some(runtime(2)),
                cache_runtime_only: true,
                ..Default::default()
            },
            ProgressUpdate {
                status: terminal,
                ..Default::default()
            },
            ProgressUpdate {
                status: 1,
                runtime: Some(runtime(2)),
                ..Default::default()
            },
        ] {
            tx.send(ProgressUpdate {
                task_id: "vod".into(),
                ..update
            })
            .await
            .expect("enqueue progress");
        }
        drop(tx);
        progress_reporter(rx, db, sink.clone()).await;

        let mut status = 0;
        let frames: Vec<_> = sink
            .events()
            .into_iter()
            .filter_map(|event| match event {
                EngineEvent::TaskProgress { status: next, .. } => {
                    status = next;
                    None
                }
                EngineEvent::TaskRuntimeChanged(runtime) => Some((status, runtime.hls_fragments)),
                _ => None,
            })
            .collect();
        assert_eq!(progress_statuses(&sink), [1, terminal, 1]);
        assert_eq!(
            frames,
            [
                (1, Some((1, 4))),
                (terminal, Some((2, 4))),
                (1, Some((2, 4)))
            ]
        );
    }
}
