//! 重新下载、换链与缺失重下。

use super::*;

#[tokio::test]
async fn offline_renewal_cannot_discard_a_new_failed_attempt_at_the_same_url() {
    let dir = unique_filetrack_test_dir("offline_stale_revision");
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "offline-stale";
    let save_dir = dir.to_string_lossy();
    insert_task_at_status(&db, id, &save_dir, "file.bin", 0).await;
    db.set_task_unattended(id).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    let old = db.load_task_by_id(id).await.unwrap().unwrap();

    // A manual retry can fail with the same URL and error before the
    // actor receives the issuance. Its newer bytes must be left alone.
    db.update_task_status(id, 1, "").await.unwrap();
    let partial = download_temp_path(&save_dir, "file.bin");
    std::fs::write(&partial, b"new checkpoint").unwrap();
    db.record_http_partial(id, "file.bin.fdownloading")
        .await
        .unwrap();
    db.commit_http_single_progress(id, 14).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();

    let mut manager = sched_manager(&db, 1);
    assert_eq!(
        manager
            .renew_offline_delivery(
                id,
                old.offline_failure_revision,
                Some(crate::model::OfflineDeliverySource {
                    url: "https://example.com/reissued.bin".into(),
                    headers: HashMap::new(),
                    domain: None,
                }),
                None,
            )
            .await,
        Err("offline-attempt-changed".into())
    );
    let failed = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(failed.url, old.url);
    assert_eq!(failed.status, 4);
    assert_eq!(failed.downloaded_bytes, 14);
    assert_eq!(std::fs::read(partial).unwrap(), b"new checkpoint");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn offline_renewal_database_failure_keeps_both_partials_and_checkpoints() {
    let (dir, db, injector) = sqlite_fault_fixture("offline_checkpoint_failure").await;
    let id = "offline-atomic";
    insert_task_at_status(&db, id, &dir.to_string_lossy(), "file.bin", 4).await;
    db.set_task_unattended(id).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    db.save_audio_url(id, "https://example.com/old-audio")
        .await
        .unwrap();
    db.record_http_partial(id, "file.bin.fdownloading")
        .await
        .unwrap();
    db.commit_http_single_progress(id, 4).await.unwrap();
    db.record_audio_partial(id, "file.audio.m4a.fdownloading")
        .await
        .unwrap();
    db.insert_segments(id, &[(0, 0, 15)]).await.unwrap();
    db.update_segment_progress(id, 0, 4).await.unwrap();
    let filter = format!("hls_filter_{id}");
    db.set_config(&filter, "previous filter").await.unwrap();
    let primary = dir.join("file.bin.fdownloading");
    let audio = dir.join("file.audio.m4a.fdownloading");
    std::fs::write(&primary, b"video").unwrap();
    std::fs::write(&audio, b"audio").unwrap();
    db.checkpoint_audio_partial(id, &audio).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_checkpoint_reset BEFORE DELETE ON config
             WHEN OLD.key = 'hls_filter_offline-atomic'
             BEGIN SELECT RAISE(FAIL, 'checkpoint reset denied'); END",
    )
    .execute(&injector)
    .await
    .unwrap();

    let mut manager = sched_manager(&db, 1);
    let new_source = |url: &str| crate::model::OfflineDeliverySource {
        url: url.into(),
        headers: HashMap::new(),
        domain: None,
    };
    let result = manager
        .renew_offline_delivery(
            id,
            1,
            Some(new_source("https://example.com/new-video")),
            Some(new_source("https://example.com/new-audio")),
        )
        .await;
    assert!(result.unwrap_err().contains("checkpoint reset denied"));
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.url, "http://example.com/file.bin");
    assert_eq!(task.status, 4);
    assert_eq!(task.downloaded_bytes, 4);
    assert_eq!(db.load_segments(id).await.unwrap()[0].downloaded_bytes, 4);
    assert_eq!(std::fs::read(primary).unwrap(), b"video");
    assert_eq!(std::fs::read(audio).unwrap(), b"audio");
    drop(manager);
    injector.close().await;
    db.close().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn offline_renewal_preserves_another_tasks_completed_partial_name() {
    let dir = FiletrackTestDir::new("offline_other_owner");
    let save_dir = dir.0.to_string_lossy();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "renew";
    let partial = "file.bin.fdownloading";
    insert_task_at_status(&db, id, &save_dir, "file.bin", 4).await;
    db.set_task_unattended(id).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    db.record_http_partial(id, partial).await.unwrap();
    db.commit_http_single_progress(id, 4).await.unwrap();
    insert_task_at_status(&db, "other", &save_dir, partial, 3).await;
    std::fs::write(dir.0.join(partial), b"other").unwrap();
    let mut manager = sched_manager(&db, 1);
    let _progress = manager.take_progress_rx().unwrap();
    occupy_slot(&mut manager, "busy", 0, MAIN_QUEUE_ID, false);
    let outcome = manager
        .renew_offline_delivery(
            id,
            1,
            Some(crate::model::OfflineDeliverySource {
                url: "https://example.com/reissued.bin".into(),
                headers: HashMap::new(),
                domain: None,
            }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(outcome, OfflineRenewalOutcome::Renewed);
    assert_eq!(std::fs::read(dir.0.join(partial)).unwrap(), b"other");
}

#[tokio::test]
async fn offline_renewal_succeeds_after_registered_partial_directory_is_removed() {
    let dir = unique_filetrack_test_dir("offline_missing_directory");
    std::fs::create_dir_all(&dir).unwrap();
    let save_dir = dir.to_string_lossy();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "offline-missing-directory";
    insert_task_at_status(&db, id, &save_dir, "file.bin", 4).await;
    db.set_task_unattended(id).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    db.record_http_partial(id, "file.bin.fdownloading")
        .await
        .unwrap();
    db.commit_http_single_progress(id, 4).await.unwrap();
    std::fs::write(download_temp_path(&save_dir, "file.bin"), b"part").unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let mut manager = sched_manager(&db, 1);
    let _progress = manager.take_progress_rx().unwrap();
    occupy_slot(&mut manager, "another-task", 0, MAIN_QUEUE_ID, false);

    let replacement = "https://example.com/reissued.bin";
    let outcome = manager
        .renew_offline_delivery(
            id,
            1,
            Some(crate::model::OfflineDeliverySource {
                url: replacement.into(),
                headers: HashMap::new(),
                domain: None,
            }),
            None,
        )
        .await
        .unwrap();

    assert_eq!(outcome, OfflineRenewalOutcome::Renewed);
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.url, replacement);
    assert_eq!(task.status, 0);
    assert_eq!(task.downloaded_bytes, 0);
}

#[tokio::test]
async fn offline_renewal_publication_busy_preserves_task_and_owned_partial() {
    let dir = unique_filetrack_test_dir("offline_busy");
    std::fs::create_dir_all(&dir).unwrap();
    let save_dir = dir.to_string_lossy();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "offline";
    insert_task_at_status(&db, id, &save_dir, "file.bin", 4).await;
    db.set_task_unattended(id).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    db.record_http_partial(id, "file.bin.fdownloading")
        .await
        .unwrap();
    db.commit_http_single_progress(id, 4).await.unwrap();
    let partial = download_temp_path(&save_dir, "file.bin");
    std::fs::write(&partial, b"part").unwrap();
    let mut manager = sched_manager(&db, 1);
    let gate = crate::temp_file_guard::TempFileGuard::acquire(&partial, "other-writer")
        .await
        .unwrap();

    let outcome = manager
        .renew_offline_delivery(
            id,
            1,
            Some(crate::model::OfflineDeliverySource {
                url: "https://example.com/reissued.bin".into(),
                headers: HashMap::new(),
                domain: None,
            }),
            None,
        )
        .await
        .unwrap();

    assert_eq!(outcome, OfflineRenewalOutcome::PublicationBusy);
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.url, "http://example.com/file.bin");
    assert_eq!(task.status, 4);
    assert_eq!(task.error_message, "HTTP 403");
    assert_eq!(task.downloaded_bytes, 4);
    assert_eq!(std::fs::read(&partial).unwrap(), b"part");
    drop(gate);
    std::fs::remove_dir_all(dir).unwrap();
}

/// daemon 重启：开启启动恢复时 Boost 连同让位登记一并恢复；关闭时 Boost 结束，
/// 让位任务与被中断任务同等保持暂停，持久化状态随之清除。
#[tokio::test]
async fn boost_survives_restart_per_auto_resume_setting() {
    for auto_resume in [true, false] {
        let db = Db::connect("sqlite::memory:")
            .await
            .expect("connect mem db");
        db.seed_builtin_queues().await.expect("seed");
        for id in ["boosted", "yielded"] {
            insert_paused_task_in_queue(&db, id, "").await;
            db.update_task_status(id, 1, "").await.expect("running");
        }
        let mut before = sched_manager(&db, 4);
        before.load_queues().await;
        occupy_slot(&mut before, "boosted", 1, "", false);
        occupy_slot(&mut before, "yielded", 2, "", false);
        before
            .set_priority_task("boosted".into())
            .await
            .expect("boost");
        assert_eq!(before.auto_paused_ids, vec!["yielded".to_string()]);
        cancel_all_active(&before);
        drop(before);

        db.set_config(
            "auto_resume_on_start",
            if auto_resume { "true" } else { "false" },
        )
        .await
        .expect("config");
        let reset = db.reset_incomplete_tasks_to_paused().await.expect("reset");
        assert_eq!(reset, vec!["boosted".to_string()]);
        let mut after = sched_manager(&db, 4);
        after.load_queues().await;
        after.resume_on_start(reset).await;

        if auto_resume {
            assert_eq!(after.priority_task_id.as_deref(), Some("boosted"));
            assert_eq!(after.auto_paused_ids, vec!["yielded".to_string()]);
            assert!(after.runs.is_active("boosted"));
            assert!(!after.runs.is_active("yielded"));
            assert!(
                db.get_config("boost_state").await.expect("read").is_some(),
                "恢复后的 Boost 重新持久化"
            );
        } else {
            assert!(after.priority_task_id.is_none());
            assert!(after.runs.is_idle());
            assert!(db.get_config("boost_state").await.expect("read").is_none());
        }
        cancel_all_active(&after);
    }
}

/// 任何一步被强杀，让位名单都在库里：先登记再暂停，恢复完才删。
#[tokio::test]
async fn boost_state_covers_every_yielded_task() -> Result<(), Box<dyn std::error::Error>> {
    boost_state_covers_yielded(false).await?;
    boost_state_covers_yielded(true).await
}

async fn boost_state_covers_yielded(by_batch: bool) -> Result<(), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    db.seed_builtin_queues().await?;
    for id in ["boosted", "yielded"] {
        insert_paused_task_in_queue(&db, id, "").await;
        db.update_task_status(id, 1, "").await?;
    }
    for guard in [
        "CREATE TRIGGER list_before_pause BEFORE UPDATE OF status ON tasks \
         WHEN NEW.id = 'yielded' AND NEW.status = 2 AND NOT EXISTS (SELECT 1 FROM config \
         WHERE key = 'boost_state' AND value LIKE '%yielded%') \
         BEGIN SELECT RAISE(FAIL, 'yielded task is not listed'); END",
        "CREATE TRIGGER resume_before_clear BEFORE DELETE ON config \
         WHEN OLD.key = 'boost_state' AND EXISTS (SELECT 1 FROM tasks \
         WHERE id = 'yielded' AND status = 2) \
         BEGIN SELECT RAISE(FAIL, 'yielded task is still paused'); END",
    ] {
        sqlx::query(guard).execute(db.pool()).await?;
    }
    let mut manager = sched_manager(&db, 4);
    manager.load_queues().await;
    occupy_slot(&mut manager, "boosted", 1, "", false);
    occupy_slot(&mut manager, "yielded", 2, "", false);
    manager.set_priority_task("boosted".into()).await?;
    let status = |row: Option<crate::model::TaskInfo>| row.map(|task| task.status);
    assert_eq!(status(db.load_task_by_id("yielded").await?), Some(2));
    // 旧 worker 退出后，取消 Boost 才能立即重新起跑。
    manager
        .on_task_done(TaskDone::finished(
            "yielded".into(),
            2,
            crate::downloader::outcome::WorkerOutcome::Cancelled,
        ))
        .await;

    if by_batch {
        manager.batch_pause(&["boosted".to_owned()]).await;
    } else {
        manager.set_priority_task(String::new()).await?;
    }
    assert_ne!(status(db.load_task_by_id("yielded").await?), Some(2));
    assert!(db.get_config("boost_state").await?.is_none());
    cancel_all_active(&manager);
    Ok(())
}

/// 换源成功面：暂停/错误任务可换同协议新地址，进度/分段不受影响；
/// error 任务的历史 `error_message` 被清空但 status 不变（留给调用方
/// 另行触发续传/重试）。thunder:// 新地址先解出真实地址再落库。
#[tokio::test]
async fn change_task_url_updates_url_and_clears_error_message() {
    let dir = unique_filetrack_test_dir("change_url_ok");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "u-paused", &save_dir, "a.bin", 2).await;
    insert_task_at_status(&db, "u-error", &save_dir, "b.bin", 4).await;
    db.update_task_status("u-error", 4, "boom")
        .await
        .expect("set error message");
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

    mgr.change_task_url("u-paused", "HtTpS://example.com/New.bin?token=A%2FB", None)
        .await
        .expect("change paused task url");
    let t = db
        .load_task_by_id("u-paused")
        .await
        .expect("load")
        .expect("task");
    assert_eq!(t.url, "https://example.com/New.bin?token=A%2FB");
    assert_eq!(t.status, 2, "paused status must be left untouched");
    let properties = crate::task_edit::snapshot(&db, "u-paused").await.unwrap();
    assert!(properties.capabilities.request);
    assert!(properties.capabilities.proxy);

    // thunder:// 新地址：落库的是解出的真实地址，且历史错误信息被清空。
    let thunder_url = "thunder://QUFodHRwOi8vZXhhbXBsZS5jb20vZmlsZS56aXBaWg==";
    mgr.change_task_url("u-error", thunder_url, None)
        .await
        .expect("change error task url via thunder link");
    let t = db
        .load_task_by_id("u-error")
        .await
        .expect("load")
        .expect("task");
    assert_eq!(t.url, "http://example.com/file.zip");
    assert_eq!(t.status, 4, "error status must be left untouched");
    assert!(
        t.error_message.is_empty(),
        "historical error_message must be cleared"
    );

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[tokio::test]
async fn change_task_url_reports_credential_and_checkpoint_rejections() {
    let dir = FiletrackTestDir::new("change_url_resume_rejections");
    let save_dir = dir.0.to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);

    for (id, url, replacement, error) in [
        (
            "protected",
            "https://example.com/file.bin",
            "https://other.example/file.bin",
            "credential-origin-mismatch",
        ),
        (
            "manifest",
            "https://example.com/old.mpd",
            "https://example.com/new.mpd",
            "checkpoint-unsupported",
        ),
        // 换源会从头录制，清空已录的直播内容。
        (
            "live",
            "https://example.com/live.m3u8?sign=old",
            "https://example.com/live.m3u8?sign=new",
            "checkpoint-unsupported",
        ),
    ] {
        db.insert_task(id, url, "file.bin", save_dir, 1, 16, "", "", "", 2)
            .await
            .unwrap();
        if id == "protected" {
            db.set_task_request_context(id, "", "https://example.com/downloads", "")
                .await
                .unwrap();
        } else {
            db.update_task_progress(id, 8).await.unwrap();
        }
        if id == "live" {
            db.set_config("hls_resume_live", "4:8:4:live1|")
                .await
                .unwrap();
        }
        assert_eq!(
            manager.change_task_url(id, replacement, None).await,
            Err(error.to_owned())
        );
        let unchanged = db.load_task_by_id(id).await.unwrap().unwrap();
        assert_eq!(unchanged.url, url);
    }
}

/// 换源拒绝面：活跃/完成/BT 任务、跨协议换源、空地址——全部返回稳定
/// 错误码且不落库。
#[tokio::test]
async fn change_task_url_rejects_active_completed_bt_and_protocol_mismatch() {
    let dir = unique_filetrack_test_dir("change_url_reject");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "c1", &save_dir, "a.bin", 2).await;
    insert_task_at_status(&db, "c-done", &save_dir, "b.bin", 3).await;
    db.insert_task(
        "c-bt",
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
        sink,
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    assert_eq!(
        mgr.change_task_url("c-done", "http://example.com/new.bin", None)
            .await,
        Err("task-completed".to_string())
    );
    assert_eq!(
        mgr.change_task_url("c-bt", "http://example.com/new.bin", None)
            .await,
        Err("bt-unsupported".to_string())
    );
    assert_eq!(
        mgr.change_task_url("c1", "ftp://example.com/new.bin", None)
            .await,
        Err("protocol-mismatch".to_string())
    );
    assert_eq!(
        mgr.change_task_url("c1", "  ", None).await,
        Err("invalid-url".to_string())
    );
    assert_eq!(
        mgr.change_task_url("ghost", "http://example.com/new.bin", None)
            .await,
        Err("not-found".to_string())
    );
    // 音轨地址：只对已有音轨的任务有效，且须与旧地址同协议分类。
    assert_eq!(
        mgr.change_task_url(
            "c1",
            "http://example.com/file.bin",
            Some("http://example.com/a2.m4a")
        )
        .await,
        Err("audio-unsupported".to_string())
    );
    db.save_audio_url("c1", "http://example.com/a1.m4a")
        .await
        .expect("save audio");
    assert_eq!(
        mgr.change_task_url(
            "c1",
            "http://example.com/file.bin",
            Some("ftp://example.com/a2.m4a")
        )
        .await,
        Err("protocol-mismatch".to_string())
    );
    // 视频地址不变、只换音轨：写入新音轨地址。
    assert_eq!(
        mgr.change_task_url(
            "c1",
            "http://example.com/file.bin",
            Some(" http://example.com/a2.m4a ")
        )
        .await,
        Ok(())
    );
    assert_eq!(
        db.load_audio_url("c1").await.expect("load audio"),
        Some("http://example.com/a2.m4a".to_string())
    );
    mgr.runs.insert_active(
        "c1".to_string(),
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
    assert_eq!(
        mgr.change_task_url("c1", "http://example.com/new.bin", None)
            .await,
        Err("task-active".to_string())
    );
    // 全部被拒：原地址保持不变。
    let t = db.load_task_by_id("c1").await.expect("load").expect("task");
    assert_eq!(t.url, "http://example.com/file.bin");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// FluxDown #11 核心契约：completed 任务的目标文件消失后 `file_missing`
/// 落库为 true 并定向上报 `FileMissingChanged`；文件移回后无棘轮地翻回
/// false 并再次上报（双向自愈）。文件仍存在时不落库变化、不发事件。
#[tokio::test]
async fn scan_missing_files_round_trip_self_heals_when_file_returns() {
    let dir = unique_filetrack_test_dir("scan_roundtrip");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let file_name = "movie.mp4";
    let file_path = dir.join(file_name);
    std::fs::write(&file_path, b"data").expect("write test file");
    let save_dir = dir.to_string_lossy().to_string();

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "t-roundtrip", &save_dir, file_name, 3).await;

    let sink = Arc::new(RecordingSink::new());

    // (a) 文件仍在：不落库变化、不发事件。
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        noop_cleanup_tx(),
    )
    .await;
    let task = db
        .load_task_by_id("t-roundtrip")
        .await
        .expect("load")
        .expect("task present");
    assert!(
        !task.file_missing,
        "file_missing must stay false while the file exists"
    );
    assert!(
        sink.events().is_empty(),
        "no-change scan must not emit FileMissingChanged"
    );

    // (b) 文件被删：翻为 true，发一次事件。
    std::fs::remove_file(&file_path).expect("delete test file");
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        noop_cleanup_tx(),
    )
    .await;
    let task = db
        .load_task_by_id("t-roundtrip")
        .await
        .expect("load")
        .expect("task present");
    assert!(
        task.file_missing,
        "file_missing must flip true once the file disappears"
    );
    let events = sink.events();
    assert_eq!(
        events.len(),
        1,
        "exactly one FileMissingChanged expected after deletion"
    );
    match &events[0] {
        EngineEvent::FileMissingChanged(changes) => {
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0], ("t-roundtrip".to_string(), true));
        }
        other => panic!("expected FileMissingChanged(true), got {other:?}"),
    }

    // (c) 文件移回：翻回 false，再发一次事件（双向自愈，无棘轮）。
    std::fs::write(&file_path, b"data").expect("recreate test file");
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        noop_cleanup_tx(),
    )
    .await;
    let task = db
        .load_task_by_id("t-roundtrip")
        .await
        .expect("load")
        .expect("task present");
    assert!(
        !task.file_missing,
        "file_missing must self-heal back to false once the file returns"
    );
    let events = sink.events();
    assert_eq!(
        events.len(),
        2,
        "second FileMissingChanged expected after the file returns"
    );
    match &events[1] {
        EngineEvent::FileMissingChanged(changes) => {
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0], ("t-roundtrip".to_string(), false));
        }
        other => panic!("expected FileMissingChanged(false), got {other:?}"),
    }

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// R7 回归：非 completed 任务（status=1，下载中）即便目标文件不存在也
/// 绝不能被文件跟踪标记——下载中的文件本就还没落地，误标会在 UI 上产生
/// 假的"文件已丢失"提示。
#[tokio::test]
async fn scan_missing_files_never_marks_downloading_task_with_missing_file() {
    let dir = unique_filetrack_test_dir("scan_downloading");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "t-downloading", &save_dir, "movie.mp4", 1).await;

    let sink = Arc::new(RecordingSink::new());
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        noop_cleanup_tx(),
    )
    .await;

    let task = db
        .load_task_by_id("t-downloading")
        .await
        .expect("load")
        .expect("task present");
    assert!(
        !task.file_missing,
        "status != 3 tasks must never be scanned or marked missing"
    );
    assert!(sink.events().is_empty());

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// 同名竞态回归：一个 completed 任务与一个 active(downloading) 任务共享
/// 同一 `(save_dir, file_name)`（例如用户删除文件后用同名重新发起下
/// 载）。目标文件在磁盘上不存在时，completed 任务必须被跳过而不是被误
/// 标为丢失——它的"丢失"只是因为 active 任务尚未把文件写回原处。
#[tokio::test]
async fn scan_missing_files_skips_completed_task_when_active_task_shares_path() {
    let dir = unique_filetrack_test_dir("scan_race");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let file_name = "movie.mp4"; // 磁盘上不存在

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "t-completed-stale", &save_dir, file_name, 3).await;
    insert_task_at_status(&db, "t-active-redownload", &save_dir, file_name, 1).await;

    let sink = Arc::new(RecordingSink::new());
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        noop_cleanup_tx(),
    )
    .await;

    let completed = db
        .load_task_by_id("t-completed-stale")
        .await
        .expect("load")
        .expect("task present");
    assert!(
        !completed.file_missing,
        "completed task sharing a target path with an active task must be skipped"
    );
    assert!(sink.events().is_empty());

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// 缺失文件重下：启动前原子清空旧传输进度、完成信息与段行。
/// 占满下载槽，避免新 worker 在断言前修改这些字段。
#[tokio::test]
async fn missing_file_restart_resets_progress_and_checkpoints() {
    let dir = unique_filetrack_test_dir("restart_reset");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.insert_task(
        "t-restart",
        "http://127.0.0.1:1/x.bin",
        "done.bin",
        &save_dir,
        1,
        4096,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task");
    db.update_task_progress("t-restart", 4096)
        .await
        .expect("seed progress");
    db.update_task_status("t-restart", 3, "")
        .await
        .expect("mark completed");
    db.update_task_file_missing("t-restart", true)
        .await
        .expect("flag missing");
    db.insert_segments("t-restart", &[(0, 0, 4095)])
        .await
        .expect("insert segments");

    let mut mgr = sched_manager(&db, 1);
    occupy_slot(&mut mgr, "busy", 1, "", false);

    mgr.restart_missing_task_file("t-restart")
        .await
        .expect("restart missing file");

    let task = db
        .load_task_by_id("t-restart")
        .await
        .expect("load")
        .expect("task present");
    assert_eq!(task.downloaded_bytes, 0, "进度必须归零");
    assert_eq!(task.total_bytes, 0, "总大小必须归零，重下时重新探测");
    assert_eq!(task.file_clear_state, FileClearState::RestartPending);
    assert_eq!(task.completed_at, "", "completed_at 必须清空");
    assert!(
        db.load_segments("t-restart")
            .await
            .expect("load segments")
            .is_empty(),
        "段行必须清空，否则重下会按旧布局续传"
    );
    assert_eq!(task.status, 0);
    assert!(mgr.queue.pending.iter().any(|q| q.task_id == "t-restart"));
    cancel_all_active(&mgr);

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[tokio::test]
async fn scan_missing_files_publishes_real_directory_kind_not_filename_guess() {
    let dir = unique_filetrack_test_dir("journey-directory-kind");
    std::fs::create_dir_all(dir.join("course.mp4")).unwrap();
    std::fs::write(dir.join("README"), b"ordinary file").unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let save_dir = dir.to_string_lossy().into_owned();
    insert_task_at_status(&db, "directory", &save_dir, "course.mp4", 3).await;
    insert_task_at_status(&db, "file", &save_dir, "README", 3).await;
    let sink = Arc::new(RecordingSink::new());
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        noop_cleanup_tx(),
    )
    .await;
    assert!(
        db.load_task_by_id("directory")
            .await
            .unwrap()
            .unwrap()
            .is_directory
    );
    assert!(
        !db.load_task_by_id("file")
            .await
            .unwrap()
            .unwrap()
            .is_directory
    );
    assert!(sink.events().iter().any(|event| matches!(event,
            EngineEvent::TaskDirectoriesChanged(updates)
                if updates.iter().any(|update| update.task_id == "directory" && update.is_directory))));
    let before = sink.events().len();
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        noop_cleanup_tx(),
    )
    .await;
    assert_eq!(
        sink.events().len(),
        before,
        "unchanged scans must stay silent"
    );
    db.pool().close().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn redownload_cleared_file_does_not_reuse_stale_outputs_or_checkpoints() {
    let (base, server) = redownload_test_server(None, None).await;
    // Immediate HTTP, queued track pair, and a queued track pair restored on startup.
    for (pair, recover) in [(false, false), (true, false), (true, true)] {
        let dir = unique_filetrack_test_dir("fresh_redownload");
        std::fs::create_dir_all(&dir).expect("create save directory");
        let db = Db::connect("sqlite::memory:").await.expect("test database");
        let id = "same-task";
        db.insert_task(
            id,
            &format!("{base}/video"),
            "done.mp4",
            &dir.to_string_lossy(),
            1,
            9,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert task");
        if pair {
            db.save_audio_url(id, &format!("{base}/audio"))
                .await
                .expect("save track URL");
            // Force the documented two-file fallback without depending on system ffmpeg.
            let unusable_ffmpeg = dir.join("unusable-ffmpeg");
            std::fs::write(&unusable_ffmpeg, b"not an executable").expect("ffmpeg fixture");
            db.set_config(
                crate::components::CONFIG_FFMPEG_PATH,
                &unusable_ffmpeg.to_string_lossy(),
            )
            .await
            .expect("configure ffmpeg");
        }
        db.update_task_status(id, 3, "")
            .await
            .expect("complete task");
        std::fs::write(dir.join("done.mp4"), b"completed").expect("seed original output");
        let mut manager = sched_manager(&db, 1);
        manager.clear_task_file(id).await.expect("only delete file");

        let mut unrelated = vec![
            ("done.mp4", b"old video"),
            ("done.mp4.fdownloading", b"old bytes"),
        ];
        if pair {
            // The first numbered video name is free, but its audio temp is not.
            unrelated.push(("done (1).audio.m4a.fdownloading", b"old audio"));
            unrelated.push(("done.audio.m4a", b"old audio"));
            unrelated.push(("done.audio.m4a.fdownloading", b"old audio"));
        }
        for (name, bytes) in &unrelated {
            std::fs::write(dir.join(name), bytes).expect("seed unrelated file");
        }
        let resume_key = "hls_resume_same-task";
        db.set_config(resume_key, "2:5")
            .await
            .expect("seed checkpoint");
        if pair {
            occupy_slot(&mut manager, "busy", 1, "", false);
        }
        manager
            .restart_missing_task_file(id)
            .await
            .expect("redownload");
        if pair {
            assert!(manager.queue.pending.iter().any(|task| task.task_id == id));
            // The stale checkpoint must be gone before the new pair can
            // write its own checkpoint and finalized marker to this key.
            assert!(db.get_config(resume_key).await.unwrap().is_none());
            assert_eq!(std::fs::read(dir.join("done.mp4")).unwrap(), b"old video");
            let busy = manager.runs.release("busy").expect("occupied slot");
            busy.token.cancel();
            if recover {
                db.set_config("auto_resume_on_start", "true")
                    .await
                    .expect("enable startup resume");
                let reset = db
                    .reset_incomplete_tasks_to_paused()
                    .await
                    .expect("restore queued tasks on startup");
                manager = sched_manager(&db, 1);
                manager.auto_resume_on_start(reset).await;
            } else {
                manager.drain_queue().await;
            }
        }
        let mut done_rx = manager.take_done_rx().expect("done receiver");
        let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
            .await
            .expect("redownload timed out")
            .expect("redownload completed");
        assert_eq!(done.task_id, id);
        manager.on_task_done(done).await;
        let task = db
            .load_task_by_id(id)
            .await
            .unwrap()
            .expect("same task record");
        assert_eq!(task.status, 3, "{}", task.error_message);
        // A from-zero restart probes like a fresh start: Range evidence must not be
        // downgraded, or later resumes lose CDN aggregation and single-stream gap resume.
        assert!(db.get_task_range_verified(id).await.unwrap());
        let expected_name = if pair { "done (2).mp4" } else { "done (1).mp4" };
        assert_eq!(task.file_name, expected_name);
        assert_eq!(
            std::fs::read(dir.join(expected_name)).unwrap(),
            b"new video"
        );
        if pair {
            assert_eq!(
                std::fs::read(dir.join("done (2).audio.m4a")).unwrap(),
                b"new audio"
            );
        } else {
            assert!(db.get_config(resume_key).await.unwrap().is_none());
        }
        for (name, bytes) in unrelated {
            assert_eq!(std::fs::read(dir.join(name)).unwrap().as_slice(), bytes);
        }
        std::fs::remove_dir_all(dir).expect("remove test directory");
    }
    server.abort();
}

#[tokio::test]
async fn redownload_path_edit_allowed_in_queue_but_rejected_during_prelude() {
    use crate::task_edit::{self, EditTask};

    let (release, gate) = tokio::sync::oneshot::channel();
    let (base, server) = redownload_test_server(None, Some(gate)).await;
    let temp = FiletrackTestDir::new("redownload_path_edit");
    let dir = temp.0.as_path();
    let queued_dir = dir.join("queued");
    let rejected_dir = dir.join("rejected");
    std::fs::create_dir_all(&queued_dir).unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "redownload-edit";
    db.insert_task(
        id,
        &format!("{base}/video"),
        "original.bin",
        &dir.to_string_lossy(),
        1,
        9,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();
    db.update_task_status(id, 3, "").await.unwrap();
    std::fs::write(dir.join("original.bin"), b"completed").unwrap();

    let mut manager = sched_manager(&db, 1);
    occupy_slot(&mut manager, "busy", 1, "", false);
    manager.clear_task_file(id).await.unwrap();
    manager.restart_missing_task_file(id).await.unwrap();
    let queued = task_edit::snapshot(&db, id).await.unwrap();
    assert!(matches!(
        manager
            .begin_task_edit(EditTask {
                task_id: id.into(),
                expected_revision: queued.revision,
                save_dir: Some(queued_dir.to_string_lossy().into_owned()),
                // An extensionless name makes the prelude probe before binding.
                file_name: Some("queued".into()),
                ..Default::default()
            })
            .await
            .unwrap(),
        super::super::task_properties::TaskEditStep::Applied
    ));

    #[cfg(feature = "plugins")]
    {
        db.set_task_resolver(id, "test@plugin").await.unwrap();
        // Feed the same reentry slot filled by handle_resolve_ready. The
        // alternate response body proves the resolver result was applied.
        manager.resume_applied.insert(
            id.to_owned(),
            crate::plugin::ResolveResult {
                url: format!("{base}/audio"),
                file_name: Some("plugin-choice.mp4".to_owned()),
                ..Default::default()
            },
        );
    }

    let busy = manager.runs.release("busy").expect("occupied slot");
    busy.token.cancel();
    manager.drain_queue().await;
    assert!(
        manager
            .runs
            .active(id)
            .is_some_and(|run| run.handle.is_some())
    );
    let pending = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(pending.file_clear_state, FileClearState::RestartPending);
    let move_patch = task_edit::storage_move(&db, id, &rejected_dir.to_string_lossy())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        manager.begin_task_edit(move_patch).await,
        Err(error) if error == "edit-busy"
    ));
    let running = task_edit::snapshot(&db, id).await.unwrap();
    assert!(matches!(
        manager
            .begin_task_edit(EditTask {
                task_id: id.into(),
                expected_revision: running.revision,
                file_name: Some("rejected.bin".into()),
                ..Default::default()
            })
            .await,
        Err(error) if error == "edit-busy"
    ));

    release.send(()).expect("release prelude response");
    let mut done_rx = manager.take_done_rx().unwrap();
    let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
        .await
        .expect("redownload timed out")
        .expect("redownload completed");
    assert_eq!(done.task_id, id);
    manager.on_task_done(done).await;
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(Path::new(&task.save_dir), queued_dir);
    assert_eq!(
        Path::new(&task.file_name).file_stem(),
        Some(std::ffi::OsStr::new("queued"))
    );
    assert_eq!(
        std::fs::read(queued_dir.join(&task.file_name)).unwrap(),
        if cfg!(feature = "plugins") {
            b"new audio"
        } else {
            b"new video"
        }
    );
    assert!(!dir.join("original.bin").exists());
    assert!(!queued_dir.join("rejected.bin").exists());
    assert!(!rejected_dir.exists());
    server.abort();
}

#[tokio::test]
async fn browser_only_redownload_never_authorizes_recreation() {
    let dir = FiletrackTestDir::new("browser_only_redownload");
    let output = dir.0.join("done.bin");
    std::fs::write(&output, b"original").unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    db.insert_task(
        "done",
        "blob:https://example.com/artifact",
        "done.bin",
        dir.0.to_str().unwrap(),
        1,
        8,
        "",
        MAIN_QUEUE_ID,
        "",
        3,
    )
    .await
    .unwrap();
    let mut manager = sched_manager(&db, 1);
    assert!(matches!(
        manager.try_restart_missing_task_file("done").await,
        Err(crate::error::DownloadError::BrowserRequestRequired)
    ));
    assert_eq!(db.load_task_by_id("done").await.unwrap().unwrap().status, 3);
    assert_eq!(std::fs::read(output).unwrap(), b"original");
}

#[tokio::test]
async fn moving_completed_missing_source_never_relinks_to_destination() {
    let dir = unique_filetrack_test_dir("move_missing_completed_source");
    let destination = dir.join("destination");
    std::fs::create_dir_all(&destination).unwrap();
    let unrelated = destination.join("done.bin");
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let save_dir = dir.to_string_lossy();
    insert_task_at_status(&db, "done", &save_dir, "done.bin", 3).await;
    let patch = crate::task_edit::storage_move(&db, "done", &destination.to_string_lossy())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        manager.begin_task_edit(patch).await,
        Err(error) if error == "missing-source-file"
    ));
    let task = db.load_task_by_id("done").await.unwrap().unwrap();
    assert_eq!(task.save_dir, save_dir);
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"unrelated");
    std::fs::remove_dir_all(dir).unwrap();
}
