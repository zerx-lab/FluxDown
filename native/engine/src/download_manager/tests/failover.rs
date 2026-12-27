//! 自动重试、备用链路与失败诊断。

use super::*;

/// F041 守卫前提：取消标记不能被 `is_retriable_error` 误判为可重试。
/// 否则 `on_task_done` 会为取消任务自发 spawn 重试，绕过
/// `is_task_in_error` 守卫。此测试锁定该不变量。
#[test]
fn cancelled_marker_is_not_retriable() {
    assert!(
        !is_retriable_error(CANCELLED_ERROR_MESSAGE),
        "cancelled tasks must never be treated as retriable network errors"
    );
}

#[test]
fn auto_failover_tries_manual_system_and_direct_at_most_once() {
    use crate::route::CandidateSource::{ManualFields, System};

    let sources = [ManualFields, System];
    let mut attempts = AutoFailoverAttempts::default();
    assert_eq!(
        auto_failover_target(
            "direct",
            "download stalled for 5s",
            &sources,
            true,
            &mut attempts,
        ),
        Some(AutoFailoverTarget::Proxy(ManualFields)),
        "直连中途断流应先尝试显式手动代理"
    );
    assert_eq!(
        auto_failover_target(
            "proxy:failover:manual",
            "error decoding response body",
            &sources,
            true,
            &mut attempts,
        ),
        Some(AutoFailoverTarget::Proxy(System)),
        "手动代理失败后应继续尝试系统代理"
    );
    assert_eq!(
        auto_failover_target(
            "proxy:failover:system",
            "operation timed out",
            &sources,
            true,
            &mut attempts,
        ),
        None,
        "三条已尝试链路不得再次循环"
    );

    let mut proxy_first = AutoFailoverAttempts::default();
    assert_eq!(
        auto_failover_target(
            "proxy:cached:system",
            "connection reset",
            &sources,
            true,
            &mut proxy_first,
        ),
        Some(AutoFailoverTarget::Proxy(ManualFields)),
        "系统代理先失败时应尝试尚未使用的手动代理"
    );
    assert_eq!(
        auto_failover_target(
            "proxy:failover:manual",
            "connection reset",
            &sources,
            true,
            &mut proxy_first,
        ),
        Some(AutoFailoverTarget::Direct),
        "两个代理均失败后应回退尚未尝试的本地直连"
    );

    let mut offline = AutoFailoverAttempts::default();
    assert_eq!(
        auto_failover_target(
            "proxy:cached:system",
            "operation timed out",
            &[System],
            false,
            &mut offline,
        ),
        None,
        "整机离线且无其他代理时不得误判系统代理失效"
    );
    let mut permanent = AutoFailoverAttempts::default();
    assert_eq!(
        auto_failover_target(
            "direct",
            "HTTP 404 Not Found",
            &sources,
            true,
            &mut permanent,
        ),
        None,
        "永久 HTTP 错误不得靠换路重试"
    );
    let mut no_proxy = AutoFailoverAttempts::default();
    assert_eq!(
        auto_failover_target("direct", "connection reset", &[], true, &mut no_proxy,),
        None,
        "没有候选代理且直连已失败时保持原错误"
    );
}

#[tokio::test]
async fn auto_failover_runs_when_general_auto_retry_is_disabled() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.insert_task(
        "t-auto-failover",
        "https://example.com/release.bin",
        "release.bin",
        "",
        4,
        32 * 1024 * 1024,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task");
    db.set_task_auto_route("t-auto-failover", crate::route::DIRECT)
        .await
        .expect("set direct route");
    db.update_task_status("t-auto-failover", 4, "download stalled for 5s")
        .await
        .expect("set transport failure");

    let proxy_config = ProxyConfig {
        mode: ProxyMode::Auto,
        proxy_type: crate::proxy_config::ProxyType::Http,
        host: "127.0.0.1".to_string(),
        port: 7890,
        username: String::new(),
        password: String::new(),
        no_proxy_list: String::new(),
        rules: None,
    };
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: String::new(),
            app_data_dir: String::new(),
            data_dir: std::env::temp_dir(),
            bt_config: BtConfig::default(),
            proxy_config,
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    mgr.set_max_auto_retries(0);
    let mut retry_rx = mgr.take_retry_rx().expect("retry receiver");
    mgr.runs.insert_active(
        "t-auto-failover".to_string(),
        ActiveRun {
            awaiting_decision: false,
            hls_discard: None,
            token: CancellationToken::new(),
            generation: 7,
            handle: None,
            is_bt: false,
            queue_id: String::new(),
            site_user_agent_rules: None,
            active_identity: None,
        },
    );

    mgr.on_task_done(TaskDone {
        task_id: "t-auto-failover".to_string(),
        generation: 7,
        phase: TaskDonePhase::Finished(WorkerOutcome::Committed(None)),
    })
    .await;

    let scheduled = tokio::time::timeout(std::time::Duration::from_secs(1), retry_rx.recv())
        .await
        .expect("failover should schedule immediately");
    assert_eq!(scheduled.as_deref(), Some("t-auto-failover"));
    assert_eq!(
        mgr.retry.failover("t-auto-failover"),
        Some(AutoFailoverTarget::Proxy(
            crate::route::CandidateSource::ManualFields,
        ))
    );
    assert!(
        mgr.retry.attempt("t-auto-failover").is_none(),
        "备用链路不得消耗用户配置的通用自动重试配额"
    );
    let (selected_proxy, route, ctx) = mgr
        .auto_route_decision(
            "https://example.com/release.bin",
            "",
            false,
            Some(ForcedRoute::failover(AutoFailoverTarget::Proxy(
                crate::route::CandidateSource::ManualFields,
            ))),
        )
        .expect("auto mode should return a route decision");
    assert_eq!(selected_proxy.port, 7890);
    assert_eq!(route, crate::route::PROXY_FAILOVER_MANUAL);
    let ctx = ctx.expect("forced route keeps a single-path context for prior learning");
    assert!(
        ctx.alternates.is_empty(),
        "forced failover must stay on the one path (no probe race, no multipath)"
    );
    assert_eq!(
        ctx.start_route,
        crate::route::RoutePath::Proxy(crate::route::CandidateSource::ManualFields)
    );
}

#[test]
fn auto_takeoff_avoids_recently_failed_paths() {
    use crate::auto_proxy::PathCandidate;
    use crate::route::{CandidateSource, RoutePath};
    let path = |route, prior_bps| PathCandidate {
        route,
        config: ProxyConfig::default(),
        prior_bps,
    };
    let manual = RoutePath::Proxy(CandidateSource::ManualFields);
    let system = RoutePath::Proxy(CandidateSource::System);

    // 直连可用：代理先验须领先 1.20×（且有效样本权重 ≥ 0.85）才以代理起飞。
    let paths = [
        path(RoutePath::Direct, Some(1e6)),
        path(manual, Some(1.1e6)),
        path(system, Some(1.6e6)),
    ];
    assert_eq!(pick_auto_takeoff(&paths, &[false; 3]), 2);
    let slow_proxies = [
        path(RoutePath::Direct, Some(1e6)),
        path(manual, Some(1.1e6)),
        path(system, None),
    ];
    assert_eq!(pick_auto_takeoff(&slow_proxies, &[false; 3]), 0);
    // 领先的代理近期走不通：不以它起飞。
    assert_eq!(pick_auto_takeoff(&paths, &[false, false, true]), 0);
    // 权重不足 AUTO_START_MIN_PRIOR_WEIGHT 时即使领先 1.20× 也不盲切代理。
    assert_eq!(
        pick_auto_takeoff_weighted(&paths, &[false; 3], &[1.0, 1.0, 0.5]),
        0
    );
    assert_eq!(
        pick_auto_takeoff_weighted(&paths, &[false; 3], &[1.0, 1.0, 0.9]),
        2
    );
    // 直连近期走不通（被墙）：无先验的代理也优先于再撞一次直连，同分取
    // 候选顺序靠前者；有先验的更快代理优先。
    let cold = [
        path(RoutePath::Direct, Some(5e6)),
        path(manual, None),
        path(system, None),
    ];
    assert_eq!(pick_auto_takeoff(&cold, &[true, false, false]), 1);
    assert_eq!(pick_auto_takeoff(&cold, &[true, true, false]), 2);
    let warm = [
        path(RoutePath::Direct, None),
        path(manual, Some(1e5)),
        path(system, Some(2e6)),
    ];
    assert_eq!(pick_auto_takeoff(&warm, &[true, false, false]), 2);

    // 全部走不通：失败记录无区分度，回到先验规则。
    assert_eq!(pick_auto_takeoff(&paths, &[true; 3]), 2);
    assert_eq!(pick_auto_takeoff(&cold, &[true; 3]), 0);
}

#[cfg(feature = "plugins")]
#[tokio::test]
async fn download_failure_diagnostics_warn_then_log_terminal_result_after_callback_timeout() {
    let reason = format!(
        "could not allocate output: no space left on device\r\n\
             Authorization: Bearer fixture-auth\n\
             https://example.com/file?unusual=fixture-link\u{1b}\u{2028} {} private-tail",
        "界".repeat(200)
    );
    let (mut mgr, _retry_rx) = diagnostic_manager(&[("failed-task", &reason)]).await;
    let mut events = mgr.take_plugin_retry_rx().expect("plugin events");
    let log = FailureDiagnosticLog::default();
    let _subscriber = log.capture();

    let (release, held) = oneshot::channel::<()>();
    mgr.defer_failure_diagnostic(
        "failed-task",
        7,
        vec![
            tokio::spawn(async {}),
            tokio::spawn(async move {
                held.await.expect("release callback");
                // Like an ordinarily timed-out plugin hook, this completes
                // without a retry after its own timeout is handled.
                assert!(
                    tokio::time::timeout_at(
                        tokio::time::Instant::now(),
                        std::future::pending::<()>(),
                    )
                    .await
                    .is_err()
                );
            }),
        ],
        tokio::time::Instant::now(),
    );
    assert!(!log.text().contains("download failed"));
    mgr.handle_plugin_retry_event(next_diagnostic_event(&mut events).await)
        .await;
    let pending = log.text();
    assert!(pending.contains("WARN"), "{pending}");
    assert!(
        pending.contains("plugin retry decision pending"),
        "{pending}"
    );
    assert!(pending.contains("callback_deadline"), "{pending}");
    assert!(!pending.contains("download failed"), "{pending}");

    release.send(()).expect("callback is still alive");
    mgr.handle_plugin_retry_event(next_diagnostic_event(&mut events).await)
        .await;
    mgr.handle_plugin_retry_event(PluginRetryEvent::FailureSettled {
        task_id: "failed-task".to_owned(),
        generation: 7,
    })
    .await;
    let logs = log.text();
    let terminal: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("download failed"))
        .collect();
    assert_eq!(terminal.len(), 1, "{logs}");
    assert!(terminal[0].contains("ERROR"), "{logs}");
    assert!(terminal[0].contains("no space left on device"), "{logs}");
    assert!(terminal[0].contains("Authorization: [REDACTED]"), "{logs}");
    assert!(terminal[0].contains("[LINK REDACTED]"), "{logs}");
    assert!(terminal[0].contains('…'), "{logs}");
    for private in [
        "fixture-auth",
        "fixture-link",
        "private-tail",
        "\u{1b}",
        "\u{2028}",
    ] {
        assert!(!logs.contains(private), "{logs}");
    }
    assert_eq!(logs.lines().count(), 2, "{logs}");
    assert!(download_failure_reason(&reason).len() <= MAX_DOWNLOAD_FAILURE_REASON_BYTES);
}

#[cfg(feature = "plugins")]
#[tokio::test]
async fn download_failure_diagnostics_keep_late_plugin_retry_and_suppress_terminal_error() {
    let (mut mgr, mut retries) =
        diagnostic_manager(&[("retry-task", "server rejected probe")]).await;
    let mut events = mgr.take_plugin_retry_rx().expect("plugin events");
    let sender = mgr.plugin_retry_sender();
    let log = FailureDiagnosticLog::default();
    let _subscriber = log.capture();

    let (release, held) = oneshot::channel::<()>();
    mgr.defer_failure_diagnostic(
        "retry-task",
        9,
        vec![tokio::spawn(async move {
            held.await.expect("release callback");
            sender
                .send(PluginRetryEvent::Retry {
                    task_id: "retry-task".to_owned(),
                    delay_ms: 0,
                })
                .expect("deliver onError retry");
        })],
        tokio::time::Instant::now(),
    );
    mgr.handle_plugin_retry_event(next_diagnostic_event(&mut events).await)
        .await;
    assert!(log.text().contains("plugin retry decision pending"));
    release.send(()).expect("callback is still alive");

    for _ in 0..2 {
        mgr.handle_plugin_retry_event(next_diagnostic_event(&mut events).await)
            .await;
    }
    let task_id = tokio::time::timeout(Duration::from_secs(5), retries.recv())
        .await
        .expect("scheduled retry");
    assert_eq!(task_id.as_deref(), Some("retry-task"));
    let logs = log.text();
    assert_eq!(
        logs.matches("plugin retry decision pending").count(),
        1,
        "{logs}"
    );
    assert!(!logs.contains("download failed"), "{logs}");
}

#[tokio::test]
async fn rejected_dash_probe_schedules_automatic_retry() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "dash-probe";
    insert_paused_task_in_queue(&db, id, MAIN_QUEUE_ID).await;
    db.update_task_status(
        id,
        4,
        "HTTP status 503 Service Unavailable: retained direct-track checkpoint",
    )
    .await
    .unwrap();
    let mut manager = sched_manager(&db, 1);
    manager.set_max_auto_retries(1);
    occupy_slot(&mut manager, id, 1, MAIN_QUEUE_ID, false);

    manager
        .on_task_done(TaskDone::committed(id.into(), 1))
        .await;

    assert!(
        manager
            .retry_pending_task_ids()
            .iter()
            .any(|pending| pending == id)
    );
}

#[tokio::test]
async fn pausing_retry_pending_failed_task_stops_the_scheduled_retry() {
    let (mut mgr, mut retry_rx) = manager_with_retry_pending(&["t"]).await;
    mgr.pause_task("t").await;

    let row = mgr
        .db
        .load_task_by_id("t")
        .await
        .expect("load")
        .expect("row");
    assert_eq!(row.status, 2, "失败任务暂停后落为已暂停");
    assert!(mgr.retry_pending_task_ids().is_empty());
    // 定时器可能在暂停前已到点、消息已在通道里：宿主的守卫必须拒绝重启。
    assert!(
        !mgr.is_task_in_error("t").await,
        "到点的重试不得再拉起已暂停任务"
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3600)).await;
    tokio::task::yield_now().await;
    assert!(retry_rx.try_recv().is_err(), "暂停后定时器不得再触发");
}

#[tokio::test]
async fn pause_all_covers_retry_pending_but_keeps_terminal_failures() {
    let (mut mgr, _retry_rx) = manager_with_retry_pending(&["waiting"]).await;
    mgr.db
        .insert_task(
            "done-failing",
            "https://example.com/b.bin",
            "b.bin",
            "",
            4,
            1,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert terminal failure");
    mgr.db
        .update_task_status("done-failing", 4, "HTTP 404")
        .await
        .expect("set terminal failure");

    let mut ids = mgr.retry_pending_task_ids();
    ids.push("done-failing".to_string());
    mgr.batch_pause_all(&ids).await;

    let status = |row: Option<TaskInfo>| row.expect("row").status;
    assert_eq!(
        status(mgr.db.load_task_by_id("waiting").await.expect("load")),
        2
    );
    assert_eq!(
        status(mgr.db.load_task_by_id("done-failing").await.expect("load")),
        4,
        "全部暂停不改写不会再重试的失败任务"
    );

    // 用户显式选中则任何失败任务都可暂停。
    mgr.pause_selected(&["done-failing".to_string()]).await;
    assert_eq!(
        status(mgr.db.load_task_by_id("done-failing").await.expect("load")),
        2
    );
}

/// BUG-BT-PHANTOM-PIECES：完成前 piece 校验失败必须可自动重试——重试
/// 路径会重新 add_torrent 并触发 librqbit 全量校验,只补齐损坏 piece。
#[test]
fn bt_piece_verification_failure_is_retriable() {
    assert!(is_retriable_error(
        "BT piece verification failed: 36 bad piece(s) — data will be re-checked and re-downloaded"
    ));
}

/// R2-1 回归：轨对 resume 时轨长探测失败（dash 的 fail-loud 保留段行
/// 路径）必须可自动重试——重试会重新 resolve 拿新直链自愈；不命中
/// 白名单则任务卡 error 态等人工恢复，违背该路径的设计注释。
#[test]
fn track_probe_failure_is_retriable() {
    assert!(is_retriable_error(
        "track probe failed with 4 resumable segment row(s) retained; \
             refusing single-stream fallback that would destroy resume state"
    ));
}

/// #379 回归：磁力元数据解析超时的错误消息不能命中
/// `is_retriable_error` 关键词（如 "timeout"/"timed out"）。否则
/// 死磁力会被自动重试，每轮再烧 5 分钟并在意外时机弹出文件选择框。
#[test]
fn magnet_metadata_timeout_error_is_not_retriable() {
    let msg = "magnet metadata resolution took too long (300s) — no peers/DHT response; check trackers or network";
    assert!(
        !is_retriable_error(msg),
        "magnet metadata timeout must not trigger auto-retry"
    );
}

/// #636：5xx（含 503 Service Unavailable）在 reqwest 错误消息里必须被
/// 识别为可重试——`error_message` 落库的正是 `DownloadError::Request`
/// 的 Display，即 reqwest 固定措辞 `HTTP status server error (503 ...)`。
#[test]
fn http_503_error_message_is_retriable() {
    let msg = make_status_error_message(503);
    assert!(
        is_retriable_error(&msg),
        "503 message '{msg}' should be retriable"
    );
}

/// #636：404（资源永久不存在）与 403（服务端拒绝，另由
/// `is_server_rejection` 以降速/换链路语义处理）必须仍不可重试，避免
/// 对不存在资源或被拉黑的链接无限重试空转。
#[test]
fn http_404_and_403_error_messages_are_not_retriable() {
    let msg_404 = make_status_error_message(404);
    let msg_403 = make_status_error_message(403);
    assert!(
        !is_retriable_error(&msg_404),
        "404 message '{msg_404}' must not be retriable"
    );
    assert!(
        !is_retriable_error(&msg_403),
        "403 message '{msg_403}' must not be retriable"
    );
}

/// #636：既有关键词判定（如 "timed out"）与新增的状态码判定并存，互不
/// 挤占——回归锁定关键词分支在状态码判定接入后仍生效。
#[test]
fn existing_keyword_case_still_retriable_after_status_wiring() {
    assert!(is_retriable_error("operation timed out after 30s"));
}

/// URL 里的 eof / timeout / stalled 字样不得改变判定：永久 HTTP 错误带完整 URL，
/// 网络层错误的关键词仍要命中。
#[test]
fn url_substrings_do_not_affect_retriable_verdict() {
    assert!(!is_retriable_error(
        "request failed: HTTP status client error (404 Not Found) for url \
             (https://download.example.com/eof/timeout/stalled.bin)"
    ));
    assert!(!is_retriable_error(
        "request failed: HTTP status client error (403 Forbidden) for url \
             (https://cdn.example.com/connection-reset/file.zip)"
    ));
    assert!(is_retriable_error(
        "request failed: error sending request for url \
             (https://cdn.example.com/a.bin): connection reset by peer"
    ));
    assert!(is_retriable_error(
        "request failed: HTTP status server error (503 Service Unavailable) for url \
             (https://cdn.example.com/a.bin)"
    ));
}

#[tokio::test]
async fn offline_renewal_can_retry_after_the_failed_worker_finishes() {
    let dir = unique_filetrack_test_dir("offline_failed_worker");
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "offline-failed-worker";
    insert_task_at_status(&db, id, &dir.to_string_lossy(), "file.bin", 4).await;
    db.set_task_unattended(id).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let _progress = manager.take_progress_rx().unwrap();
    occupy_slot(&mut manager, "another-task", 0, MAIN_QUEUE_ID, false);
    occupy_slot(&mut manager, id, 7, MAIN_QUEUE_ID, false);
    let renewed_url = "https://example.com/renewed";
    let source = || {
        Some(crate::model::OfflineDeliverySource {
            url: renewed_url.into(),
            headers: HashMap::new(),
            domain: None,
        })
    };

    let outcome = manager
        .renew_offline_delivery(id, 1, source(), None)
        .await
        .unwrap();
    assert_eq!(outcome, OfflineRenewalOutcome::TaskBusy);
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.url, "http://example.com/file.bin");
    assert_eq!(task.error_message, "HTTP 403");

    manager
        .on_task_done(TaskDone::committed(id.to_owned(), 7))
        .await;
    let outcome = manager
        .renew_offline_delivery(id, 1, source(), None)
        .await
        .unwrap();
    assert_eq!(outcome, OfflineRenewalOutcome::Renewed);
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.url, renewed_url);
    assert_eq!(task.status, 0);
    db.update_task_status(id, 2, "").await.unwrap();
    let manual = "https://example.com/user-selected";
    manager.change_task_url(id, manual, None).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    assert!(db.offline_renewal_target(id).await.unwrap().is_none());
    let revision = db
        .load_task_by_id(id)
        .await
        .unwrap()
        .unwrap()
        .offline_failure_revision;
    assert!(
        manager
            .renew_offline_delivery(id, revision, source(), None)
            .await
            .is_err()
    );
    assert_eq!(db.load_task_by_id(id).await.unwrap().unwrap().url, manual);
    std::fs::remove_dir_all(dir).unwrap();
}

/// 已排程自动重试的任务视为仍占用：重试间隙既不发 drained，也不会在回流后
/// 再补一条 started。
#[tokio::test]
async fn queue_started_not_repeated_across_retry_gap() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 4, sink.clone());

    insert_placeholder_active(&mut mgr, "r", "q1");
    mgr.sync_queue_occupancy();
    // 任务失败离场、排程重试：占用由等待重试接力。
    mgr.runs.release("r");
    mgr.retry_schedule("r", "q1".to_string(), Duration::from_secs(60));
    mgr.sync_queue_occupancy();
    // 重试回流：重新进入活跃集合。
    mgr.retry.cancel("r");
    insert_placeholder_active(&mut mgr, "r", "q1");
    mgr.sync_queue_occupancy();

    let events: Vec<String> = collected_notices(&sink)
        .into_iter()
        .map(|n| n.event)
        .collect();
    assert_eq!(events, ["queue.started"]);
}

/// 批量恢复也要清掉已排程的自动重试占位，否则队列永远被算作占用。
#[tokio::test]
async fn batch_resume_clears_retry_scheduled() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    let mut mgr = sched_manager(&db, 1);
    mgr.retry_schedule("a", String::new(), Duration::from_secs(60));
    mgr.batch_resume(&["a".to_string()]).await;
    assert_eq!(mgr.retry.scheduled().count(), 0);
    cancel_all_active(&mgr);
}

/// 「等待重试」集合大小变化时上报 `RetryPendingChanged`，数值不变不重复发。
#[tokio::test]
async fn retry_pending_count_is_reported_only_on_change() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = sched_manager_with_sink(&db, 1, sink.clone());

    for id in ["a", "a", "b"] {
        mgr.retry_schedule(id, String::new(), Duration::from_secs(60));
    }
    mgr.retry_unschedule("a");
    mgr.retry_unschedule("a");
    mgr.retry_unschedule("b");

    let counts: Vec<u32> = sink
        .events()
        .iter()
        .filter_map(|event| match event {
            EngineEvent::RetryPendingChanged { count } => Some(*count),
            _ => None,
        })
        .collect();
    assert_eq!(counts, vec![1, 2, 1, 0]);
}

/// 插件 requestRetry 不得在引擎已排程自动重试时再扣一次配额、再排一次恢复。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn plugin_request_retry_defers_to_scheduled_engine_retry() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    db.update_task_status("a", 4, "connection reset")
        .await
        .expect("error");
    let mut mgr = sched_manager(&db, 1);

    mgr.retry_schedule("a", String::new(), Duration::from_secs(60));
    mgr.plugin_request_retry("a", 10_000).await;
    assert!(mgr.retry.attempt("a").is_none());

    mgr.retry.cancel("a");
    mgr.plugin_request_retry("a", 10_000).await;
    assert_eq!(mgr.retry.attempt("a"), Some(1));
    assert!(mgr.retry.is_scheduled("a"));
}

/// failed 阶段的插件重试不受 `max_auto_retries == 0` 门控，且走独立额度。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn interceptor_retry_uses_independent_quota() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    insert_paused_task_in_queue(&db, "a", "").await;
    db.update_task_status("a", 4, "HTTP 403")
        .await
        .expect("error");
    let mut mgr = sched_manager(&db, 1);
    mgr.set_max_auto_retries(0);

    // 无标记（onError requestRetry）在关闭自动重试时不排程。
    mgr.plugin_request_retry("a", 10_000).await;
    assert!(!mgr.retry.is_scheduled("a"));

    for round in 1..=INTERCEPT_RETRY_LIMIT {
        mgr.retry
            .interceptor_marks()
            .lock()
            .expect("marks")
            .insert("a".into());
        mgr.plugin_request_retry("a", 10_000).await;
        assert!(mgr.retry.is_scheduled("a"), "第 {round} 次应排程");
        assert!(
            mgr.retry
                .interceptor_marks()
                .lock()
                .expect("marks")
                .is_empty()
        );
        mgr.retry.cancel("a");
    }
    mgr.retry
        .interceptor_marks()
        .lock()
        .expect("marks")
        .insert("a".into());
    mgr.plugin_request_retry("a", 10_000).await;
    assert!(!mgr.retry.is_scheduled("a"), "额度用尽后不再排程");
    assert!(mgr.retry.attempt("a").is_none());
    assert!(!mgr.retry.consume_interceptor("a"));
}
