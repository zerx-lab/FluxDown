//! 已完成记录的保留期清理。

use super::*;

/// 已完成记录保留期契约：保留期 0 什么都不做；开启后只删超期的已完成记录，
/// 文件原样保留，较新 / 未完成 / 无时间戳的任务不动；去抖窗口内被动触发不重复清理，
/// `force`（设置变更 / 启动）绕过去抖。
#[tokio::test]
async fn purge_expired_completed_records_removes_only_old_records_and_keeps_files() {
    let dir = unique_filetrack_test_dir("retention_purge");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let kept_file = dir.join("old.bin");
    std::fs::write(&kept_file, b"payload").expect("write file");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "old", &save_dir, "old.bin", 3).await;
    insert_task_at_status(&db, "fresh", &save_dir, "fresh.bin", 3).await;
    insert_task_at_status(&db, "paused", &save_dir, "paused.bin", 2).await;
    db.set_completed_at_for_test("old", "1000")
        .await
        .expect("backdate");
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
        sink,
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    // 保留期 0（永不）：什么都不删。
    assert_eq!(mgr.purge_expired_completed_records(true).await, 0);
    assert!(db.load_task_by_id("old").await.expect("load").is_some());

    mgr.set_completed_record_retention_days(7);
    assert_eq!(mgr.purge_expired_completed_records(false).await, 1);
    assert!(db.load_task_by_id("old").await.expect("load").is_none());
    assert!(db.load_task_by_id("fresh").await.expect("load").is_some());
    assert!(db.load_task_by_id("paused").await.expect("load").is_some());
    assert!(kept_file.exists(), "保留期清理只删记录，绝不删文件");

    // 去抖窗口内：被动触发不再查询；force 绕过。
    db.set_completed_at_for_test("fresh", "1000")
        .await
        .expect("backdate");
    assert_eq!(mgr.purge_expired_completed_records(false).await, 0);
    assert!(db.load_task_by_id("fresh").await.expect("load").is_some());
    assert_eq!(mgr.purge_expired_completed_records(true).await, 1);
    assert!(db.load_task_by_id("fresh").await.expect("load").is_none());

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// `-1` 删掉刚完成的非做种记录但留下文件；做种中 / 排队做种、保留期 0、
/// 未超期的按天记录都不动。删除被占用时记录留下。
#[tokio::test]
async fn immediate_retention_removes_fresh_completed_records_and_keeps_files() {
    let dir = unique_filetrack_test_dir("retention_immediate");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let kept_file = dir.join("now.bin");
    std::fs::write(&kept_file, b"payload").expect("write file");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "now", &save_dir, "now.bin", 3).await;
    insert_task_at_status(&db, "seeding", &save_dir, "seeding.bin", 3).await;
    insert_task_at_status(&db, "queued", &save_dir, "queued.bin", 3).await;
    insert_task_at_status(&db, "fresh", &save_dir, "fresh.bin", 3).await;
    db.update_task_seeding_status("seeding", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("mark seeding");
    db.update_task_seeding_status("queued", SEEDING_STATUS_QUEUED, "queued")
        .await
        .expect("mark queued");
    let mut mgr = retention_test_manager(db.clone(), &save_dir);

    mgr.set_completed_record_retention_days(0);
    assert_eq!(mgr.purge_expired_completed_records(true).await, 0);
    assert!(db.load_task_by_id("now").await.expect("load").is_some());

    mgr.set_completed_record_retention_days(1);
    assert_eq!(
        mgr.purge_expired_completed_records(true).await,
        0,
        "未满 1 天的记录不能被按天保留期删掉"
    );
    assert!(db.load_task_by_id("now").await.expect("load").is_some());

    mgr.set_completed_record_retention_days(-1);
    assert_eq!(mgr.purge_expired_completed_records(true).await, 2);
    assert!(db.load_task_by_id("now").await.expect("load").is_none());
    assert!(db.load_task_by_id("fresh").await.expect("load").is_none());
    assert!(
        db.load_task_by_id("seeding").await.expect("load").is_some(),
        "做种中不删"
    );
    assert!(
        db.load_task_by_id("queued").await.expect("load").is_some(),
        "排队做种不删"
    );
    assert!(kept_file.exists(), "立即清理只删记录，绝不删文件");

    // 删除被在途编辑占住：记录必须留下，不能当成已清掉。
    insert_task_at_status(&db, "stuck", &save_dir, "stuck.bin", 3).await;
    let _guard = mgr.edit_jobs.begin("stuck").expect("hold edit");
    assert_eq!(mgr.purge_expired_completed_records(true).await, 0);
    assert!(db.load_task_by_id("stuck").await.expect("load").is_some());
    drop(_guard);
    assert_eq!(mgr.purge_expired_completed_records(true).await, 1);
    assert!(db.load_task_by_id("stuck").await.expect("load").is_none());

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// 立即模式的完成路径跳过 10 分钟去抖；被动触发仍受去抖约束。
#[tokio::test]
async fn immediate_completion_path_ignores_retention_debounce() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let save_dir = std::env::temp_dir().to_string_lossy().to_string();
    insert_task_at_status(&db, "first", &save_dir, "first.bin", 3).await;
    let mut mgr = retention_test_manager(db.clone(), &save_dir);
    mgr.set_completed_record_retention_days(-1);
    assert_eq!(mgr.purge_expired_completed_records(false).await, 1);

    insert_task_at_status(&db, "second", &save_dir, "second.bin", 3).await;
    assert_eq!(
        mgr.purge_expired_completed_records(false).await,
        0,
        "去抖窗口内的被动清理不重复执行"
    );
    assert!(db.load_task_by_id("second").await.expect("load").is_some());

    mgr.on_task_done(TaskDone::committed("unrelated".to_owned(), 0))
        .await;
    assert!(
        db.load_task_by_id("second").await.expect("load").is_none(),
        "完成路径在立即模式下必须跳过去抖"
    );
}

/// 完成帧之后紧跟 `TasksDeleted` 会让各端的快照差分漏掉完成通知。立即模式下
/// 刚完成的记录在宽限内保留（其他清理触发也不删），宽限到期的唤醒之后才删，文件留下。
#[tokio::test]
async fn immediate_retention_waits_out_the_grace_after_completion() {
    let dir = unique_filetrack_test_dir("retention_grace_done");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let kept_file = dir.join("done.bin");
    std::fs::write(&kept_file, b"payload").expect("write file");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "done", &save_dir, "done.bin", 3).await;
    let mut mgr = retention_test_manager(db.clone(), &save_dir);
    let mut wake = mgr.take_retention_purge_rx().expect("retention rx");
    mgr.retention_grace_period = std::time::Duration::from_secs(1);
    mgr.set_completed_record_retention_days(-1);

    mgr.on_task_done(TaskDone::committed("done".to_owned(), 0))
        .await;
    assert!(
        db.load_task_by_id("done").await.expect("load").is_some(),
        "宽限内完成记录必须还在，各端才能看到 status=3"
    );
    assert_eq!(
        mgr.purge_expired_completed_records(true).await,
        0,
        "宽限内设置变更 / 重扫触发的清理也不能删"
    );

    await_retention_wake(&mut mgr, &mut wake).await;
    assert!(
        db.load_task_by_id("done").await.expect("load").is_none(),
        "宽限到期的唤醒之后必须删掉"
    );
    assert!(kept_file.exists(), "立即清理只删记录，绝不删文件");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// 用户停止做种后，记录在宽限内保留，到期唤醒后清掉，文件留下。
#[tokio::test]
async fn stopping_seeding_purges_immediate_completed_records() {
    let dir = unique_filetrack_test_dir("retention_stop_seed");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let kept_file = dir.join("seed.bin");
    std::fs::write(&kept_file, b"payload").expect("write file");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "seed", &save_dir, "seed.bin", 3).await;
    db.update_task_seeding_status("seed", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("mark seeding");
    let mut mgr = retention_test_manager(db.clone(), &save_dir);
    let mut wake = mgr.take_retention_purge_rx().expect("retention rx");
    mgr.retention_grace_period = std::time::Duration::from_secs(1);
    mgr.set_completed_record_retention_days(-1);
    assert_eq!(
        mgr.purge_expired_completed_records(true).await,
        0,
        "仍在做种时不能删"
    );

    mgr.pause_task("seed").await;
    assert!(
        db.load_task_by_id("seed").await.expect("load").is_some(),
        "停止帧刚发出，宽限内记录必须还在"
    );

    await_retention_wake(&mut mgr, &mut wake).await;
    assert!(
        db.load_task_by_id("seed").await.expect("load").is_none(),
        "停止做种的宽限到期后立即模式必须清掉记录"
    );
    assert!(kept_file.exists(), "停止做种后的清理也不删文件");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// 下载器已把 status 写成完成、TaskDone 还在队列里时，立即清理不能摘掉
/// active 条目，否则完成通知和插件 onDone 被跳过。摘掉条目后的下一轮才删。
#[tokio::test]
async fn immediate_purge_keeps_task_still_in_active_tasks() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let save_dir = std::env::temp_dir().to_string_lossy().to_string();
    insert_task_at_status(&db, "live", &save_dir, "live.bin", 3).await;
    insert_task_at_status(&db, "idle", &save_dir, "idle.bin", 3).await;
    let mut mgr = retention_test_manager(db.clone(), &save_dir);
    mgr.set_completed_record_retention_days(-1);
    mgr.runs.insert_active(
        "live".to_string(),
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

    assert_eq!(
        mgr.purge_expired_completed_records(true).await,
        1,
        "仍在 active_tasks 的完成任务不能在收尾前被清掉"
    );
    assert!(db.load_task_by_id("live").await.expect("load").is_some());
    assert!(
        db.load_task_by_id("idle").await.expect("load").is_none(),
        "不在 active_tasks 的已完成记录仍应清掉"
    );

    mgr.runs.release("live");
    assert_eq!(mgr.purge_expired_completed_records(true).await, 1);
    assert!(db.load_task_by_id("live").await.expect("load").is_none());
}

/// 停止做种的 task.paused 必须在立即清理删掉记录之前发出。
#[tokio::test]
async fn stopping_seeding_emits_paused_notice_before_immediate_purge() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let save_dir = std::env::temp_dir().to_string_lossy().to_string();
    insert_task_at_status(&db, "seed", &save_dir, "seed.bin", 3).await;
    db.update_task_seeding_status("seed", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("mark seeding");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir,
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
    // 这里只看 task.paused 与删除的先后，不测宽限。
    mgr.retention_grace_period = std::time::Duration::ZERO;
    mgr.set_completed_record_retention_days(-1);

    mgr.pause_task("seed").await;

    assert!(db.load_task_by_id("seed").await.expect("load").is_none());
    assert!(
        collected_notices(&sink).iter().any(|notice| {
            notice.event == "task.paused"
                && notice.task.as_ref().is_some_and(|task| task.id == "seed")
        }),
        "停止做种的 task.paused 必须在记录被清掉之前发出"
    );
}

/// 做种已关闭、分类授权已消耗、搬移还在 `bt_archive_results` 时，立即清理不能删行。
/// 用户停止做种同样不吃掉在途归档。结果移出 map 之后才删，文件留下。
#[cfg(all(feature = "bt", feature = "plugins"))]
#[tokio::test]
async fn immediate_purge_keeps_category_archive_until_the_move_finishes() {
    let dir = unique_filetrack_test_dir("retention_archive");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let kept = dir.join("archive.bin");
    std::fs::write(&kept, b"payload").expect("write file");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.insert_task(
        "archive",
        "torrent-file://local",
        "archive.bin",
        &save_dir,
        1,
        7,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert archive task");
    db.update_task_status("archive", 3, "")
        .await
        .expect("complete archive task");
    db.update_task_seeding_status(
        "archive",
        crate::bt_seeding::SeedingStopReason::UserStopped.as_i32(),
        crate::bt_seeding::SeedingStopReason::UserStopped.message(),
    )
    .await
    .expect("seeding off");
    let consumed = crate::category_route::CategoryRoute {
        base_dir: String::new(),
        archive_categories: [(
            "image".to_owned(),
            dir.join("Photos").to_string_lossy().into_owned(),
        )]
        .into(),
        ..Default::default()
    };
    db.set_task_category_route("archive", &consumed.to_column().expect("encode route"))
        .await
        .expect("persist consumed route");
    insert_task_at_status(&db, "plain", &save_dir, "plain.bin", 3).await;

    let mut mgr = retention_test_manager(db.clone(), &save_dir);
    // 这里只测在途归档的保护，不测宽限。
    mgr.retention_grace_period = std::time::Duration::ZERO;
    mgr.set_completed_record_retention_days(-1);
    mgr.bt_archive_results.lock().await.insert(
        "archive".to_owned(),
        super::super::bt_archive::WorkResult::Pending,
    );

    mgr.on_task_done(TaskDone::committed("archive".to_owned(), 0))
        .await;
    assert!(
        db.load_task_by_id("archive").await.expect("load").is_some(),
        "分类还没搬完时，完成路径的立即清理不能删行"
    );
    assert!(
        db.load_task_by_id("plain").await.expect("load").is_none(),
        "没有在途归档的已完成记录仍应清掉"
    );
    let column = db
        .load_task_category_route("archive")
        .await
        .expect("load route");
    assert!(
        column.contains("image"),
        "授权列必须还在，搬移才能读到任务行"
    );

    insert_task_at_status(&db, "seeding", &save_dir, "seeding.bin", 3).await;
    db.update_task_seeding_status("seeding", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("mark seeding");
    mgr.bt_archive_results.lock().await.insert(
        "seeding".to_owned(),
        super::super::bt_archive::WorkResult::Pending,
    );
    mgr.pause_task("seeding").await;
    assert!(
        db.load_task_by_id("seeding").await.expect("load").is_some(),
        "停止做种不能吃掉尚未搬完的分类归档"
    );

    mgr.bt_archive_results.lock().await.remove("archive");
    mgr.bt_archive_results.lock().await.remove("seeding");
    assert_eq!(mgr.purge_expired_completed_records(true).await, 2);
    assert!(db.load_task_by_id("archive").await.expect("load").is_none());
    assert!(db.load_task_by_id("seeding").await.expect("load").is_none());
    assert!(kept.exists(), "清理只删记录，不删文件");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}
