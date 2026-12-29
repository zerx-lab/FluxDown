//! 做种限额、槽位与补种。

use super::*;
#[cfg(feature = "bt")]
#[tokio::test]
async fn saturated_decision_lane_does_not_block_bt_worker_join() {
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    tx.try_send(TaskDone {
        task_id: "decision".into(),
        generation: 1,
        phase: TaskDonePhase::BtRuleDecision(crate::download_manager::bt_rules::test_decision()),
    })
    .expect("decision");
    tx.try_send(TaskDone::committed("first".into(), 1))
        .expect("first");
    let worker = tokio::spawn(async move {
        tx.send(TaskDone::committed("second".into(), 2))
            .await
            .expect("second");
    });
    let mut receipts = crate::download_manager::receipts::Receipts::new(rx);
    assert!(
        receipts
            .wait_finished(
                "second",
                2,
                tokio::time::Instant::now() + std::time::Duration::from_secs(2)
            )
            .await
    );
    worker.await.expect("join");
    for id in ["decision", "first", "second"] {
        assert_eq!(receipts.next().await.task_id, id);
    }
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn future_reseed_receipt_survives_repeated_startup_cleanup() {
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let save_dir = std::env::temp_dir().to_string_lossy().into_owned();
    insert_task_at_status(&db, "future", &save_dir, "seed.bin", 3).await;
    sqlx::query("UPDATE tasks SET url='torrent-file://local',bt_rule_state='{\"formatVersion\":999}' WHERE id='future'")
            .execute(db.pool()).await.expect("future receipt");
    db.update_task_seeding_status("future", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("seeding");
    db.set_config("bt_auto_reseed", "true")
        .await
        .expect("config");
    for _ in 0..2 {
        let mut manager = retention_test_manager(db.clone(), &save_dir);
        manager.set_completed_record_retention_days(-1);
        manager.load_and_send_all_tasks().await;
        manager.purge_expired_completed_records(true).await;
        assert!(db.load_task_by_id("future").await.expect("load").is_some());
    }
}

/// 启动时第一次清理在归一化做种态之前，做种中的任务不被删。不再续种的
/// 任务要等续种决定之后的第二次清理才消失。
#[cfg(feature = "bt")]
#[tokio::test]
async fn immediate_startup_keeps_seeders_until_reseed_is_declined() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.set_config("bt_auto_reseed", "false")
        .await
        .expect("disable reseed");
    let save_dir = std::env::temp_dir().to_string_lossy().to_string();
    insert_task_at_status(&db, "seed", &save_dir, "seed.bin", 3).await;
    insert_task_at_status(&db, "done", &save_dir, "done.bin", 3).await;
    db.update_task_seeding_status("seed", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("mark seeding");
    let mut mgr = retention_test_manager(db.clone(), &save_dir);
    mgr.set_completed_record_retention_days(-1);

    mgr.load_and_send_all_tasks().await;
    assert!(
        db.load_task_by_id("done").await.expect("load").is_none(),
        "非做种的已完成记录在启动时清掉"
    );
    assert!(
        db.load_task_by_id("seed").await.expect("load").is_none(),
        "不再续种的已完成记录必须在续种决定之后清掉"
    );
}

/// 启动清理必须在 auto_reseed 把即将续种的任务写成排队做种之后才删。
/// 否则归一化成 UserStopped 的任务会在续种前被立即模式清掉。
#[cfg(feature = "bt")]
#[tokio::test]
async fn immediate_startup_does_not_delete_tasks_that_will_reseed() {
    let (work, port) = bt_test_dir("retention_reseed");
    let save = work.join("save");
    std::fs::create_dir_all(&save).expect("save dir");
    let payload = b"reseed-me";
    std::fs::write(save.join("payload.bin"), payload).expect("payload");
    let torrent = librqbit::create_torrent(
        &save.join("payload.bin"),
        librqbit::CreateTorrentOptions {
            piece_length: Some(16 * 1024),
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
    db.set_config("completed_record_retention_days", "-1")
        .await
        .expect("set retention");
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
    .expect("insert seeder");
    db.save_torrent_file_bytes("seed", &torrent)
        .await
        .expect("save torrent bytes");
    db.update_task_seeding_status("seed", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("mark seeding");
    insert_task_at_status(&db, "done", &save.to_string_lossy(), "done.bin", 3).await;

    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    mgr.set_completed_record_retention_days(-1);
    mgr.load_and_send_all_tasks().await;

    assert!(
        db.load_task_by_id("done").await.expect("load").is_none(),
        "非做种的已完成记录在启动时清掉"
    );
    assert!(
        db.load_task_by_id("seed").await.expect("load").is_some(),
        "即将续种的任务不能在 auto_reseed 之前被删掉"
    );

    mgr.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "retention reseed test directory cleanup skipped");
    }
}

/// 唯一监听端口被占用、自动续种开着时，会话建不起来不是「不续」。
/// 做种态写回排队，同一次运行的下一次立即清理和下一次启动都不能删。
#[cfg(feature = "bt")]
#[tokio::test]
async fn immediate_startup_keeps_seeders_when_session_init_fails() {
    let (work, port) = bt_test_dir("retention_reseed_fail");
    // 会话目录的位置上是个文件，会话建不起来。
    std::fs::write(work.join("bt_session"), b"").expect("block the session directory");
    let save = work.join("save");
    std::fs::create_dir_all(&save).expect("save dir");
    let save_dir = save.to_string_lossy().to_string();
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.set_config("bt_auto_reseed", "true")
        .await
        .expect("enable reseed");
    insert_task_at_status(&db, "seed", &save_dir, "seed.bin", 3).await;
    insert_task_at_status(&db, "done", &save_dir, "done.bin", 3).await;
    db.update_task_seeding_status("seed", SEEDING_STATUS_ACTIVE, "")
        .await
        .expect("mark seeding");
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    mgr.set_completed_record_retention_days(-1);

    mgr.load_and_send_all_tasks().await;

    let seed = db.load_task_by_id("seed").await.expect("load");
    assert_eq!(
        seed.as_ref().map(|task| task.seeding_status),
        Some(SEEDING_STATUS_QUEUED),
        "会话建不起来必须写回排队，不能停在 UserStopped"
    );
    assert!(
        db.load_task_by_id("done").await.expect("load").is_none(),
        "非做种的已完成记录仍应清掉"
    );
    assert_eq!(
        mgr.purge_expired_completed_records(true).await,
        0,
        "同一次运行的下一次立即清理也不能删掉尚未续上的做种记录"
    );
    assert!(db.load_task_by_id("seed").await.expect("load").is_some());

    mgr.shutdown().await;
    let mut restarted = bt_test_manager(db.clone(), &work, bt_test_config(port));
    restarted.set_completed_record_retention_days(-1);
    restarted.load_and_send_all_tasks().await;
    let again = db.load_task_by_id("seed").await.expect("load");
    assert_eq!(
        again.as_ref().map(|task| task.seeding_status),
        Some(SEEDING_STATUS_QUEUED),
        "下次启动的第一次清理不能删掉尚未续上的做种记录"
    );
    restarted.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "retention reseed-fail test directory cleanup skipped");
    }
}

#[cfg(feature = "bt")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_seed_rejection_before_and_after_handle_publication() {
    exercise_web_seed_status("web_seed_capacity", true).await;
}

#[cfg(feature = "bt")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_seed_disabled_with_published_handle() {
    exercise_web_seed_status("web_seed_disabled", false).await;
}

/// 写好一个 8 MiB 的本地文件，以及对应的、做种中的已完成任务 `seed`。
#[cfg(feature = "bt")]
async fn insert_local_seed(db: &Db, save: &std::path::Path) {
    std::fs::create_dir_all(save).expect("save dir");
    let payload: Vec<u8> = (0..8 * 1024 * 1024_u32)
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
    db.set_task_seeding_active("seed", 0)
        .await
        .expect("mark seeding");
}

/// worker 已登记做种、完成回执还在排队时「暂停 + 恢复」：做种要真的继续，不能只显示做种中。
#[cfg(feature = "bt")]
#[tokio::test]
async fn pausing_and_resuming_a_queued_completion_keeps_seeding() {
    let (work, port) = bt_test_dir("paused_seeder");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_local_seed(&db, &work.join("save")).await;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.ensure_bt_session().await.expect("BT session");
    let bt = mgr.bt_session.clone().expect("live session");
    let task = db
        .load_task_by_id("seed")
        .await
        .expect("load task")
        .expect("task row");
    mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while bt.has_reseeding() || !bt.seeding_manager().is_seeding("seed").await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("seeding");

    db.update_task_status("seed", 1, "").await.expect("running");
    occupy_slot(&mut mgr, "seed", 7, "", true);
    mgr.runs.active_mut("seed").expect("run").handle = Some(tokio::spawn(async {}));
    mgr.pause_task("seed").await;
    let handle = bt.cached_handle("seed").await.expect("handle");
    assert!(handle.is_paused());
    mgr.resume_task("seed").await;
    mgr.on_task_done(TaskDone::finished(
        "seed".to_owned(),
        7,
        crate::downloader::outcome::WorkerOutcome::completed(
            "seed".to_owned(),
            task.total_bytes,
            String::new(),
        ),
    ))
    .await;

    let row = db
        .load_task_by_id("seed")
        .await
        .expect("load task")
        .expect("task row");
    assert_eq!((row.status, row.seeding_status), (3, SEEDING_STATUS_ACTIVE));
    assert!(!handle.is_paused(), "torrent uploads again");
    drop(handle);
    drop(bt);
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work).expect("cleanup");
}

/// 停止再恢复、以及删文件失败而保留任务时，已采样的上传不丢失也不倒退。
#[cfg(all(feature = "bt", unix))]
#[tokio::test]
async fn sampled_uploads_survive_a_restart_and_a_failed_deletion()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let (work, port) = bt_test_dir("sampled_uploads");
    let save = work.join("save");
    let db = Db::connect("sqlite::memory:").await?;
    insert_local_seed(&db, &save).await;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.ensure_bt_session().await?;
    let bt = mgr.bt_session.clone().ok_or("live session")?;
    let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
    mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
    let seeds = bt.seeding_manager();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while bt.has_reseeding() || !seeds.is_seeding("seed").await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    let cached = |mgr: &DownloadManager| {
        mgr.seed_row_totals
            .lock()
            .ok()
            .and_then(|rows| rows.get("seed").map(|row| row.uploaded_bytes))
    };

    mgr.tick_seeding_upload().await;
    assert_eq!(cached(&mgr), Some(0));
    seeds
        .apply_upload_snapshot("seed", 125, std::time::Instant::now())
        .await;
    mgr.pause_task("seed").await;
    mgr.resume_task("seed").await;
    assert!(seeds.is_seeding("seed").await);
    mgr.tick_seeding_upload().await;
    assert_eq!(cached(&mgr), Some(125));

    seeds
        .apply_upload_snapshot("seed", 75, std::time::Instant::now())
        .await;
    std::fs::set_permissions(&save, std::fs::Permissions::from_mode(0o555))?;
    let deleted = mgr.delete_task("seed", true).await;
    std::fs::set_permissions(&save, std::fs::Permissions::from_mode(0o755))?;
    assert!(deleted.is_err());
    let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
    assert_eq!(row.uploaded_bytes, 200);
    // 种子已移出会话：不能继续显示做种中，且能再次开始做种。
    let stopped = crate::bt_seeding::SeedingStopReason::UserStopped;
    assert_eq!(row.seeding_status, stopped.as_i32());
    mgr.resume_task("seed").await;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while bt.has_reseeding() || !seeds.is_seeding("seed").await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;

    drop(bt);
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 监听端口被占用时会话建不起来；换成可用设置后，停在排队的做种要接回，不必重启应用。
#[cfg(feature = "bt")]
#[tokio::test]
async fn seeders_come_back_once_the_session_settings_work_again()
-> Result<(), Box<dyn std::error::Error>> {
    let (work, port) = bt_test_dir("session_retry");
    // 会话目录的位置上是个文件，会话建不起来。
    let blocker = work.join("bt_session");
    std::fs::write(&blocker, b"")?;
    let db = Db::connect("sqlite::memory:").await?;
    insert_local_seed(&db, &work.join("save")).await;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.load_and_send_all_tasks().await;
    assert!(mgr.bt_session.is_none());
    let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
    assert_eq!(row.seeding_status, SEEDING_STATUS_QUEUED);

    std::fs::remove_file(&blocker)?;
    mgr.invalidate_bt_session().await;
    let bt = mgr.bt_session.clone().ok_or("session")?;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while bt.has_reseeding() || !bt.seeding_manager().is_seeding("seed").await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    drop(bt);
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 恢复有进度的任务时，同一种子已被另一任务占用：报错并保留数据，不能当成重复占位删掉。
#[cfg(feature = "bt")]
#[tokio::test]
async fn resuming_a_partial_torrent_owned_by_another_task_keeps_its_data()
-> Result<(), Box<dyn std::error::Error>> {
    let (work, port) = bt_test_dir("partial_duplicate");
    let save = work.join("save");
    let db = Db::connect("sqlite::memory:").await?;
    insert_local_seed(&db, &save).await;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.ensure_bt_session().await?;
    let bt = mgr.bt_session.clone().ok_or("session")?;
    let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
    mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while bt.has_reseeding() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;

    let save_dir = save.to_string_lossy();
    db.insert_task(
        "partial",
        "torrent-file://local",
        "payload.bin",
        &save_dir,
        1,
        task.total_bytes,
        "",
        "",
        "",
        2,
    )
    .await?;
    db.update_task_status("partial", 2, "").await?;
    let torrent = db
        .load_torrent_file_bytes("seed")
        .await?
        .ok_or("torrent bytes")?;
    db.save_torrent_file_bytes("partial", &torrent).await?;
    let staged = bt_downloader::bt_stage_dir(&save_dir, "partial").join("payload.bin");
    std::fs::create_dir_all(staged.parent().ok_or("stage")?)?;
    std::fs::write(&staged, b"ninety percent")?;

    mgr.resume_task("partial").await;
    let done =
        tokio::time::timeout(std::time::Duration::from_secs(30), mgr.receipts.next()).await?;
    mgr.on_task_done(done).await;
    let row = db.load_task_by_id("partial").await?.ok_or("row deleted")?;
    assert_eq!(row.status, 4);
    assert!(row.error_message.contains("already using this torrent"));
    assert_eq!(std::fs::read(&staged)?, b"ninety percent");

    drop(bt);
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 收尾途中退出应用：worker 把停机的取消当成用户暂停，下次启动仍要按设置续种。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_download_finishing_during_shutdown_seeds_on_the_next_start()
-> Result<(), Box<dyn std::error::Error>> {
    for seeds in [false, true] {
        let (work, port) = bt_test_dir("quit_completion");
        let db = Db::connect("sqlite::memory:").await?;
        insert_local_seed(&db, &work.join("save")).await;
        let stopped = crate::bt_seeding::SeedingStopReason::UserStopped;
        db.update_task_seeding_status("seed", stopped.as_i32(), stopped.message())
            .await?;
        db.set_config("bt_seed_enabled", if seeds { "1" } else { "0" })
            .await?;
        let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
        let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
        let _frames = mgr.take_progress_rx();
        occupy_slot(&mut mgr, "seed", 1, "", true);
        drop(mgr.runs.shutdown());
        let done = crate::downloader::outcome::WorkerOutcome::completed(
            "seed".to_owned(),
            task.total_bytes,
            task.file_name,
        );
        mgr.settle_after_shutdown(TaskDone::finished("seed".to_owned(), 1, done))
            .await;
        let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
        assert_eq!(row.seeding_status == SEEDING_STATUS_QUEUED, seeds);
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 为搬移停下时恰好完成：按「完成后做种」的设置处理，不当作用户手动做种。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_download_completing_as_a_move_interrupts_it_follows_the_seeding_setting()
-> Result<(), Box<dyn std::error::Error>> {
    for seeds in [false, true] {
        let (work, port) = bt_test_dir("move_completion");
        let db = Db::connect("sqlite::memory:").await?;
        insert_local_seed(&db, &work.join("save")).await;
        let stopped = crate::bt_seeding::SeedingStopReason::UserStopped;
        db.update_task_seeding_status("seed", stopped.as_i32(), stopped.message())
            .await?;
        db.set_config("bt_seed_enabled", if seeds { "1" } else { "0" })
            .await?;
        let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
        let _frames = mgr.take_progress_rx();
        mgr.ensure_bt_session().await?;
        mgr.edit_resumes
            .insert("seed".to_owned(), Some(String::new()));
        mgr.abandon_bt_move("seed").await;
        let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
        assert_eq!(row.seeding_status != stopped.as_i32(), seeds);
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 数据库持续写不进（如磁盘已满）时搬移做种中的任务：搬移报错，做种不受影响。
#[cfg(feature = "bt")]
/// 摘出会话前读不到种子元数据：搬移报错，做种不停；位图读写不了只降级为重新校验。
#[tokio::test]
async fn a_failed_eviction_leaves_the_seeder_running() -> Result<(), Box<dyn std::error::Error>> {
    let (work, port) = bt_test_dir("failed_eviction");
    let db = Db::connect("sqlite::memory:").await?;
    insert_local_seed(&db, &work.join("save")).await;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.ensure_bt_session().await?;
    let bt = mgr.bt_session.clone().ok_or("session")?;
    let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
    mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
    let handle = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if !bt.has_reseeding()
                && let Some(handle) = bt.cached_handle("seed").await
                && !handle.is_paused()
            {
                return handle;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    // 目录占着文件名：读和写都失败。
    let torrent = bt.torrent_path(&handle.info_hash().as_string());
    let block = |path: &std::path::Path| {
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        std::fs::create_dir_all(path)
    };
    block(&torrent)?;
    let target = work.join("moved").to_string_lossy().into_owned();
    assert!(mgr.begin_bt_move("seed", &target).await.is_err());
    assert!(!handle.is_paused());
    assert!(bt.seeding_manager().is_seeding("seed").await);
    assert!(!mgr.bt_move_running("seed"));

    std::fs::remove_dir(&torrent)?;
    #[cfg(unix)]
    {
        block(&torrent.with_extension("bitv"))?;
        assert!(bt.evict("seed", true).await?);
        assert!(bt.cached_handle("seed").await.is_none());
    }
    drop((handle, bt));
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

#[tokio::test]
async fn a_move_that_cannot_be_recorded_keeps_seeding() -> Result<(), Box<dyn std::error::Error>> {
    let (work, port) = bt_test_dir("unrecorded_move");
    let db = Db::connect("sqlite::memory:").await?;
    insert_local_seed(&db, &work.join("save")).await;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.ensure_bt_session().await?;
    let bt = mgr.bt_session.clone().ok_or("session")?;
    let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
    mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while bt.has_reseeding() || !bt.seeding_manager().is_seeding("seed").await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    for trigger in [
        "CREATE TRIGGER reject_config BEFORE INSERT ON config
         BEGIN SELECT RAISE(FAIL, 'rejected'); END",
        "CREATE TRIGGER reject_tasks BEFORE UPDATE ON tasks
         BEGIN SELECT RAISE(FAIL, 'rejected'); END",
    ] {
        sqlx::query(trigger).execute(db.pool()).await?;
    }

    let target = work.join("moved").to_string_lossy().into_owned();
    assert!(mgr.begin_bt_move("seed", &target).await.is_err());

    assert!(bt.seeding_manager().is_seeding("seed").await);
    assert!(!mgr.bt_move_running("seed"));
    assert!(work.join("save").join("payload.bin").exists());
    let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
    assert_eq!(row.seeding_status, SEEDING_STATUS_ACTIVE);
    drop(bt);
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 完成状态写库失败、补写前会话被重建：补写成功后要在新会话里接着做种。
#[cfg(feature = "bt")]
#[tokio::test]
async fn a_completion_saved_after_a_session_rebuild_still_seeds()
-> Result<(), Box<dyn std::error::Error>> {
    let (work, port) = bt_test_dir("late_commit_seed");
    let db = Db::connect("sqlite::memory:").await?;
    insert_local_seed(&db, &work.join("save")).await;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.ensure_bt_session().await?;
    let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
    db.update_task_status("seed", 1, "").await?;
    occupy_slot(&mut mgr, "seed", 7, "", true);
    sqlx::query(
        "CREATE TRIGGER reject_done BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3
         BEGIN SELECT RAISE(FAIL, 'rejected'); END",
    )
    .execute(db.pool())
    .await?;
    mgr.on_task_done(TaskDone::finished(
        "seed".to_owned(),
        7,
        crate::downloader::outcome::WorkerOutcome::completed(
            "seed".to_owned(),
            task.total_bytes,
            String::new(),
        ),
    ))
    .await;
    assert!(mgr.uncommitted.contains_key("seed"));
    mgr.invalidate_bt_session().await;
    super::settle_bt_rebuild(&mut mgr).await;
    sqlx::query("DROP TRIGGER reject_done")
        .execute(db.pool())
        .await?;
    let retry =
        tokio::time::timeout(std::time::Duration::from_secs(10), mgr.receipts.next()).await?;
    mgr.on_task_done(retry).await;

    let bt = mgr.bt_session.clone().ok_or("session")?;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while !bt.seeding_manager().is_seeding("seed").await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    drop(bt);
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// 下载被搬移或 Boost 让位打断时恰好完成、做种已登记：照常上传，停机则留到下次启动；
/// 其间用户暂停过则停止做种。
#[cfg(feature = "bt")]
#[tokio::test]
async fn an_interrupted_download_that_completes_settles_its_seeding()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::BtMoveStart;

    for (boosted, user_paused, closing) in [
        (false, false, false),
        (false, true, false),
        (false, false, true),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let (work, port) = bt_test_dir("interrupted_seed");
        let db = Db::connect("sqlite::memory:").await?;
        insert_local_seed(&db, &work.join("save")).await;
        let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
        let _frames = mgr.take_progress_rx();
        mgr.ensure_bt_session().await?;
        let bt = mgr.bt_session.clone().ok_or("session")?;
        let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
        mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while bt.has_reseeding() || !bt.seeding_manager().is_seeding("seed").await {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;

        db.update_task_status("seed", 1, "").await?;
        occupy_slot(&mut mgr, "seed", 7, "", true);
        if let Some(run) = mgr.runs.active_mut("seed") {
            run.handle = Some(tokio::spawn(async {}));
        }
        if boosted {
            mgr.record_auto_paused("seed");
            mgr.pause_task_silent("seed").await;
        } else {
            let target = work.join("moved").to_string_lossy().into_owned();
            assert!(matches!(
                mgr.begin_bt_move("seed", &target).await?,
                BtMoveStart::Wait
            ));
        }
        if user_paused {
            mgr.pause_task("seed").await;
        }
        if closing {
            drop(mgr.runs.shutdown());
        }
        mgr.on_task_done(TaskDone::finished(
            "seed".to_owned(),
            7,
            crate::downloader::outcome::WorkerOutcome::completed(
                "seed".to_owned(),
                task.total_bytes,
                String::new(),
            ),
        ))
        .await;
        if !closing {
            mgr.abandon_bt_move("seed").await;
            assert!(mgr.edit_resumes.is_empty());
        }

        let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
        let expected = if user_paused {
            crate::bt_seeding::SeedingStopReason::UserStopped.as_i32()
        } else if closing {
            SEEDING_STATUS_QUEUED
        } else {
            SEEDING_STATUS_ACTIVE
        };
        assert_eq!(
            (row.status, row.seeding_status),
            (3, expected),
            "boosted={boosted} user_paused={user_paused} closing={closing}"
        );
        drop(bt);
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 编辑等待旧 worker 时任务恰好完成：编辑放弃后做种照常上传；其间用户暂停过则停止做种。
#[cfg(feature = "bt")]
#[tokio::test]
async fn an_edit_overtaken_by_completion_settles_its_seeding()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::task_properties::TaskEditStep;

    for user_paused in [false, true] {
        let (work, port) = bt_test_dir("edit_completion");
        let db = Db::connect("sqlite::memory:").await?;
        insert_local_seed(&db, &work.join("save")).await;
        let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
        let _frames = mgr.take_progress_rx();
        mgr.ensure_bt_session().await?;
        let bt = mgr.bt_session.clone().ok_or("session")?;
        let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
        mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while bt.has_reseeding() || !bt.seeding_manager().is_seeding("seed").await {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;

        db.update_task_status("seed", 1, "").await?;
        occupy_slot(&mut mgr, "seed", 7, "", true);
        if let Some(run) = mgr.runs.active_mut("seed") {
            run.handle = Some(tokio::spawn(async {}));
        }
        mgr.pause_task_for_reconnect("seed").await;
        let handle = bt.cached_handle("seed").await.ok_or("handle")?;
        assert!(handle.is_paused());
        let edit = crate::task_edit::EditTask {
            task_id: "seed".to_owned(),
            expected_revision: crate::task_edit::snapshot(&db, "seed").await?.revision,
            tags: Some(vec!["late".to_owned()]),
            ..Default::default()
        };
        let TaskEditStep::Waiting(session) = mgr.begin_task_edit(edit).await? else {
            return Err("the edit must wait for the old worker".into());
        };
        if user_paused {
            mgr.batch_pause(&["seed".to_owned()]).await;
        }
        mgr.on_task_done(TaskDone::finished(
            "seed".to_owned(),
            7,
            crate::downloader::outcome::WorkerOutcome::completed(
                "seed".to_owned(),
                task.total_bytes,
                String::new(),
            ),
        ))
        .await;
        let rejected = mgr.continue_task_edit(session).await.err();
        assert_eq!(rejected.as_deref(), Some("edit-conflict"));

        let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
        let expected = if user_paused {
            crate::bt_seeding::SeedingStopReason::UserStopped.as_i32()
        } else {
            SEEDING_STATUS_ACTIVE
        };
        assert_eq!((row.status, row.seeding_status), (3, expected));
        assert_eq!(handle.is_paused(), user_paused);
        drop(handle);
        drop(bt);
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 重建期间改下载中 BT 任务的目录：重建收尾不得在搬移前启动它，搬完照常继续。
#[cfg(feature = "bt")]
#[tokio::test]
async fn relocating_a_download_during_rebuild_resumes_after_the_move()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::task_properties::TaskEditStep;

    // 恢复请求已排进队列，或还挂在停止中的旧 worker 上。
    for queued in [true, false] {
        let (work, port) = bt_test_dir("edit_queued_rebuild");
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "bt", &work.to_string_lossy(), "a.bin", 2).await;
        sqlx::query("UPDATE tasks SET url = $1 WHERE id = 'bt'")
            .bind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
            .execute(db.pool())
            .await?;
        let target = work.join("moved");
        std::fs::create_dir_all(&target)?;
        let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
        let _frames = mgr.take_progress_rx();
        mgr.ensure_bt_session().await?;
        if !queued {
            occupy_slot(&mut mgr, "bt", 7, "", true);
            if let Some(run) = mgr.runs.active_mut("bt") {
                run.handle = Some(tokio::spawn(async {}));
            }
            mgr.runs.stop("bt", false, true);
        }
        mgr.invalidate_bt_session().await;
        if queued {
            mgr.resume_task("bt").await;
            assert_eq!(mgr.queue.pending.len(), 1);
        }

        let edit = crate::task_edit::EditTask {
            task_id: "bt".to_owned(),
            expected_revision: crate::task_edit::snapshot(&db, "bt").await?.revision,
            save_dir: Some(target.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let TaskEditStep::Waiting(session) = mgr.begin_task_edit(edit).await? else {
            return Err("the edit must wait for the old session".into());
        };
        if !queued {
            mgr.on_task_done(TaskDone::finished(
                "bt".to_owned(),
                7,
                crate::downloader::outcome::WorkerOutcome::Cancelled,
            ))
            .await;
        }
        settle_bt_rebuild(&mut mgr).await;
        assert!(!mgr.runs.is_active("bt"), "the move has not run yet");
        let TaskEditStep::Started(publish) = mgr.continue_task_edit(session).await? else {
            return Err("the edit must start once the rebuild has settled".into());
        };
        mgr.finish_task_edit(publish.await).await?;

        let row = db.load_task_by_id("bt").await?.ok_or("task row")?;
        assert_eq!(std::path::Path::new(&row.save_dir), target);
        assert!(
            mgr.runs.is_active("bt"),
            "the download continues in the new directory"
        );
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 会话重建期间改保存目录：旧会话关停前仍占着文件，等它结束才搬。任务提前启动过、还留着
/// 未来的定时，也不影响搬完接回做种。
#[cfg(feature = "bt")]
#[tokio::test]
async fn relocating_a_seeder_waits_for_the_session_rebuild()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::download_manager::task_properties::TaskEditStep;

    let (work, port) = bt_test_dir("edit_during_rebuild");
    let db = Db::connect("sqlite::memory:").await?;
    insert_local_seed(&db, &work.join("save")).await;
    let mut row = db.load_task_by_id("seed").await?.ok_or("task row")?;
    row.properties.scheduled_at = crate::auth::now_unix() + 3600;
    sqlx::query("UPDATE tasks SET edit_properties = $1 WHERE id = 'seed'")
        .bind(serde_json::to_string(&row.properties)?)
        .execute(db.pool())
        .await?;
    let target = work.join("moved");
    std::fs::create_dir_all(&target)?;
    let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
    let _frames = mgr.take_progress_rx();
    mgr.ensure_bt_session().await?;
    mgr.invalidate_bt_session().await;

    let edit = crate::task_edit::EditTask {
        task_id: "seed".to_owned(),
        expected_revision: crate::task_edit::snapshot(&db, "seed").await?.revision,
        save_dir: Some(target.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let TaskEditStep::Waiting(session) = mgr.begin_task_edit(edit).await? else {
        return Err("the edit must wait for the old session".into());
    };
    settle_bt_rebuild(&mut mgr).await;
    let TaskEditStep::Started(publish) = mgr.continue_task_edit(session).await? else {
        return Err("the edit must start once the rebuild has settled".into());
    };
    mgr.finish_task_edit(publish.await).await?;

    assert!(target.join("payload.bin").exists());
    assert!(!work.join("save").join("payload.bin").exists());
    let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
    assert_eq!(row.status, 3);
    assert!(
        [SEEDING_STATUS_ACTIVE, crate::model::SEEDING_STATUS_QUEUED].contains(&row.seeding_status)
    );
    mgr.shutdown().await;
    std::fs::remove_dir_all(&work)?;
    Ok(())
}

/// #939 现场：启动续种的本地数据校验尚在途时，会话因监听类设置变更重建。
/// 任务必须在新会话上继续做种（对齐 qBittorrent：改设置不打断做种），
/// 旧会话连同其 runtime 必须真正释放（不 panic、不留继续上传的僵尸会话），
/// 新会话绑回同一端口。
#[cfg(feature = "bt")]
#[tokio::test]
async fn session_rebuild_carries_in_flight_reseed_onto_new_session() {
    let (work, port) = bt_test_dir("rebuild_reseed");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_local_seed(&db, &work.join("save")).await;
    let config = bt_test_config(port);
    let mut mgr = bt_test_manager(db, &work, config.clone());
    mgr.ensure_bt_session().await.expect("BT session");
    let old = mgr.bt_session.clone().expect("live session");
    let web_seed = "http://127.0.0.1:1/payload.bin";
    mgr.add_bt_web_seed("seed", web_seed)
        .await
        .expect("add source to completed task");
    let task = mgr
        .db
        .load_task_by_id("seed")
        .await
        .expect("load task")
        .expect("task row");
    // 启动续种：挂载在 BT runtime 上进行，校验未完成就触发重建。
    mgr.spawn_reseed_from_disk(old.clone(), &task).await;
    let old_session = Arc::downgrade(&old);
    let old_port = old.session().listen_addr().map(|addr| addr.port());
    drop(old);

    mgr.set_bt_config(BtConfig {
        mse_mode: crate::bt_config::BtMseMode::Forced,
        ..config
    });
    mgr.invalidate_bt_session().await;
    settle_bt_rebuild(&mut mgr).await;

    let new = mgr.bt_session.clone().expect("session rebuilt");
    assert_ne!(Arc::as_ptr(&new), old_session.as_ptr(), "a new session");
    assert_eq!(
        new.session().listen_addr().map(|addr| addr.port()),
        old_port,
        "rebuilt session binds the same port"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let row = mgr
            .db
            .load_task_by_id("seed")
            .await
            .expect("load task")
            .expect("task row");
        let registered = new
            .seeding_manager()
            .active_task_ids()
            .await
            .contains(&"seed".to_string());
        if row.seeding_status == SEEDING_STATUS_ACTIVE
            && registered
            && old_session.upgrade().is_none()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "seeding must resume on the new session and the old one must be released \
                 (status={}, registered={registered}, old alive={})",
            row.seeding_status,
            old_session.upgrade().is_some()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let handle = new.cached_handle("seed").await.expect("reseeding handle");
    let live_rows = crate::bt_status::web_seed_rows(handle.web_seeds());
    let live_seed = live_rows
        .iter()
        .find(|seed| seed.url == web_seed)
        .expect("saved source attached to the rebuilt handle");
    let status = mgr.bt_status("seed").await.expect("reseeding status");
    assert_eq!(status.web_seeds.as_slice(), std::slice::from_ref(live_seed));
    drop(handle);

    mgr.shutdown().await;
    drop(new);
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT rebuild test directory cleanup skipped");
    }
}

/// 本地数据校验途中停止做种（单个暂停、全部暂停、随后会话重建）：校验结束后不得继续上传。
#[cfg(feature = "bt")]
#[tokio::test]
async fn stopping_a_seed_during_its_data_check_sticks() -> Result<(), Box<dyn std::error::Error>> {
    for (batch, rebuild) in [(false, false), (true, false), (false, true), (true, true)] {
        let (work, port) = bt_test_dir("stop_during_check");
        let db = Db::connect("sqlite::memory:").await?;
        insert_local_seed(&db, &work.join("save")).await;
        let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
        let _frames = mgr.take_progress_rx();
        mgr.ensure_bt_session().await?;
        let bt = mgr.bt_session.clone().ok_or("live session")?;
        let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
        mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
        if batch {
            mgr.batch_pause_all(&["seed".to_owned()]).await;
        } else {
            mgr.pause_task("seed").await;
        }
        if rebuild {
            mgr.invalidate_bt_session().await;
        }
        while bt.is_reseeding("seed") {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        drop(bt);
        if rebuild {
            settle_bt_rebuild(&mut mgr).await;
        }

        let row = db.load_task_by_id("seed").await?.ok_or("task row")?;
        assert_eq!(
            row.seeding_status,
            crate::bt_seeding::SeedingStopReason::UserStopped.as_i32(),
            "batch={batch} rebuild={rebuild}"
        );
        if let Some(bt) = &mgr.bt_session {
            assert!(bt.seeding_manager().all_task_ids().await.is_empty());
            assert!(!bt.is_reseeding("seed"));
        }
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 没有边车的任务续种时，种子原名处是用户的另一个文件，或文件已不在：只报失败，不改长度、
/// 不新建文件；放回原文件后可以重试。
#[cfg(feature = "bt")]
#[tokio::test]
async fn reseeding_never_changes_a_foreign_file_at_the_torrent_name()
-> Result<(), Box<dyn std::error::Error>> {
    for foreign in [Some(b"user file".to_vec()), None] {
        let (work, port) = bt_test_dir("foreign_seed_file");
        let db = Db::connect("sqlite::memory:").await?;
        insert_local_seed(&db, &work.join("save")).await;
        let file = work.join("save").join("payload.bin");
        let payload = std::fs::read(&file)?;
        match &foreign {
            Some(bytes) => std::fs::write(&file, bytes)?,
            None => std::fs::remove_file(&file)?,
        }
        let mut mgr = bt_test_manager(db.clone(), &work, bt_test_config(port));
        let _frames = mgr.take_progress_rx();
        mgr.ensure_bt_session().await?;
        let bt = mgr.bt_session.clone().ok_or("live session")?;
        for restored in [false, true] {
            if restored {
                std::fs::write(&file, &payload)?;
            }
            let task = db.load_task_by_id("seed").await?.ok_or("task row")?;
            mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
            while bt.is_reseeding("seed") {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let seeding = bt.seeding_manager().all_task_ids().await;
            assert_eq!(seeding.len(), usize::from(restored));
            if !restored {
                assert_eq!(std::fs::read(&file).ok(), foreign);
            }
        }
        drop(bt);
        mgr.shutdown().await;
        std::fs::remove_dir_all(&work)?;
    }
    Ok(())
}

/// 重启续种：磁力任务用会话目录缓存的 `{info_hash}.torrent` 挂载，不向网络要元数据。
/// 测试会话关了 DHT、磁力里的 tracker 不可达——走磁力解析会一直卡在元数据阶段，
/// 断网 / 路由器重启时启动的续种就是这样停在非做种态的。
#[cfg(feature = "bt")]
#[tokio::test]
async fn magnet_reseed_uses_cached_metadata_without_network() {
    let (work, port) = bt_test_dir("magnet_cached_reseed");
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
    let info_hash = librqbit::torrent_from_bytes(&torrent)
        .expect("parse torrent")
        .info_hash
        .as_string();
    let magnet = format!(
        "magnet:?xt=urn:btih:{info_hash}&dn=payload.bin&tr=udp%3A%2F%2F127.0.0.1%3A9%2Fannounce"
    );

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.insert_task(
        "seed",
        &magnet,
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
    db.set_task_seeding_active("seed", 0)
        .await
        .expect("mark seeding");
    let mut mgr = bt_test_manager(db, &work, bt_test_config(port));
    mgr.ensure_bt_session().await.expect("BT session");
    let bt = mgr.bt_session.clone().expect("live session");
    std::fs::write(bt.torrent_path(&info_hash), &torrent).expect("cache torrent");
    let task = mgr
        .db
        .load_task_by_id("seed")
        .await
        .expect("load task")
        .expect("task row");

    // 数据一时读不全：校验失败不能带走缓存的元数据，否则下面放回数据后也挂载不上。
    let mut damaged = payload.clone();
    damaged[..64 * 1024].fill(0);
    std::fs::write(save.join("payload.bin"), &damaged).expect("damage payload");
    mgr.spawn_reseed_from_disk(bt.clone(), &task).await;
    while bt.is_reseeding("seed") {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(bt.seeding_manager().all_task_ids().await.is_empty());
    assert_eq!(
        std::fs::read(bt.torrent_path(&info_hash)).expect("cached torrent"),
        torrent
    );
    std::fs::write(save.join("payload.bin"), &payload).expect("restore payload");
    mgr.spawn_reseed_from_disk(bt.clone(), &task).await;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let row = mgr
            .db
            .load_task_by_id("seed")
            .await
            .expect("load task")
            .expect("task row");
        let registered = bt
            .seeding_manager()
            .active_task_ids()
            .await
            .contains(&"seed".to_string());
        if row.seeding_status == SEEDING_STATUS_ACTIVE && registered {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "offline magnet reseed must seed from the cached metadata \
                 (status={}, message={:?}, registered={registered})",
            row.seeding_status,
            row.seeding_message
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // 另一个任务续种同一种子：报冲突，不能动正在使用的句柄。
    let refused = bt
        .readd_for_seeding(
            "other",
            crate::bt_downloader::TorrentSource::Magnet(magnet.clone()),
            save.to_string_lossy().into_owned(),
            None,
            0,
            None,
        )
        .await;
    assert!(refused.is_err_and(|error| error.contains("managed by task seed")));
    assert!(bt.cached_handle("other").await.is_none());
    let handle = bt.cached_handle("seed").await.expect("seeding handle");
    assert!(handle.stats().finished);
    drop(handle);

    // 两个任务同时续种：先加入的还在校验时，后来的也要看到归属。
    bt.delete_task("seed", false).await.expect("release seed");
    std::fs::write(bt.torrent_path(&info_hash), &torrent).expect("cache torrent");
    let readd = |task_id: &'static str| {
        let bt = bt.clone();
        let source = crate::bt_downloader::TorrentSource::Magnet(magnet.clone());
        let folder = save.to_string_lossy().into_owned();
        bt.clone().runtime_handle().spawn(async move {
            bt.readd_for_seeding(task_id, source, folder, None, 0, None)
                .await
                .map(drop)
        })
    };
    let (first, second) = tokio::join!(readd("seed"), readd("other"));
    let (first, second) = (first.expect("join"), second.expect("join"));
    assert_ne!(first.is_ok(), second.is_ok());
    let refused = first.err().or(second.err()).unwrap_or_default();
    assert!(refused.contains("managed by task"), "{refused}");

    mgr.shutdown().await;
    drop(bt);
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT magnet reseed test directory cleanup skipped");
    }
}

/// 本机做种：为磁盘上已有的文件生成种子，登记为已完成任务并开始做种；
/// `unlimited` 把任务级限制全写成「不限制」，即便全局分享率上限已被超过也不会停。
#[cfg(feature = "bt")]
#[tokio::test(flavor = "multi_thread")]
async fn local_seed_registers_completed_task_and_never_stops_when_unlimited() {
    let (work, port) = bt_test_dir("local_seed");
    let content = work.join("content");
    std::fs::create_dir_all(&content).expect("content dir");
    let file = content.join("payload.bin");
    let payload: Vec<u8> = (0..1024 * 1024_u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    std::fs::write(&file, &payload).expect("payload");
    let bytes = crate::bt_local_seed::build_torrent(&file, &Default::default())
        .await
        .expect("build torrent");
    let plan = crate::bt_local_seed::plan_local_seed(&file, bytes).expect("plan");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let config = BtConfig {
        seed_ratio_limit: 0.0001,
        ..bt_test_config(port)
    };
    let mut mgr = bt_test_manager(db, &work, config);
    let task_id = mgr
        .create_local_seed(
            plan,
            "main".to_owned(),
            crate::bt_local_seed::LocalSeedOptions {
                unlimited: true,
                ..Default::default()
            },
        )
        .await
        .expect("create local seed");

    let load = |mgr: &DownloadManager| {
        let db = mgr.db.clone();
        let task_id = task_id.clone();
        async move {
            db.load_task_by_id(&task_id)
                .await
                .expect("load task")
                .expect("task row")
        }
    };
    let row = load(&mgr).await;
    assert_eq!(row.status, 3);
    assert_eq!(row.file_name, "payload.bin");
    assert_eq!(row.save_dir, content.to_string_lossy());
    assert_eq!(row.total_bytes, payload.len() as i64);
    assert_eq!(row.seed_ratio_limit_milli, -1);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while load(&mgr).await.seeding_status != SEEDING_STATUS_ACTIVE {
        assert!(
            std::time::Instant::now() < deadline,
            "local seed must become active"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // 即便已有上传量、全局分享率上限极低，不限制的任务也不会被停。
    mgr.db
        .add_task_uploaded_bytes(&task_id, payload.len() as i64)
        .await
        .expect("uploaded");
    mgr.tick_seeding_evaluation().await;
    assert_eq!(load(&mgr).await.seeding_status, SEEDING_STATUS_ACTIVE);

    // 同一份数据再做种一次：按 info hash 识别为重复，不创建第二个任务。
    let again_bytes = crate::bt_local_seed::build_torrent(&file, &Default::default())
        .await
        .expect("rebuild torrent");
    let again = crate::bt_local_seed::plan_local_seed(&file, again_bytes).expect("plan again");
    match mgr
        .create_local_seed(again, "main".to_owned(), Default::default())
        .await
    {
        Err(crate::bt_local_seed::LocalSeedError::Duplicate {
            task_id: owner,
            name,
        }) => {
            assert_eq!(owner, task_id);
            assert_eq!(name, "payload.bin");
        }
        other => panic!("expected duplicate, got {other:?}"),
    }

    // 实况：本机做种生成的种子无 tracker，列表来自会话追加（内置公共 tracker）；无人连接时无 peer。
    let status = mgr.bt_status(&task_id).await.expect("bt status");
    assert!(!status.trackers.is_empty());
    assert!(
        status
            .trackers
            .iter()
            .all(|row| row.source == crate::bt_status::TrackerSource::Session)
    );
    assert!(status.peers.is_empty());

    mgr.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT local seed test directory cleanup skipped");
    }
}

#[cfg(feature = "bt")]
#[tokio::test(flavor = "multi_thread")]
async fn local_folder_seed_is_published_as_a_directory() {
    let (work, port) = bt_test_dir("local_folder_seed");
    let folder = work.join("folder.mp4");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("payload.bin"), b"payload").unwrap();
    let bytes = crate::bt_local_seed::build_torrent(&folder, &Default::default())
        .await
        .unwrap();
    let plan = crate::bt_local_seed::plan_local_seed(&folder, bytes).unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let sink = Arc::new(RecordingSink::new());
    let mut manager = bt_test_manager(db.clone(), &work, bt_test_config(port));
    manager.sink = sink.clone();
    let id = manager
        .create_local_seed(
            plan,
            MAIN_QUEUE_ID.to_owned(),
            crate::bt_local_seed::LocalSeedOptions {
                skip_check: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let first = sink.events().into_iter().find_map(|event| match event {
        EngineEvent::TaskChanged(task) if task.task_id == id => Some(task),
        _ => None,
    });
    assert!(first.is_some_and(|task| task.status == 3 && task.is_directory));
    assert!(db.load_task_by_id(&id).await.unwrap().unwrap().is_directory);
    manager.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT local folder seed test directory cleanup skipped");
    }
}

/// 本机做种的「跳过校验」与「超级做种」：数据被改坏一个字节（长度不变）时，跳过校验
/// 照常做种、否则初检失败回退停止并附原因；超级做种开关落库、作用于会话句柄，运行中
/// 可关掉。
#[cfg(feature = "bt")]
#[tokio::test(flavor = "multi_thread")]
async fn local_seed_skip_check_trusts_the_data_and_super_seeding_reaches_the_handle() {
    let (work, port) = bt_test_dir("local_seed_opts");
    let content = work.join("content");
    std::fs::create_dir_all(&content).expect("content dir");
    let mut plans = Vec::new();
    for name in ["trusted.bin", "checked.bin"] {
        let file = content.join(name);
        let payload: Vec<u8> = (0..512 * 1024_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8 ^ name.len() as u8)
            .collect();
        std::fs::write(&file, &payload).expect("payload");
        let bytes = crate::bt_local_seed::build_torrent(&file, &Default::default())
            .await
            .expect("build torrent");
        // 种子生成后改坏一个字节：长度不变，只有哈希校验发现得了。
        let mut damaged = payload;
        damaged[1000] ^= 0xff;
        std::fs::write(&file, &damaged).expect("damage");
        plans.push(crate::bt_local_seed::plan_local_seed(&file, bytes).expect("plan"));
    }
    let checked_plan = plans.pop().expect("checked plan");
    let trusted_plan = plans.pop().expect("trusted plan");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let mut mgr = bt_test_manager(db, &work, bt_test_config(port));
    let trusted = mgr
        .create_local_seed(
            trusted_plan,
            "main".to_owned(),
            crate::bt_local_seed::LocalSeedOptions {
                skip_check: true,
                super_seeding: true,
                ..Default::default()
            },
        )
        .await
        .expect("trusted local seed");
    let checked = mgr
        .create_local_seed(checked_plan, "main".to_owned(), Default::default())
        .await
        .expect("checked local seed");

    let load = |mgr: &DownloadManager, task_id: &str| {
        let db = mgr.db.clone();
        let task_id = task_id.to_owned();
        async move {
            db.load_task_by_id(&task_id)
                .await
                .expect("load task")
                .expect("task row")
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let trusted_row = load(&mgr, &trusted).await;
        let checked_row = load(&mgr, &checked).await;
        if trusted_row.seeding_status == SEEDING_STATUS_ACTIVE
            && checked_row.seeding_message.contains("incomplete")
        {
            assert_ne!(checked_row.seeding_status, SEEDING_STATUS_ACTIVE);
            assert!(trusted_row.bt_super_seeding);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "trusted seed must go active and the checked one must fail its check: \
                 {trusted_row:?} / {checked_row:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let bt = mgr.bt_session.clone().expect("bt session");
    let handle = bt.cached_handle(&trusted).await.expect("trusted handle");
    assert!(handle.super_seeding(), "super seeding reaches the session");
    assert!(
        mgr.set_task_super_seeding(&trusted, false)
            .await
            .expect("switch off")
    );
    assert!(!handle.super_seeding());
    assert!(!load(&mgr, &trusted).await.bt_super_seeding);
    assert!(
        !mgr.set_task_super_seeding("no-such-task", true)
            .await
            .expect("missing task")
    );

    mgr.shutdown().await;
    if let Err(error) = std::fs::remove_dir_all(&work) {
        tracing::debug!(%error, "BT local seed options test directory cleanup skipped");
    }
}

/// 做种状态帧在 actor 之外先落库、再读库发出，同样不得抢在在途整表快照之前。
#[cfg(feature = "bt")]
#[tokio::test]
async fn seeding_progress_waits_for_in_flight_snapshot() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "seed", "/tmp", "seed.bin", 3).await;
    let sink: Arc<RecordingSink> = Arc::new(RecordingSink::new());
    let dyn_sink: Arc<dyn EventSink> = sink.clone();

    let in_flight_snapshot = db.lock_event_order().await;
    let blocked = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        emit_seeding_progress(&db, &dyn_sink, "seed", SEEDING_STATUS_ACTIVE, ""),
    )
    .await;
    assert!(blocked.is_err(), "seeding frame must wait for the snapshot");
    assert!(progress_statuses(&sink).is_empty());

    drop(in_flight_snapshot);
    emit_seeding_progress(&db, &dyn_sink, "seed", SEEDING_STATUS_ACTIVE, "").await;
    assert_eq!(progress_statuses(&sink), [3]);
}
