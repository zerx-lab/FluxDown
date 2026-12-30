//! BT 会话与任务级设置。

use super::*;

#[test]
fn resolve_bt_custom_name_ignores_unsanitized_dn_echo_and_sanitizes_custom() {
    let raw_dn = "Resident Evil Requiem: Deluxe Edition (Build 22277314 + 3 DLCs/Bonuses, MULTi14) [FitGirl Repack, Selective Download - from 55 GB]";
    let dn_echo = crate::naming::sanitize_filename(raw_dn);

    // #1349：外部入口把未清洗的 magnet dn 原样传进 file_name，清洗后与 dn_echo
    // 一致，必须判定为「未改名」返回空串，绝不误存为 bt_custom_name。
    assert_eq!(resolve_bt_custom_name(raw_dn, &dn_echo), "");
    assert_eq!(resolve_bt_custom_name(&dn_echo, &dn_echo), "");

    // 用户确实显式改名且含 Windows 非法字符时，落库前清洗为单段合法名。
    assert_eq!(
        resolve_bt_custom_name("My:Custom/Pack?", &dn_echo),
        "My_Custom_Pack_"
    );
    assert_eq!(resolve_bt_custom_name("CON", ""), "_CON");

    // 路径穿越 / 绝对路径依然被拒绝。
    assert_eq!(resolve_bt_custom_name("../escape", ""), "");
    assert_eq!(resolve_bt_custom_name(".", ""), "");
    #[cfg(unix)]
    assert_eq!(resolve_bt_custom_name("/etc/passwd", ""), "");
}

/// 设置里的选片方式默认值（按顺序下载 / 先下载首尾文件块）只作用于此后新建的 BT
/// 任务：HTTP 任务不带，改回默认后新建的 BT 任务不带，已建任务不随设置变化。
#[cfg(feature = "bt")]
#[tokio::test]
async fn piece_picking_defaults_apply_to_new_bt_tasks_only() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let temp_dir = std::env::temp_dir();
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: temp_dir.to_string_lossy().into_owned(),
            app_data_dir: temp_dir.to_string_lossy().into_owned(),
            data_dir: temp_dir.clone(),
            bt_config: BtConfig {
                enabled: true,
                sequential: true,
                first_last_pieces_first: true,
                ..Default::default()
            },
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    let spec = |url: &str| NewTaskSpec {
        url: url.to_string(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        start_paused: true,
        ..Default::default()
    };
    let magnet = |hash: &str| format!("magnet:?xt=urn:btih:{hash}&dn=test");

    let bt_on = mgr
        .create_task(spec(&magnet("da39a3ee5e6b4b0d3255bfef95601890afd80709")))
        .await
        .expect("BT task");
    let http = mgr
        .create_task(spec("https://example.com/file.zip"))
        .await
        .expect("HTTP task");
    mgr.set_bt_config(BtConfig {
        enabled: true,
        ..Default::default()
    });
    let bt_off = mgr
        .create_task(spec(&magnet("0123456789abcdef0123456789abcdef01234567")))
        .await
        .expect("BT task");

    let db = &mgr.db;
    let picking = async |id: String| {
        let task = db
            .load_task_by_id(&id)
            .await
            .expect("load task")
            .expect("task exists");
        (task.bt_sequential, task.bt_first_last_pieces_first)
    };
    assert_eq!(
        picking(bt_on).await,
        (true, true),
        "new BT task takes the defaults"
    );
    assert_eq!(
        picking(http).await,
        (false, false),
        "HTTP tasks never carry them"
    );
    assert_eq!(
        picking(bt_off).await,
        (false, false),
        "the settings only affect later tasks"
    );
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_disabled_setting_rejects_task_creation_and_session() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let temp_dir = std::env::temp_dir();
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: temp_dir.to_string_lossy().into_owned(),
            app_data_dir: temp_dir.to_string_lossy().into_owned(),
            data_dir: temp_dir.clone(),
            bt_config: BtConfig {
                enabled: false,
                ..Default::default()
            },
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    // 1. ensure_bt_session must fail with clear message
    let err = mgr.ensure_bt_session().await.expect_err("must fail");
    assert!(
        err.to_string()
            .contains("BitTorrent is disabled in settings"),
        "expected disabled message, got {err:?}"
    );

    // 2. create_task for magnet URL must be rejected
    let magnet_spec = NewTaskSpec {
        url: "magnet:?xt=urn:btih:da39a3ee5e6b4b0d3255bfef95601890afd80709&dn=test".to_string(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    assert!(
        mgr.create_task(magnet_spec).await.is_none(),
        "magnet task creation must be rejected when BT is disabled"
    );

    // 3. create_task with raw torrent bytes must also be rejected
    let torrent_bytes_spec = NewTaskSpec {
        url: String::new(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        torrent_file_bytes: vec![1, 2, 3],
        ..Default::default()
    };
    assert!(
        mgr.create_task(torrent_bytes_spec).await.is_none(),
        "torrent file task creation must be rejected when BT is disabled"
    );

    // 4. HTTP task must still be accepted even when BT is disabled
    let http_spec = NewTaskSpec {
        url: "https://example.com/file.zip".to_string(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        start_paused: true,
        ..Default::default()
    };
    assert!(
        mgr.create_task(http_spec).await.is_some(),
        "HTTP task creation must proceed normally when BT is disabled"
    );

    // 5. Enabling BT allows session creation and task creation
    mgr.set_bt_config(BtConfig {
        enabled: true,
        ..Default::default()
    });
    let magnet_spec_enabled = NewTaskSpec {
        url: "magnet:?xt=urn:btih:da39a3ee5e6b4b0d3255bfef95601890afd80709&dn=test".to_string(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        start_paused: true,
        ..Default::default()
    };
    let bt_task_id = mgr
        .create_task(magnet_spec_enabled)
        .await
        .expect("magnet task creation must be accepted when BT is enabled");
    let initial_task = mgr
        .db
        .load_task_by_id(&bt_task_id)
        .await
        .expect("load task")
        .expect("task exists");
    assert_eq!(initial_task.status, 2, "task is created paused");

    // 6. When BT is disabled again, resume_task must leave the task paused rather than failing it
    mgr.set_bt_config(BtConfig {
        enabled: false,
        ..Default::default()
    });

    mgr.resume_task(&bt_task_id).await;
    assert!(
        !mgr.runs.is_active(&bt_task_id),
        "BT task must not be spawned in active_tasks when BT is disabled"
    );
    let loaded = mgr
        .db
        .load_task_by_id(&bt_task_id)
        .await
        .expect("load task")
        .expect("task exists");
    assert_eq!(
        loaded.status, 2,
        "BT task must remain paused (status 2) instead of mutating to failed (status 4)"
    );

    // 7. auto_resume_on_start must skip BT tasks when BT is disabled
    mgr.db
        .set_config("auto_resume_on_start", "true")
        .await
        .expect("set config");
    mgr.auto_resume_on_start(vec![bt_task_id.clone()]).await;
    assert!(
        !mgr.runs.is_active(&bt_task_id),
        "auto_resume_on_start must skip BT task when BT is disabled"
    );
}

/// 编译期没有 BT 后端（`--no-default-features`，如 iOS 商店构建）：即使配置显式
/// `enabled: true`，magnet / 种子字节任务也必须被明确拒绝且不落库，会话初始化返回
/// 同一通用文案；HTTP 任务不受影响。
#[cfg(not(feature = "bt"))]
#[tokio::test]
async fn without_bt_backend_rejects_magnet_and_torrent_tasks_even_if_enabled() {
    const MAGNET: &str = "magnet:?xt=urn:btih:da39a3ee5e6b4b0d3255bfef95601890afd80709&dn=t";
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let temp_dir = std::env::temp_dir();
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: temp_dir.to_string_lossy().into_owned(),
            app_data_dir: temp_dir.to_string_lossy().into_owned(),
            data_dir: temp_dir.clone(),
            bt_config: BtConfig {
                enabled: true,
                ..Default::default()
            },
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    // 配置声称启用也不能让一个不存在的后端“生效”（构造与热更新两条入口）。
    assert!(!mgr.bt_config.enabled, "构造入口必须归一化为禁用");
    mgr.set_bt_config(BtConfig {
        enabled: true,
        ..Default::default()
    });
    assert!(!mgr.bt_config.enabled, "热更新入口必须归一化为禁用");

    let err = mgr
        .ensure_bt_session()
        .await
        .expect_err("no BT backend: session init must fail");
    assert_eq!(err.to_string(), UNSUPPORTED_PROTOCOL_MESSAGE);

    assert!(mgr.rejects_new_bt_task(MAGNET, &[]));
    assert!(mgr.rejects_new_bt_task("", &[1, 2, 3]));
    assert!(!mgr.rejects_new_bt_task("https://example.com/f.zip", &[]));
    assert_eq!(
        CreateRejection::BtDisabled.to_string(),
        UNSUPPORTED_PROTOCOL_MESSAGE
    );

    let magnet = NewTaskSpec {
        url: MAGNET.to_string(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        start_paused: true,
        ..Default::default()
    };
    assert!(
        mgr.create_task(magnet).await.is_none(),
        "magnet 任务必须被拒绝"
    );
    let torrent_bytes = NewTaskSpec {
        url: String::new(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        torrent_file_bytes: vec![1, 2, 3],
        ..Default::default()
    };
    assert!(
        mgr.create_task(torrent_bytes).await.is_none(),
        "种子字节任务必须被拒绝"
    );
    assert!(
        mgr.db
            .load_all_tasks()
            .await
            .expect("load tasks")
            .is_empty(),
        "被拒绝的 BT 任务不得落库"
    );

    let http = NewTaskSpec {
        url: "https://example.com/file.zip".to_string(),
        save_dir: temp_dir.to_string_lossy().into_owned(),
        start_paused: true,
        ..Default::default()
    };
    assert!(
        mgr.create_task(http).await.is_some(),
        "HTTP 任务不受 BT 后端缺失影响"
    );
}

/// BT 禁用后排队 / 恢复路径：BT 任务不得停在「等待/下载中」假象，也不得被置失败；
/// 预检接口须能识别被拒的 BT 任务，供 daemon 向客户端回报原因。
#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_disabled_parks_queued_and_resumed_bt_tasks_and_reports_rejections() {
    const MAGNET: &str = "magnet:?xt=urn:btih:da39a3ee5e6b4b0d3255bfef95601890afd80709&dn=t";
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let temp_dir = std::env::temp_dir();
    let save_dir = temp_dir.to_string_lossy().into_owned();
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.clone(),
            app_data_dir: save_dir.clone(),
            data_dir: temp_dir.clone(),
            bt_config: BtConfig {
                enabled: false,
                ..Default::default()
            },
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink.clone(),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    for id in [
        "bt-queued",
        "bt-swept",
        "bt-stuck",
        "bt-paused",
        "bt-failed",
    ] {
        mgr.db
            .insert_task(id, MAGNET, "t", &save_dir, 1, 0, "", "", "", 0)
            .await
            .expect("insert BT task");
    }
    insert_task_at_status(&mgr.db, "http-paused", &save_dir, "f.bin", 2).await;
    mgr.db
        .update_task_status("bt-stuck", 1, "")
        .await
        .expect("mark stuck");
    mgr.db
        .update_task_status("bt-paused", 2, "")
        .await
        .expect("mark paused");
    mgr.db
        .update_task_status("bt-failed", 4, "boom")
        .await
        .expect("mark failed");

    let queued_bt = |task_id: &str| QueuedTask {
        task_id: task_id.to_string(),
        url: MAGNET.to_string(),
        save_dir: save_dir.clone(),
        file_name: String::new(),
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
        resolver_plugin_id: String::new(),
        resolved: false,
        range_supported: false,
        resolver_item: String::new(),
        source_url: String::new(),
        resolver_patch: None,
    };
    let status_of = |db: &Db, id: &str| {
        let db = db.clone();
        let id = id.to_string();
        async move {
            db.load_task_by_id(&id)
                .await
                .expect("load task")
                .expect("task exists")
                .status
        }
    };

    // 预检：新建 BT 任务与恢复 BT 任务的拒绝判定。
    assert!(mgr.rejects_new_bt_task(MAGNET, &[]));
    assert!(mgr.rejects_new_bt_task("", &[1, 2, 3]));
    assert!(!mgr.rejects_new_bt_task("https://example.com/f.zip", &[]));
    let ids: Vec<String> = ["bt-stuck", "http-paused", "bt-paused"]
        .iter()
        .map(ToString::to_string)
        .collect();
    let mut rejected = mgr
        .bt_disabled_resume_rejections(&ids)
        .await
        .expect("load rejections");
    rejected.sort();
    assert_eq!(rejected, ["bt-paused", "bt-stuck"]);

    // 排队中的 BT 项：drain 时落回暂停，而不是启动后被置失败(4)。
    mgr.queue.pending.push_back(queued_bt("bt-queued"));
    mgr.drain_queue().await;
    assert!(mgr.queue.pending.is_empty(), "BT item must leave the queue");
    assert!(!mgr.runs.is_active("bt-queued"));
    assert_eq!(status_of(&mgr.db, "bt-queued").await, 2);
    assert!(
        sink.events().iter().any(|event| matches!(
            event,
            EngineEvent::TaskProgress { task_id, status: 2, .. } if task_id == "bt-queued"
        )),
        "parking must broadcast the paused state"
    );

    // 禁用生效时的即时清扫（无 BT 会话也要执行）。
    mgr.queue.pending.push_back(queued_bt("bt-swept"));
    mgr.invalidate_bt_session().await;
    settle_bt_rebuild(&mut mgr).await;
    assert!(mgr.queue.pending.is_empty());
    assert_eq!(status_of(&mgr.db, "bt-swept").await, 2);

    // 恢复：停在「下载中」假象的任务落回暂停；暂停 / 失败任务保持原状。
    for id in ["bt-stuck", "bt-paused", "bt-failed"] {
        mgr.resume_task(id).await;
        assert!(!mgr.runs.is_active(id), "{id} must not spawn");
    }
    assert_eq!(status_of(&mgr.db, "bt-stuck").await, 2);
    assert_eq!(status_of(&mgr.db, "bt-paused").await, 2);
    assert_eq!(status_of(&mgr.db, "bt-failed").await, 4);

    // 重新启用后预检不再拒绝。
    mgr.set_bt_config(BtConfig {
        enabled: true,
        ..Default::default()
    });
    assert!(!mgr.rejects_new_bt_task(MAGNET, &[]));
    assert!(
        mgr.bt_disabled_resume_rejections(&ids)
            .await
            .expect("load rejections")
            .is_empty()
    );
}

/// 禁用 BT 必须释放已建立的真实会话（关闭监听、停止做种），而不只是拒绝新任务；
/// 重新创建需等再次启用。
#[cfg(feature = "bt")]
#[tokio::test]
async fn disabling_bt_releases_live_session_and_blocks_recreation() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let work = std::env::temp_dir().join(format!(
        "fluxdown_bt_disable_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).expect("create work dir");
    let port = std::net::TcpListener::bind(("0.0.0.0", 0))
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port();
    let enabled_config = BtConfig {
        enabled: true,
        enable_dht: false,
        enable_upnp: false,
        port_start: port,
        port_end: port,
        ..Default::default()
    };
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: work.to_string_lossy().into_owned(),
            app_data_dir: work.to_string_lossy().into_owned(),
            data_dir: work.clone(),
            bt_config: enabled_config.clone(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    mgr.ensure_bt_session()
        .await
        .expect("enabled BT must create a session");
    assert!(mgr.bt_session.is_some(), "live session must exist");

    mgr.set_bt_config(BtConfig {
        enabled: false,
        ..enabled_config
    });
    mgr.invalidate_bt_session().await;
    settle_bt_rebuild(&mut mgr).await;
    assert!(
        mgr.bt_session.is_none(),
        "disabling BT must release the live session"
    );
    let err = mgr
        .ensure_bt_session()
        .await
        .expect_err("disabled BT must not recreate the session");
    assert!(
        err.to_string()
            .contains("BitTorrent is disabled in settings"),
        "expected disabled message, got {err:?}"
    );
    assert!(mgr.bt_session.is_none(), "no session after refused ensure");

    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT disable test directory cleanup skipped");
    }
}

/// #885：宿主可以不设上限地等文件选择。对话框打开时暂停必须及时生效——下载器
/// 放弃询问并退出（TaskDone），随后发出暂停帧；否则任务停在「准备中」、恢复被挡住。
#[cfg(feature = "bt")]
#[tokio::test]
async fn pause_during_unanswered_bt_file_selection_finishes_task() {
    let (work, port) = bt_test_dir("pause_during_selection");
    let content = work.join("pair");
    std::fs::create_dir_all(&content).expect("torrent content");
    for index in 0..2u8 {
        std::fs::write(
            content.join(format!("file-{index}.bin")),
            vec![index.wrapping_add(7); 32 * 1024],
        )
        .expect("torrent source file");
    }
    let torrent = librqbit::create_torrent(
        &content,
        librqbit::CreateTorrentOptions {
            name: Some("pair"),
            piece_length: Some(16 * 1024),
            ..Default::default()
        },
        &librqbit::spawn_utils::BlockingSpawner::new(1),
    )
    .await
    .expect("create torrent")
    .as_bytes()
    .expect("torrent bytes");
    let save = work.join("save");
    std::fs::create_dir_all(&save).expect("save dir");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let selector = Arc::new(NeverAnsweringSelection::default());
    let mut mgr = DownloadManager::new(
        db,
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: work.to_string_lossy().into_owned(),
            app_data_dir: work.to_string_lossy().into_owned(),
            data_dir: work.clone(),
            bt_config: bt_test_config(port),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(RecordingSink::new()),
        selector.clone(),
    )
    .expect("construct manager");
    let mut progress_rx = mgr.take_progress_rx().expect("progress receiver");
    let mut done_rx = mgr.take_done_rx().expect("done receiver");
    let task_id = mgr
        .create_task(NewTaskSpec {
            save_dir: save.to_string_lossy().into_owned(),
            torrent_file_bytes: torrent.to_vec(),
            ..Default::default()
        })
        .await
        .expect("create torrent task");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        selector.asked.notified(),
    )
    .await
    .expect("file selection must be requested");

    mgr.pause_task(&task_id).await;
    let status_after_pause = mgr
        .db
        .load_task_by_id(&task_id)
        .await
        .expect("load task after pause")
        .expect("task row after pause")
        .status;
    assert_eq!(
        status_after_pause,
        2,
        "pause did not persist: active={}, pending={}",
        mgr.runs.is_active(&task_id),
        mgr.runs.is_stopping(&task_id)
    );
    let done = loop {
        let done = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx.recv())
            .await
            .expect("paused downloader must finish while the dialog is unanswered")
            .expect("done channel open");
        if done.task_id == task_id && matches!(done.phase, TaskDonePhase::Finished(_)) {
            break done;
        }
    };
    assert!(
        selector.withdrawn.load(std::sync::atomic::Ordering::SeqCst),
        "the unanswered request must be dropped so the host withdraws it"
    );
    mgr.on_task_done(done).await;

    let task_after_done = mgr
        .db
        .load_task_by_id(&task_id)
        .await
        .expect("load task after done")
        .expect("task row after done");
    assert_eq!(
        task_after_done.status, 2,
        "pause must remain persisted after worker completion: {:?}",
        task_after_done.error_message
    );

    let mut paused_frames = 0;
    while let Ok(update) = progress_rx.try_recv() {
        if update.task_id == task_id && update.status == 2 {
            paused_frames += 1;
        }
    }
    assert!(paused_frames > 0, "a paused frame must follow the pause");
    let task = mgr
        .db
        .load_task_by_id(&task_id)
        .await
        .expect("load task")
        .expect("task row");
    assert_eq!(task.status, 2);
    assert_eq!(
        mgr.db
            .load_bt_selected_files(&task_id)
            .await
            .expect("selection row"),
        None,
        "unanswered selection is asked again on resume"
    );

    mgr.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT pause-during-selection test directory cleanup skipped");
    }
}

/// 端到端：真实 librqbit 会话向本地 HTTP tracker announce，`bt_status` 报出「正常」、
/// 所在层级、tracker 给的做种 / 下载人数与上次 / 下次汇报时间。
#[cfg(feature = "bt")]
#[tokio::test(flavor = "multi_thread")]
async fn bt_status_reports_real_tracker_announces() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("tracker listener");
    let tracker_port = listener.local_addr().expect("tracker addr").port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_in = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            hits_in.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                if socket.read(&mut buf).await.is_err() {
                    return;
                }
                let body = b"d8:completei5e10:incompletei2e8:intervali1800e5:peers0:e";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if socket.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                if socket.write_all(body).await.is_err() {
                    tracing::debug!("test tracker client went away");
                }
            });
        }
    });

    let (work, port) = bt_test_dir("tracker_status");
    let content = work.join("content");
    std::fs::create_dir_all(&content).expect("content dir");
    let file = content.join("payload.bin");
    std::fs::write(&file, vec![5u8; 256 * 1024]).expect("payload");
    let tracker_url = format!("http://127.0.0.1:{tracker_port}/announce");
    let bytes = crate::bt_local_seed::build_torrent(&file, &Default::default())
        .await
        .expect("torrent");
    let plan = crate::bt_local_seed::plan_local_seed(&file, bytes).expect("plan");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let config = BtConfig {
        custom_trackers: tracker_url.clone(),
        ..bt_test_config(port)
    };
    let mut mgr = bt_test_manager(db, &work, config);
    let task_id = mgr
        .create_local_seed(plan, "main".to_owned(), Default::default())
        .await
        .expect("local seed");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let status = mgr.bt_status(&task_id).await.expect("bt status");
        let working = status.trackers.iter().find(|row| {
            row.url == tracker_url && row.state == crate::bt_status::TrackerState::Working
        });
        if let Some(row) = working {
            // 种子本身没有 tracker：设置里追加的这个是第 0 层、来源为会话。
            assert_eq!(row.source, crate::bt_status::TrackerSource::Session);
            assert_eq!(row.tier, 0);
            assert_eq!(row.peers, Some(0));
            assert_eq!((row.seeders, row.leechers), (Some(5), Some(2)));
            assert!(row.message.is_empty() && row.detail.is_empty());
            assert!(row.last_ok_at > 0);
            assert!(row.next_announce_at > row.last_ok_at);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "tracker never reported working (hits={}, seeding_status={:?}): {:?}",
            hits.load(std::sync::atomic::Ordering::SeqCst),
            mgr.db
                .load_task_by_id(&task_id)
                .await
                .ok()
                .flatten()
                .map(|t| t.seeding_status),
            status.trackers
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // 会话在跑：监听端口即配置的端口；端口映射关着，没有映射行。
    let ports = mgr.bt_port_status();
    assert!(ports.running);
    assert_eq!(ports.listen_port, port);
    assert!(ports.mappings.is_empty());

    // 强制重新汇报：做种中的任务可以，非 BT / 不存在的任务是 NotFound。
    mgr.reannounce_task(&task_id)
        .await
        .expect("a seeding task can reannounce");
    mgr.db
        .insert_task(
            "http-task",
            "https://example.invalid/a.bin",
            "a.bin",
            &work.to_string_lossy(),
            0,
            0,
            "",
            "",
            "",
            2,
        )
        .await
        .expect("insert http task");
    for id in ["http-task", "missing"] {
        assert!(matches!(
            mgr.reannounce_task(id).await,
            Err(crate::bt_task_files::BtTaskOpError::NotFound)
        ));
    }

    mgr.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT tracker status test directory cleanup skipped");
    }
}

/// tracker 列表变更（设置 / 订阅刷新）只经 `set_bt_config` 热生效于新加入
/// 的种子：会话不重建（做种与下载不被打断），新 add 带上新列表。
#[cfg(feature = "bt")]
#[tokio::test]
async fn tracker_list_change_applies_to_new_torrents_without_rebuild() {
    let (work, port) = bt_test_dir("tracker_hot");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let config = bt_test_config(port);
    let mut mgr = bt_test_manager(db, &work, config.clone());
    mgr.ensure_bt_session().await.expect("BT session");
    let before = mgr.bt_session.clone().expect("live session");

    mgr.set_bt_config(BtConfig {
        custom_trackers: "udp://fresh.example:6969/announce".into(),
        subscription_trackers: "https://sub.example/announce".into(),
        ..config
    });
    let after = mgr.bt_session.clone().expect("session kept");
    assert!(
        Arc::ptr_eq(&before, &after),
        "tracker change must not rebuild"
    );

    let source = crate::bt_downloader::TorrentSource::Magnet(
        "magnet:?xt=urn:btih:def7006974f228ca39c44c806a0fb839a0469c97".into(),
    );
    let mut opts = librqbit::AddTorrentOptions::default();
    let librqbit::AddTorrent::Url(url) = after.add_input(&source, &mut opts) else {
        panic!("magnet stays a URL add");
    };
    let parsed = librqbit::Magnet::parse(&url).expect("valid magnet");
    assert_eq!(
        parsed.trackers,
        [
            "udp://fresh.example:6969/announce",
            "https://sub.example/announce"
        ]
    );

    mgr.shutdown().await;
    drop((before, after));
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT tracker test directory cleanup skipped");
    }
}

/// `max_concurrent <= 0` 一律视为不限；BT 既不占用也不受队列槽位约束。
#[tokio::test]
async fn queue_capacity_ignores_bt_and_treats_non_positive_as_unlimited() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    db.insert_queue("neg", "neg", 0, 0, -1, "", 2, 0, "")
        .await
        .expect("insert queue");
    db.insert_queue("one", "one", 0, 0, 1, "", 3, 0, "")
        .await
        .expect("insert queue");
    let mut mgr = sched_manager(&db, 8);
    mgr.load_queues().await;

    occupy_slot(&mut mgr, "a", 1, "neg", false);
    occupy_slot(&mut mgr, "b", 1, "neg", false);
    assert!(mgr.has_queue_capacity("neg"), "负数上限 = 不限");

    occupy_slot(&mut mgr, "bt", 1, "one", true);
    assert!(mgr.has_queue_capacity("one"), "BT 不占用队列槽位");
    occupy_slot(&mut mgr, "http", 1, "one", false);
    assert!(!mgr.has_queue_capacity("one"), "HTTP 任务仍占用队列槽位");
    cancel_all_active(&mgr);
}

/// 重命名拒绝面：目标名被占、活跃任务、BT 任务、非法名——全部返回
/// 稳定错误码且不落任何 DB/磁盘变更。
#[tokio::test]
async fn rename_task_rejects_conflict_active_bt_and_invalid() {
    let dir = unique_filetrack_test_dir("rename_reject");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    std::fs::write(dir.join("a.bin"), b"a").expect("write a");
    std::fs::write(dir.join("taken.bin"), b"x").expect("write taken");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "r1", &save_dir, "a.bin", 3).await;
    db.insert_task(
        "r-bt",
        "magnet:?xt=urn:btih:0000000000000000000000000000000000000000",
        "bt-name",
        &save_dir,
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert bt task");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.clone(),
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

    assert_eq!(
        mgr.rename_task("r1", "taken.bin").await,
        Err("target-exists".to_string())
    );
    assert_eq!(
        mgr.rename_task("r1", "../escape.bin").await,
        Err("invalid-name".to_string())
    );
    // 下载器续传按 `sanitize_filename` 重建临时文件路径：清洗会改写的名字一律拒绝，
    // 否则改名后续传找不到 `.fdownloading`，进度归零并留下孤儿临时文件。
    let too_long = format!("{}.bin", "a".repeat(200));
    for name in [
        "a:b.bin",
        "what?.bin",
        "CON.txt",
        "name.",
        "a/b.bin",
        "a\u{202E}nib.exe",
        too_long.as_str(),
    ] {
        assert_eq!(
            mgr.rename_task("r1", name).await,
            Err("invalid-name".to_string()),
            "{name:?}"
        );
    }
    assert!(
        dir.join("a.bin").exists(),
        "rejected names leave the file alone"
    );
    assert_eq!(
        mgr.rename_task("r-bt", "renamed").await,
        Err("bt-unsupported".to_string())
    );
    assert_eq!(
        mgr.rename_task("ghost", "x.bin").await,
        Err("not-found".to_string())
    );
    db.record_audio_output("r1", "a.audio.m4a")
        .await
        .expect("register audio output");
    std::fs::write(dir.join("a.audio.m4a"), b"audio").expect("write audio");
    std::fs::create_dir_all(dir.join("sidecar.audio.m4a")).expect("block sidecar target");
    assert!(
        mgr.rename_task("r1", "sidecar.bin").await.is_err(),
        "sidecar conflict must fail before changing the main file"
    );
    assert!(
        dir.join("a.bin").exists(),
        "main file must retain its old name on failure"
    );
    assert!(!dir.join("sidecar.bin").exists());
    assert_eq!(
        db.load_task_by_id("r1")
            .await
            .expect("load")
            .expect("task")
            .file_name,
        "a.bin"
    );
    mgr.runs.insert_active(
        "r1".to_string(),
        ActiveRun {
            awaiting_decision: false,
            site_user_agent_rules: None,
            active_identity: None,
            recording: None,
            token: CancellationToken::new(),
            generation: 0,
            handle: None,
            is_bt: false,
            queue_id: String::new(),
        },
    );
    assert_eq!(
        mgr.rename_task("r1", "b.bin").await,
        Err("task-active".to_string())
    );
    // 全部被拒：原文件原名保持不变。
    assert!(dir.join("a.bin").exists());
    let t = db.load_task_by_id("r1").await.expect("load").expect("task");
    assert_eq!(t.file_name, "a.bin");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn moving_completed_bt_task_requires_its_primary_artifact() {
    let temp = FiletrackTestDir::new("move_missing_completed_bt");
    let source = temp.0.join("source");
    let destination = temp.0.join("destination");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&destination).unwrap();
    let unrelated = destination.join("payload");
    std::fs::write(&unrelated, b"unrelated destination file").unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "vanished-bt-artifact";
    let save_dir = source.to_string_lossy();
    db.insert_task(
        id,
        "torrent-file://local",
        "payload",
        &save_dir,
        1,
        0,
        "",
        MAIN_QUEUE_ID,
        "",
        3,
    )
    .await
    .unwrap();
    let snapshot = crate::task_edit::snapshot(&db, id).await.unwrap();
    let patch = crate::task_edit::EditTask {
        task_id: id.to_owned(),
        expected_revision: snapshot.revision,
        save_dir: Some(destination.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let mut manager = sched_manager(&db, 1);
    assert!(matches!(
        manager.begin_task_edit(patch).await,
        Err(error) if error == "missing-source-file"
    ));
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.save_dir, save_dir);
    assert_eq!(
        std::fs::read(unrelated).unwrap(),
        b"unrelated destination file"
    );
}

/// BT 数据下载完成标记的一次性契约(`bt_finish_notified` 去重集,见
/// `progress_reporter` 文档):同一 task_id 第二次标记
/// `bt_data_finished=true`(对应完成搬移失败后重试路径重新进入 finished
/// 分支)不得再次触发 `EngineEvent::BtDataFinished`,否则宿主会
/// 对同一 GID 重复广播 `aria2.onBtDownloadComplete`。
#[tokio::test]
async fn progress_reporter_emits_bt_data_finished_once_and_dedupes_repeat() {
    let (tx, rx) = mpsc::channel(8);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let sink = Arc::new(RecordingSink::new());
    let handle = tokio::spawn(progress_reporter(rx, db, sink.clone()));

    for _ in 0..2 {
        tx.send(ProgressUpdate {
            task_id: "bt1".to_string(),
            status: 1,
            downloaded_bytes: 100,
            total_bytes: 100,
            bt_data_finished: true,
            ..Default::default()
        })
        .await
        .expect("send update");
    }
    drop(tx);
    handle
        .await
        .expect("reporter task must finish once channel closes");

    let bt_finished_count = sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, EngineEvent::BtDataFinished { task_id } if task_id == "bt1"))
        .count();
    assert_eq!(
        bt_finished_count, 1,
        "second bt_data_finished=true mark on the same task must not refire"
    );
}

#[cfg(feature = "bt")]
#[test]
fn paused_only_session_is_kept_for_grace_then_released() {
    let t0 = std::time::Instant::now();
    let mut since = None;

    // 首次观察起算宽限，不释放。
    let first = decide_bt_session_release(paused_only(), &mut since, t0, GRACE);
    assert!(matches!(
        first,
        BtSessionVerdict::KeepPausedGrace {
            just_armed: true,
            ..
        }
    ));
    assert_eq!(since, Some(t0));

    // 宽限内：仍保留，起点不动，剩余时间递减。
    let mid = t0 + GRACE - std::time::Duration::from_secs(1);
    match decide_bt_session_release(paused_only(), &mut since, mid, GRACE) {
        BtSessionVerdict::KeepPausedGrace {
            just_armed,
            remaining,
        } => {
            assert!(!just_armed);
            assert_eq!(remaining, std::time::Duration::from_secs(1));
        }
        other => panic!("expected grace keep, got {other:?}"),
    }
    assert_eq!(since, Some(t0));

    // 到期：释放，并清掉起点。
    assert_eq!(
        decide_bt_session_release(paused_only(), &mut since, t0 + GRACE, GRACE),
        BtSessionVerdict::Release {
            after_paused_grace: true
        }
    );
    assert_eq!(since, None);
}

#[cfg(feature = "bt")]
#[test]
fn bt_activity_keeps_session_and_resets_grace() {
    let t0 = std::time::Instant::now();
    let busy_cases = [
        (
            BtSessionHolds {
                active_download: true,
                ..paused_only()
            },
            BtSessionKeep::ActiveDownload,
        ),
        (
            BtSessionHolds {
                seeders: true,
                ..paused_only()
            },
            BtSessionKeep::Seeders,
        ),
        (
            BtSessionHolds {
                queued: true,
                ..paused_only()
            },
            BtSessionKeep::QueuedTask,
        ),
        (
            BtSessionHolds {
                inflight_add: true,
                ..paused_only()
            },
            BtSessionKeep::InflightAdd,
        ),
    ];
    for (holds, reason) in busy_cases {
        // 已经空闲了很久（宽限早已超时）时出现 BT 活动：不能释放，且起点被清。
        let mut since = Some(t0);
        let verdict = decide_bt_session_release(holds, &mut since, t0 + GRACE * 4, GRACE);
        assert_eq!(verdict, BtSessionVerdict::Keep(reason));
        assert_eq!(since, None, "{reason:?} must clear the idle start");
    }

    // 活动结束后重新暂停：宽限从头起算，而不是沿用旧起点立即释放。
    let mut since = Some(t0);
    let active_verdict = decide_bt_session_release(
        BtSessionHolds {
            active_download: true,
            ..BtSessionHolds::default()
        },
        &mut since,
        t0 + GRACE * 2,
        GRACE,
    );
    assert_eq!(
        active_verdict,
        BtSessionVerdict::Keep(BtSessionKeep::ActiveDownload)
    );
    let repaused = t0 + GRACE * 2 + std::time::Duration::from_secs(10);
    assert!(matches!(
        decide_bt_session_release(paused_only(), &mut since, repaused, GRACE),
        BtSessionVerdict::KeepPausedGrace {
            just_armed: true,
            ..
        }
    ));
    assert_eq!(since, Some(repaused));
}

#[cfg(feature = "bt")]
#[test]
fn session_without_any_hold_is_released_immediately() {
    let t0 = std::time::Instant::now();
    let mut since = Some(t0);
    assert_eq!(
        decide_bt_session_release(BtSessionHolds::default(), &mut since, t0, GRACE),
        BtSessionVerdict::Release {
            after_paused_grace: false
        }
    );
    assert_eq!(since, None);
}
