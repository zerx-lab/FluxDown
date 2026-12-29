//! 删除任务、清除文件与失败回收。

use super::*;

#[cfg(feature = "bt")]
async fn saturated_deletion_manager(ids: &[&'static str]) -> DownloadManager {
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let mut manager = sched_manager(&db, ids.len());
    let (tx, rx) = mpsc::channel(1);
    manager.receipts = Receipts::new(rx);
    manager.done_tx = tx;
    for &id in ids {
        insert_task_at_status(&db, id, "/tmp", id, 1).await;
        insert_placeholder_active(&mut manager, id, "");
        let run = manager.runs.active_mut(id).expect("registered worker");
        run.is_bt = id == "bt";
        let token = run.token.clone();
        let generation = run.generation;
        let tx = manager.done_tx.clone();
        run.handle = Some(tokio::spawn(async move {
            token.cancelled().await;
            let done = TaskDone::finished(id.to_owned(), generation, WorkerOutcome::Cancelled);
            assert!(send_task_done(&tx, done).await);
        }));
    }
    manager
        .receipts
        .push(TaskDone::committed("older".into(), 1));
    manager
        .done_tx
        .try_send(TaskDone {
            task_id: "bt".into(),
            generation: 1,
            phase: TaskDonePhase::BtRuleDecision(crate::download_manager::bt_rules::test_decision()),
        })
        .expect("decision takes the last slot");
    manager
}

#[cfg(feature = "bt")]
fn assert_stopped_receipts(manager: &mut DownloadManager, ids: &[&str]) {
    assert_eq!(manager.receipts.try_next().expect("older").task_id, "older");
    let decision = manager.receipts.try_next().expect("decision");
    assert!(matches!(decision.phase, TaskDonePhase::BtRuleDecision(_)));
    let mut finished = Vec::new();
    while let Some(done) = manager.receipts.try_next() {
        assert!(matches!(
            done.phase,
            TaskDonePhase::Finished(WorkerOutcome::Cancelled)
        ));
        finished.push(done.task_id);
    }
    finished.sort();
    assert_eq!(finished, ids);
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn single_delete_collects_saturated_worker_receipts() {
    let mut manager = saturated_deletion_manager(&["bt"]).await;
    manager.delete_task("bt", false).await.expect("delete");
    assert!(manager.db.load_task_by_id("bt").await.unwrap().is_none());
    assert_stopped_receipts(&mut manager, &["bt"]);
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn batch_delete_collects_saturated_mixed_worker_receipts() {
    let mut manager = saturated_deletion_manager(&["bt", "http"]).await;
    let result = manager
        .delete_tasks_batch(&["bt".into(), "http".into()], false)
        .await
        .expect("batch delete");
    assert_eq!(result.deleted, 2);
    for id in ["bt", "http"] {
        assert!(manager.db.load_task_by_id(id).await.unwrap().is_none());
    }
    assert_stopped_receipts(&mut manager, &["bt", "http"]);
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn shutdown_collects_saturated_mixed_worker_receipts() {
    let mut manager = saturated_deletion_manager(&["bt", "http"]).await;
    manager.shutdown().await;
    assert_stopped_receipts(&mut manager, &["bt", "http"]);
}

#[cfg(feature = "plugins")]
#[tokio::test]
async fn download_failure_diagnostics_flush_unreported_failures_and_forget_deleted_tasks() {
    let (mut mgr, _retries) = diagnostic_manager(&[
        ("already-warned", "first failure"),
        ("at-shutdown", "second failure"),
        ("deleted-one", "deleted failure"),
        ("deleted-batch", "deleted batch failure"),
    ])
    .await;
    let mut events = mgr.take_plugin_retry_rx().expect("plugin events");
    let log = FailureDiagnosticLog::default();
    let _subscriber = log.capture();

    let now = tokio::time::Instant::now();
    for (task_id, deadline) in [
        ("already-warned", now),
        ("at-shutdown", now + Duration::from_secs(3600)),
        ("deleted-one", now + Duration::from_secs(3600)),
        ("deleted-batch", now + Duration::from_secs(3600)),
    ] {
        mgr.defer_failure_diagnostic(
            task_id,
            1,
            vec![tokio::spawn(std::future::pending::<()>())],
            deadline,
        );
    }
    mgr.handle_plugin_retry_event(next_diagnostic_event(&mut events).await)
        .await;
    mgr.delete_task("deleted-one", false)
        .await
        .expect("delete one");
    let batch = mgr
        .delete_tasks_batch(&["deleted-batch".to_owned()], false)
        .await
        .expect("delete batch");
    assert_eq!((batch.deleted, batch.failed), (1, 0));
    assert_eq!(mgr.pending_failure_diagnostics.len(), 2);

    mgr.shutdown().await;
    assert!(mgr.pending_failure_diagnostics.is_empty());
    let logs = log.text();
    assert_eq!(
        logs.matches("plugin retry decision pending").count(),
        2,
        "{logs}"
    );
    for expected in [
        "already-warned",
        "at-shutdown",
        "second failure",
        "shutdown",
    ] {
        assert!(logs.contains(expected), "{logs}");
    }
    for unexpected in ["deleted-one", "deleted-batch", "download failed"] {
        assert!(!logs.contains(unexpected), "{logs}");
    }
}

#[tokio::test]
async fn probe_artifact_reports_deleted_file_as_missing() {
    let dir = unique_filetrack_test_dir("probe_deleted");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let file = dir.join("movie.mp4");
    std::fs::write(&file, b"data").expect("write test file");
    std::fs::remove_file(&file).expect("delete test file");

    assert_eq!(probe_artifact(&file).await, Some((true, false)));

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[tokio::test]
async fn pr1241_remaining_cleanup_removes_only_owned_partial_files() {
    let dir = unique_filetrack_test_dir("unfinished_cleanup");
    std::fs::create_dir_all(&dir).unwrap();
    let save_dir = dir.to_string_lossy();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    insert_task_at_status(&db, "paused", &save_dir, "movie.mp4", 2).await;
    insert_task_at_status(&db, "failed", &save_dir, "unstarted.bin", 4).await;
    insert_task_at_status(&db, "completed", &save_dir, "completed.bin", 3).await;
    insert_task_at_status(&db, "active", &save_dir, "active.bin", 1).await;
    db.record_http_partial("paused", "movie.mp4.fdownloading")
        .await
        .unwrap();
    db.record_audio_output("paused", "movie.audio.m4a")
        .await
        .unwrap();
    db.record_audio_partial("paused", "movie.audio.m4a.fdownloading")
        .await
        .unwrap();
    db.add_task_artifact("paused", "published.txt")
        .await
        .unwrap();
    let removes = ["movie.mp4.fdownloading", "movie.audio.m4a.fdownloading"];
    let preserves = [
        "movie.mp4",
        "movie.audio.m4a",
        "published.txt",
        "unstarted.bin.fdownloading",
        "completed.bin",
        "active.bin.fdownloading",
    ];
    for name in removes.into_iter().chain(preserves) {
        std::fs::write(dir.join(name), name).unwrap();
    }
    let mut manager = sched_manager(&db, 1);
    let ids = ["paused", "failed", "completed", "active"].map(str::to_owned);
    let outcome = manager.delete_unfinished_tasks(&ids).await.unwrap();
    assert_eq!(
        (outcome.deleted, outcome.failed, outcome.skipped),
        (2, 0, 2)
    );
    for id in ["paused", "failed"] {
        assert!(db.load_task_by_id(id).await.unwrap().is_none(), "{id}");
    }
    for (id, status) in [("completed", 3), ("active", 1)] {
        assert_eq!(
            db.load_task_by_id(id).await.unwrap().unwrap().status,
            status
        );
    }
    for name in removes {
        assert!(!dir.join(name).exists(), "{name}");
    }
    for name in preserves {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), name.as_bytes());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn pr1241_remaining_cleanup_removes_bt_staging_not_published_payload() {
    let dir = unique_filetrack_test_dir("unfinished_bt_cleanup");
    std::fs::create_dir_all(&dir).unwrap();
    let save_dir = dir.to_string_lossy();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "paused-bt";
    db.insert_task(
        id,
        "magnet:?xt=urn:btih:0123456789012345678901234567890123456789",
        "payload.bin",
        &save_dir,
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();
    db.update_task_status(id, 2, "").await.unwrap();
    let stage = bt_downloader::bt_stage_dir(&save_dir, id);
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join("payload.bin"), b"partial").unwrap();
    let published = dir.join("payload.bin");
    std::fs::write(&published, b"published").unwrap();
    let outcome = sched_manager(&db, 1)
        .delete_unfinished_tasks(&[id.into()])
        .await
        .unwrap();
    assert_eq!((outcome.deleted, outcome.failed), (1, 0));
    assert!(!stage.exists());
    assert_eq!(std::fs::read(published).unwrap(), b"published");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_delete_discards_armed_parked_output_without_publishing() {
    use bt_downloader::{FlatCompletionPaths, FlatFileStamp, FlatMoveDir};

    for (batch, delete_files) in [(false, true), (true, true), (false, false), (true, false)] {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().to_str().unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let id = "parked";
        let name = "payload.bin";
        insert_flat_delete_test_task(&db, id, save_dir, name, 2).await;
        let stage = bt_downloader::bt_stage_dir(save_dir, id);
        std::fs::create_dir_all(&stage).unwrap();
        let observed = "observed.bin";
        let foreign = "foreign.bin";
        let mut intents = HashMap::new();
        for (public_name, source) in [
            (name, "source.bin"),
            (observed, "observed-source.bin"),
            (foreign, "foreign-source.bin"),
        ] {
            let token = uuid::Uuid::new_v4();
            let path = if public_name == name {
                stage.join(format!(".fluxdown-bt-publish-{token}"))
            } else {
                dir.path().join(public_name)
            };
            std::fs::write(&path, b"torrent bytes").unwrap();
            let stamp = FlatFileStamp::read(&path).unwrap().unwrap();
            if public_name == foreign {
                std::fs::rename(&path, path.with_extension("old")).unwrap();
                std::fs::write(&path, b"unrelated").unwrap();
            }
            intents.insert(
                public_name,
                serde_json::json!({
                    "token": token.as_bytes(),
                    "source": source,
                    "staged": stamp,
                    "ready": stamp,
                    "storage": {
                        "save": FlatMoveDir::read(dir.path()).unwrap(),
                        "stage": FlatMoveDir::read(&stage).unwrap(),
                    }
                }),
            );
        }
        let key = FlatCompletionPaths::config_key(id);
        let journal = serde_json::json!({
            "info_hash": "0123456789012345678901234567890123456789",
            "names": {"internal/payload.bin": name},
            "private_publications": intents,
        });
        db.set_config(&key, &journal.to_string()).await.unwrap();

        let mut manager = sched_manager(&db, 1);
        let ids = [id.to_owned()];
        if batch {
            let outcome = if delete_files {
                manager.delete_tasks_batch(&ids, true).await
            } else {
                manager.delete_unfinished_tasks(&ids).await
            }
            .unwrap();
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task(id, delete_files).await.unwrap();
        }
        assert!(
            !dir.path().join(name).exists(),
            "parked output was published"
        );
        if delete_files {
            assert!(!dir.path().join(observed).exists());
        } else {
            assert_eq!(
                std::fs::read(dir.path().join(observed)).unwrap(),
                b"torrent bytes"
            );
        }
        assert_eq!(
            std::fs::read(dir.path().join(foreign)).unwrap(),
            b"unrelated"
        );
        assert!(!stage.exists());
        assert!(db.load_task_by_id(id).await.unwrap().is_none());
        assert!(db.get_config(&key).await.unwrap().is_none());
    }
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_delete_unlinks_only_owned_allowed_flat_outputs_and_plugin_artifacts() {
    use bt_downloader::{FlatCompletionPaths, FlatFileStamp};

    for batch in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().to_str().unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let id = "published";
        let main = "main.bin";
        let artifact = "artifact.bin";
        let plugin = "plugin.txt";
        let owned = "owned.bin";
        let protected = "protected.bin";
        let reserved = "reserved.bin";
        insert_flat_delete_test_task(&db, id, save_dir, main, 3).await;
        insert_task_at_status(&db, "retained", save_dir, protected, 3).await;
        for name in [artifact, plugin] {
            db.add_task_artifact(id, name).await.unwrap();
        }

        let mut published = HashMap::new();
        for name in [main, artifact, owned, protected, reserved] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"torrent bytes").unwrap();
            published.insert(name, FlatFileStamp::read(&path).unwrap().unwrap());
            if matches!(name, "main.bin" | "artifact.bin") {
                // Keep the old object alive so this fixture cannot reuse its file ID.
                std::fs::rename(&path, path.with_extension("old")).unwrap();
                std::fs::write(&path, b"foreign").unwrap();
            }
        }
        std::fs::write(dir.path().join(plugin), b"plugin bytes").unwrap();
        let key = FlatCompletionPaths::config_key(id);
        let journal = serde_json::json!({
            "info_hash": "0123456789012345678901234567890123456789",
            "names": {"internal/main.bin": main, "internal/artifact.bin": artifact},
            "published_files": published,
        });
        db.set_config(&key, &journal.to_string()).await.unwrap();

        let mut manager = sched_manager(&db, 1);
        lock_reserved(&manager.reserved_temp_paths).insert(download_temp_path(save_dir, reserved));
        if batch {
            let outcome = manager
                .delete_tasks_batch(&[id.to_owned()], true)
                .await
                .unwrap();
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task(id, true).await.unwrap();
        }
        for name in [main, artifact] {
            assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"foreign");
        }
        for name in [protected, reserved] {
            assert_eq!(
                std::fs::read(dir.path().join(name)).unwrap(),
                b"torrent bytes"
            );
        }
        for name in [owned, plugin] {
            assert!(!dir.path().join(name).exists(), "{name} survived deletion");
        }
        assert!(db.load_task_by_id(id).await.unwrap().is_none());
        assert!(db.get_config(&key).await.unwrap().is_none());
    }
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_record_only_deletion_cannot_discard_an_armed_output_retirement() {
    use bt_downloader::{FlatCompletionPaths, FlatFileStamp, FlatMoveDir};

    let root = tempfile::tempdir().unwrap();
    let save_dir = root.path().to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "armed-output-delete";
    let name = "main.bin";
    insert_flat_delete_test_task(&db, id, save_dir, name, 3).await;
    let token = uuid::Uuid::new_v4();
    let tombstone = root
        .path()
        .join(format!(".fluxdown-bt-output-retired-{token}"));
    std::fs::write(&tombstone, b"torrent payload").unwrap();
    let key = FlatCompletionPaths::config_key(id);
    let journal = serde_json::json!({
        "info_hash": "fixture",
        "names": {"main.bin": name},
        "output_retirement": {
            "name": name,
            "token": token.as_bytes(),
            "parent": FlatMoveDir::read(root.path()).unwrap(),
            "entry": FlatFileStamp::read(&tombstone).unwrap().unwrap(),
            "settled": false
        }
    })
    .to_string();
    db.set_config(&key, &journal).await.unwrap();

    let mut manager = sched_manager(&db, 1);
    assert!(manager.delete_task(id, false).await.is_err());
    let outcome = manager
        .delete_tasks_batch(&[id.to_owned()], false)
        .await
        .unwrap();
    assert_eq!((outcome.deleted, outcome.failed), (0, 1));
    assert_eq!(
        db.get_config(&key).await.unwrap().as_deref(),
        Some(journal.as_str())
    );
    assert!(db.load_task_by_id(id).await.unwrap().is_some());
    assert_eq!(std::fs::read(&tombstone).unwrap(), b"torrent payload");
    assert!(!root.path().join(name).exists());
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_delete_preserves_files_and_records_when_flat_journal_is_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let save_dir = dir.path().to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "corrupt";
    let name = "main.bin";
    insert_flat_delete_test_task(&db, id, save_dir, name, 3).await;
    let key = bt_downloader::FlatCompletionPaths::config_key(id);
    db.set_config(&key, "{").await.unwrap();
    let output = dir.path().join(name);
    std::fs::write(&output, b"unverified").unwrap();

    let mut manager = sched_manager(&db, 1);
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert!(manager.bt_move_names(&task, true).await.is_err());
    assert!(manager.delete_task(id, true).await.is_err());
    insert_task_at_status(&db, "sibling", save_dir, "sibling.bin", 4).await;
    let outcome = manager
        .delete_tasks_batch(&[id.to_owned(), "sibling".to_owned()], true)
        .await
        .unwrap();
    assert_eq!((outcome.deleted, outcome.failed), (1, 1));
    assert!(db.load_task_by_id(id).await.unwrap().is_some());
    assert_eq!(db.get_config(&key).await.unwrap().as_deref(), Some("{"));
    assert_eq!(std::fs::read(output).unwrap(), b"unverified");
}

/// 下载中的种子只有未避开重名的候选名：不妨碍同名的已完成任务删掉自己的文件。
/// 完成哨兵或平铺记录里有这个名字时归种子：文件是它移出来的，不能跟着旧任务删掉，
/// 即使续跑已把 `file_name` 写回种子原名。
#[tokio::test]
async fn an_unfinished_torrent_does_not_claim_a_finished_file()
-> Result<(), Box<dyn std::error::Error>> {
    let sentinel = ("bt_completion_top_torrent", "movie.mkv");
    let flat = (
        "bt_completion_flat_torrent",
        r#"{"info_hash":"","names":{"m.mkv":"movie.mkv"}}"#,
    );
    for (batch, name, record) in [
        (false, "movie.mkv", None),
        (true, "movie.mkv", None),
        (false, "original", Some(sentinel)),
        (true, "original", Some(sentinel)),
        (false, "original", Some(flat)),
        (true, "original", Some(flat)),
    ] {
        let dir = tempfile::tempdir()?;
        let save_dir = dir.path().to_str().ok_or("utf-8 path")?;
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "done", save_dir, "movie.mkv", 3).await;
        insert_flat_delete_test_task(&db, "torrent", save_dir, name, 4).await;
        db.update_task_progress("torrent", 100).await?;
        if let Some((key, value)) = record {
            db.set_config(key, value).await?;
        }
        let output = dir.path().join("movie.mkv");
        std::fs::write(&output, b"finished")?;
        let mut manager = sched_manager(&db, 1);
        if batch {
            let outcome = manager
                .delete_tasks_batch(&["done".to_owned()], true)
                .await?;
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task("done", true).await?;
        }
        assert_eq!(
            output.exists(),
            record.is_some(),
            "batch={batch} {record:?}"
        );
        assert!(db.load_task_by_id("torrent").await?.is_some());
    }
    Ok(())
}

/// 种子目录里还有别的任务的文件：不能整个删掉，做种与记录也保持原样。
#[tokio::test]
async fn a_torrent_folder_used_by_another_task_is_not_deleted()
-> Result<(), Box<dyn std::error::Error>> {
    for batch in [false, true] {
        let dir = tempfile::tempdir()?;
        let save_dir = dir.path().to_string_lossy().into_owned();
        let folder = dir.path().join("Show");
        std::fs::create_dir(&folder)?;
        std::fs::write(folder.join("episode.mkv"), b"torrent")?;
        std::fs::write(folder.join("other.bin"), b"another task")?;
        let db = Db::connect("sqlite::memory:").await?;
        db.insert_task(
            "bt",
            "torrent-file://show",
            "Show",
            &save_dir,
            1,
            7,
            "",
            "",
            "",
            0,
        )
        .await?;
        db.update_task_status("bt", 3, "").await?;
        insert_task_at_status(&db, "http", &folder.to_string_lossy(), "other.bin", 3).await;

        let mut manager = sched_manager(&db, 1);
        let ids = ["bt".to_owned(), "http".to_owned()];
        if batch {
            let outcome = manager.delete_tasks_batch(&ids[..1], true).await?;
            assert_eq!((outcome.deleted, outcome.failed), (0, 1));
        } else {
            assert!(matches!(
                manager.delete_task("bt", true).await,
                Err(DeleteTaskError::Cleanup(_))
            ));
        }
        assert!(db.load_task_by_id("bt").await?.is_some());
        assert_eq!(std::fs::read(folder.join("episode.mkv"))?, b"torrent");
        assert_eq!(std::fs::read(folder.join("other.bin"))?, b"another task");

        // 两个任务一起删时没有别人的文件，目录照常删除。
        let outcome = manager.delete_tasks_batch(&ids, true).await?;
        assert_eq!((outcome.deleted, outcome.failed), (2, 0));
        assert!(!folder.try_exists()?);
    }
    Ok(())
}

/// 同批里种子目录内的任务没删成：它的记录还在，种子目录也不能连它的文件一起删掉。
#[tokio::test]
async fn a_torrent_folder_is_kept_when_a_task_inside_it_fails_to_delete()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let save_dir = dir.path().to_string_lossy().into_owned();
    let folder = dir.path().join("Show");
    // 产物路径上是一个目录：按文件删除必定失败。
    let blocked = folder.join("other.bin");
    std::fs::create_dir_all(&blocked)?;
    std::fs::write(blocked.join("kept"), b"kept")?;
    std::fs::write(folder.join("episode.mkv"), b"torrent")?;
    let db = Db::connect("sqlite::memory:").await?;
    db.insert_task(
        "bt",
        "torrent-file://show",
        "Show",
        &save_dir,
        1,
        7,
        "",
        "",
        "",
        0,
    )
    .await?;
    db.update_task_status("bt", 3, "").await?;
    insert_task_at_status(&db, "http", &folder.to_string_lossy(), "other.bin", 3).await;

    let mut manager = sched_manager(&db, 1);
    let ids = ["bt".to_owned(), "http".to_owned()];
    let outcome = manager.delete_tasks_batch(&ids, true).await?;
    assert_eq!((outcome.deleted, outcome.failed), (0, 2));
    assert_eq!(std::fs::read(blocked.join("kept"))?, b"kept");
    assert_eq!(std::fs::read(folder.join("episode.mkv"))?, b"torrent");

    // 障碍清除后同一批可以全部删掉。
    std::fs::remove_dir_all(&blocked)?;
    std::fs::write(&blocked, b"another task")?;
    let outcome = manager.delete_tasks_batch(&ids, true).await?;
    assert_eq!((outcome.deleted, outcome.failed), (2, 0));
    assert!(!folder.try_exists()?);
    Ok(())
}

/// 同名的「稍后下载」任务没写过文件：删除已完成任务时文件要真的删掉。
#[tokio::test]
async fn a_task_that_never_ran_does_not_protect_a_finished_file()
-> Result<(), Box<dyn std::error::Error>> {
    for batch in [false, true] {
        let dir = tempfile::tempdir()?;
        let save_dir = dir.path().to_string_lossy().into_owned();
        let output = dir.path().join("movie.mp4");
        std::fs::write(&output, b"video")?;
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "done", &save_dir, "movie.mp4", 3).await;
        insert_task_at_status(&db, "later", &save_dir, "movie.mp4", 2).await;

        let mut manager = sched_manager(&db, 1);
        if batch {
            let outcome = manager
                .delete_tasks_batch(&["done".to_owned()], true)
                .await?;
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task("done", true).await?;
        }
        assert!(!output.try_exists()?, "batch={batch}");
        assert!(db.load_task_by_id("later").await?.is_some());
    }
    Ok(())
}

#[tokio::test]
async fn offline_renewal_clears_pair_checkpoint_without_unlinking_unowned_video_partial() {
    let dir = unique_filetrack_test_dir("offline_pair_ownership");
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "offline-pair";
    insert_task_at_status(&db, id, &dir.to_string_lossy(), "file.bin", 4).await;
    db.set_task_unattended(id).await.unwrap();
    db.update_task_status(id, 4, "HTTP 403").await.unwrap();
    db.update_task_progress(id, 5).await.unwrap();
    db.save_audio_url(id, "https://example.com/old-audio")
        .await
        .unwrap();
    let video = dir.join("file.bin");
    std::fs::write(&video, b"video").unwrap();
    db.record_dash_pair_video_output(id, &video, 5, "")
        .await
        .unwrap();
    db.record_audio_partial(id, "file.audio.m4a.fdownloading")
        .await
        .unwrap();
    db.insert_segments(id, &[(0, 0, 15)]).await.unwrap();
    db.update_segment_progress(id, 0, 4).await.unwrap();
    let unrelated = dir.join("file.bin.fdownloading");
    let audio = dir.join("file.audio.m4a.fdownloading");
    std::fs::write(&unrelated, b"someone else's file").unwrap();
    std::fs::write(&audio, b"old audio").unwrap();
    db.checkpoint_audio_partial(id, &audio).await.unwrap();

    let mut manager = sched_manager(&db, 1);
    let _progress = manager.take_progress_rx().unwrap();
    occupy_slot(&mut manager, "another-task", 0, MAIN_QUEUE_ID, false);
    let new_source = |url: &str| crate::model::OfflineDeliverySource {
        url: url.into(),
        headers: HashMap::new(),
        domain: Some(crate::model::OfflineDeliveryDomain {
            id: Some(url.to_owned()),
        }),
    };
    let stale = manager
        .renew_offline_delivery(
            id,
            1,
            Some(new_source("https://example.com/new-video")),
            Some(new_source("https://example.com/new-audio")),
        )
        .await;
    assert_eq!(stale.unwrap(), OfflineRenewalOutcome::TargetChanged);
    assert_eq!(db.load_segments(id).await.unwrap()[0].downloaded_bytes, 4);
    assert_eq!(std::fs::read(&audio).unwrap(), b"old audio");

    std::fs::rename(&audio, dir.join("previous-audio")).unwrap();
    std::fs::write(&audio, b"unrelated").unwrap();
    assert_eq!(
        manager
            .renew_offline_delivery(
                id,
                1,
                None,
                Some(new_source("https://example.com/new-audio"))
            )
            .await
            .unwrap(),
        OfflineRenewalOutcome::TargetChanged
    );
    assert_eq!(std::fs::read(&audio).unwrap(), b"unrelated");
    assert_eq!(db.load_segments(id).await.unwrap()[0].downloaded_bytes, 4);
    std::fs::remove_file(&audio).unwrap();
    std::fs::rename(dir.join("previous-audio"), &audio).unwrap();
    db.checkpoint_audio_partial(id, &audio).await.unwrap();

    // Replace the video with an identically sized file and preserve its
    // mtime, so neither length nor mtime can detect the substitution.
    let modified = std::fs::metadata(&video).unwrap().modified().unwrap();
    std::fs::rename(&video, dir.join("original.bin")).unwrap();
    std::fs::write(&video, b"other").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&video)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let invalid = manager
        .renew_offline_delivery(
            id,
            1,
            None,
            Some(new_source("https://example.com/new-audio")),
        )
        .await;
    assert_eq!(invalid.unwrap(), OfflineRenewalOutcome::TargetChanged);
    assert_eq!(db.load_segments(id).await.unwrap()[0].downloaded_bytes, 4);
    assert_eq!(std::fs::read(&audio).unwrap(), b"old audio");

    let outcome = manager
        .renew_offline_delivery(
            id,
            1,
            Some(new_source("https://example.com/new-video")),
            Some(new_source("https://example.com/new-audio")),
        )
        .await
        .unwrap();
    assert_eq!(outcome, OfflineRenewalOutcome::Renewed);
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.file_clear_state, FileClearState::RestartPending);
    assert_eq!(task.downloaded_bytes, 0);
    assert!(
        db.get_config(&format!("hls_resume_{id}"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(db.load_segments(id).await.unwrap().is_empty());
    assert_eq!(std::fs::read(video).unwrap(), b"other");
    assert_eq!(std::fs::read(unrelated).unwrap(), b"someone else's file");
    assert!(!audio.exists());
    db.update_task_status(id, 4, "HTTP status 503")
        .await
        .unwrap();
    let target = db.offline_renewal_target(id).await.unwrap().unwrap();
    assert!(!target.audio_only);
    assert_eq!(target.failure_revision, 2);
    assert_eq!(
        target.domain.unwrap().id.as_deref(),
        Some("https://example.com/new-video")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn offline_renewal_cleanup_replays_only_the_committed_audio_version() {
    let dir = FiletrackTestDir::new("renew_cleanup");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    for id in ["retry", "replaced", "already-gone"] {
        insert_task_at_status(&db, id, &dir.0.to_string_lossy(), "video.bin", 4).await;
        db.set_task_unattended(id).await.unwrap();
        db.update_task_status(id, 4, "HTTP 403").await.unwrap();
        let path = dir.0.join(format!("{id}.m4a.fdownloading"));
        std::fs::write(&path, b"old").unwrap();
        let version = crate::file_hash::PersistentFileVersion::capture(&path)
            .await
            .unwrap()
            .unwrap();
        let intent = serde_json::to_string(&(&path, version)).unwrap();
        assert!(
            db.reset_offline_delivery(
                id,
                1,
                "https://host/v",
                "https://host/a",
                "[]",
                Some((17, &intent))
            )
            .await
            .unwrap()
        );
        if id == "replaced" {
            std::fs::rename(&path, dir.0.join("old")).unwrap();
            std::fs::write(&path, b"new").unwrap();
            let mut manager = sched_manager(&db, 1);
            assert!(manager.rename_task(id, "renamed.bin").await.is_err());
            let destination = dir.0.join("moved");
            let patch = crate::task_edit::storage_move(&db, id, destination.to_str().unwrap())
                .await
                .unwrap()
                .unwrap();
            assert!(manager.begin_task_edit(patch).await.is_err());
            assert_eq!(db.offline_audio_cleanup(id).await.unwrap(), intent);
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            continue;
        }
        if id == "already-gone" {
            std::fs::remove_file(&path).unwrap();
        } else {
            let busy = crate::temp_file_guard::TempFileGuard::acquire(&path, "other")
                .await
                .unwrap();
            assert!(recover_offline_audio(&db, id).await.is_err());
            assert_eq!(db.offline_audio_cleanup(id).await.unwrap(), intent);
            drop(busy);
        }
        recover_offline_audio(&db, id).await.unwrap();
        recover_offline_audio(&db, id).await.unwrap();
        assert!(!path.exists());
        assert_eq!(
            db.load_task_by_id(id)
                .await
                .unwrap()
                .unwrap()
                .downloaded_bytes,
            17
        );
    }
}

#[tokio::test]
async fn delete_failure_keeps_record_and_never_reports_deleted() {
    let dir = unique_filetrack_test_dir("delete_failure");
    std::fs::create_dir_all(&dir).expect("create deletion fixture");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect database");
    let mut manager = sched_manager(&db, 1);
    let mut progress = manager.take_progress_rx().expect("progress receiver");
    std::fs::create_dir_all(dir.join("single")).expect("create undeletable file target");
    std::fs::write(dir.join("single").join("payload"), b"keep").expect("write payload");
    insert_task_at_status(&db, "single", &dir.to_string_lossy(), "single", 3).await;
    let error = manager
        .delete_task("single", true)
        .await
        .expect_err("failed cleanup must be reported to the caller");
    assert!(
        matches!(error, DeleteTaskError::Cleanup(_)),
        "cleanup failure must be distinguishable from record failures: {error}"
    );
    assert!(!error.is_file_in_use());
    assert!(
        db.load_task_by_id("single").await.expect("load").is_some(),
        "failed cleanup must retain the task for retry"
    );
    assert_eq!(
        std::fs::read(dir.join("single").join("payload")).expect("payload preserved"),
        b"keep"
    );
    assert!(
        matches!(progress.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
        "failed deletion must not emit a deleted frame"
    );

    // 批量：清理失败的任务单独保留，其余照常删除，删除通知只含真正删掉的任务。
    std::fs::create_dir_all(dir.join("batch-bad")).expect("create undeletable file target");
    std::fs::write(dir.join("batch-bad").join("payload"), b"keep").expect("write payload");
    std::fs::write(dir.join("batch-ok"), b"product").expect("write product");
    for id in ["batch-bad", "batch-ok"] {
        insert_task_at_status(&db, id, &dir.to_string_lossy(), id, 3).await;
    }
    let outcome = manager
        .delete_tasks_batch(&["batch-bad".to_owned(), "batch-ok".to_owned()], true)
        .await
        .expect("batch delete");
    assert_eq!(
        outcome,
        BatchDeleteOutcome {
            deleted: 1,
            failed: 1,
            skipped: 0,
            files_in_use: false,
            shared_outputs_failed: 0,
        }
    );
    assert!(
        db.load_task_by_id("batch-bad")
            .await
            .expect("load")
            .is_some()
    );
    assert!(
        db.load_task_by_id("batch-ok")
            .await
            .expect("load")
            .is_none()
    );
    assert!(!dir.join("batch-ok").exists(), "completed product removed");
    assert_eq!(
        std::fs::read(dir.join("batch-bad").join("payload")).expect("payload preserved"),
        b"keep"
    );
    let notice = progress.try_recv().expect("one batch deletion notice");
    assert_eq!(notice.deleted_tasks, ["batch-ok"]);
    assert!(matches!(
        progress.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    drop(manager);
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning(
            "download-manager-test",
            "remove deletion failure fixture",
            &error,
        );
    }
}

#[tokio::test]
async fn batch_delete_shared_output_only_after_its_last_reference_is_deleted() {
    let dir = FiletrackTestDir::new("batch_shared_output");
    let save_dir = dir.0.to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let mut progress = manager.take_progress_rx().unwrap();
    let blocked = dir.0.join("blocked-artifact");
    std::fs::create_dir(&blocked).unwrap();

    let shared = dir.0.join("shared.bin");
    std::fs::write(&shared, b"shared bytes").unwrap();
    insert_task_at_status(&db, "owner", save_dir, "shared.bin", 3).await;
    // A different spelling exercises the on-disk reuse guard as well as the DB lookup.
    let alias_dir = format!("{save_dir}/.");
    insert_task_at_status(&db, "duplicate", &alias_dir, "shared.bin", 1).await;
    assert!(
        db.complete_reused_file(
            "duplicate",
            (&alias_dir, "shared.bin"),
            12,
            &format!("sha256={}", "0".repeat(64)),
            crate::file_exists::ExistsDecision::None,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
    );
    db.add_task_artifact("duplicate", "blocked-artifact")
        .await
        .unwrap();
    let ids = ["owner".to_owned(), "duplicate".to_owned()];
    let outcome = manager.delete_tasks_batch(&ids, true).await.unwrap();
    assert_eq!(
        (
            outcome.deleted,
            outcome.failed,
            outcome.shared_outputs_failed
        ),
        (1, 1, 0)
    );
    assert!(db.load_task_by_id("owner").await.unwrap().is_none());
    assert!(db.load_task_by_id("duplicate").await.unwrap().is_some());
    assert_eq!(std::fs::read(&shared).unwrap(), b"shared bytes");
    assert_eq!(progress.try_recv().unwrap().deleted_tasks, ["owner"]);

    // With no surviving references the original owner's output is removed normally.
    std::fs::remove_dir(&blocked).unwrap();
    insert_task_at_status(&db, "owner", save_dir, "shared.bin", 3).await;
    let outcome = manager.delete_tasks_batch(&ids, true).await.unwrap();
    assert_eq!(
        (
            outcome.deleted,
            outcome.failed,
            outcome.shared_outputs_failed
        ),
        (2, 0, 0)
    );
    assert!(!shared.exists());
}

#[tokio::test]
async fn batch_delete_shared_basename_removes_owned_partial_after_last_claim() {
    let dir = FiletrackTestDir::new("batch_shared_partial");
    let save_dir = dir.0.to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let name = "shared.bin";
    let output = dir.0.join(name);
    let partial = download_temp_path(save_dir, name);
    std::fs::write(&output, b"older complete download").unwrap();
    std::fs::write(&partial, b"paused replacement").unwrap();
    insert_task_at_status(&db, "owner", save_dir, name, 3).await;
    insert_task_at_status(&db, "replacement", save_dir, name, 2).await;
    db.record_http_partial(
        "replacement",
        partial.file_name().unwrap().to_str().unwrap(),
    )
    .await
    .unwrap();

    let ids = ["owner".to_owned(), "replacement".to_owned()];
    let outcome = manager.delete_tasks_batch(&ids, true).await.unwrap();
    assert_eq!(
        (
            outcome.deleted,
            outcome.failed,
            outcome.shared_outputs_failed
        ),
        (2, 0, 0)
    );
    assert!(!output.exists());
    assert!(
        !partial.exists(),
        "the stopped overwrite task owned this partial"
    );
}

#[tokio::test]
async fn batch_delete_db_failure_preserves_the_shared_output_and_its_records() {
    let dir = FiletrackTestDir::new("batch_shared_rollback");
    let save_dir = dir.0.to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let mut progress = manager.take_progress_rx().unwrap();
    let shared = dir.0.join("shared.bin");
    std::fs::write(&shared, b"shared bytes").unwrap();
    let ids = ["owner".to_owned(), "duplicate".to_owned()];
    for id in &ids {
        insert_task_at_status(&db, id, save_dir, "shared.bin", 3).await;
    }
    sqlx::query(
        "CREATE TRIGGER reject_shared_deletion BEFORE DELETE ON tasks
             WHEN OLD.id = 'duplicate' BEGIN SELECT RAISE(ABORT, 'injected error'); END",
    )
    .execute(db.pool())
    .await
    .unwrap();

    manager
        .delete_tasks_batch(&ids, true)
        .await
        .expect_err("record transaction rolled back");
    for id in &ids {
        assert!(db.load_task_by_id(id).await.unwrap().is_some());
    }
    assert_eq!(std::fs::read(shared).unwrap(), b"shared bytes");
    assert!(matches!(
        progress.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

/// 转封装途中被强杀的半成品随任务删除；别的任务的不动。
#[tokio::test]
async fn deleting_a_media_task_removes_its_mux_temp() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let save_dir = dir.to_string_lossy();
    let db = Db::connect("sqlite::memory:").await?;
    let mut manager = sched_manager(&db, 1);
    let other = dir.join(".other.mp4.mux.fdownloading");
    std::fs::write(&other, b"other")?;
    let playlist = "http://example.com/v.m3u8";
    for (id, url, batch) in [
        ("mux-single", playlist, false),
        ("mux-batch", playlist, true),
        ("mux-resolved", "http://example.com/watch", true),
    ] {
        db.insert_task(id, url, "v.mp4", &save_dir, 0, 0, "", "", "", 0)
            .await?;
        db.update_task_status(id, 4, "").await?;
        let temp = dir.join(format!(".{id}.mp4.mux.fdownloading"));
        std::fs::write(&temp, b"half")?;
        if batch {
            let outcome = manager.delete_tasks_batch(&[id.to_owned()], false).await?;
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task(id, false).await?;
        }
        assert!(!temp.exists(), "{id}");
    }
    assert!(other.exists());
    Ok(())
}

#[tokio::test]
async fn blocked_http_staging_does_not_prevent_task_deletion() {
    use sha2::{Digest, Sha256};

    let dir = unique_filetrack_test_dir("blocked_http_staging");
    std::fs::create_dir_all(&dir).expect("create deletion fixture");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect database");
    let mut manager = sched_manager(&db, 1);
    for (id, batch) in [("staging-single", false), ("staging-batch", true)] {
        insert_task_at_status(&db, id, &dir.to_string_lossy(), "out.bin", 4).await;
        let key = hex::encode(Sha256::digest(id.as_bytes()));
        let occupied = dir.join(format!(".fluxdown-restart-{key}"));
        std::fs::write(&occupied, b"unrelated file").expect("occupy staging path");
        if batch {
            let outcome = manager
                .delete_tasks_batch(&[id.to_owned()], false)
                .await
                .expect("batch delete");
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task(id, false).await.expect("delete task");
        }
        assert!(db.load_task_by_id(id).await.expect("load task").is_none());
        assert_eq!(
            std::fs::read(&occupied).expect("read unrelated file"),
            b"unrelated file"
        );
    }
    std::fs::remove_dir_all(dir).expect("remove deletion fixture");
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn unfinished_bt_move_preserves_parked_file_and_journals_on_delete() {
    let dir = tempfile::tempdir().expect("create torrent fixture");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect database");
    let mut manager = sched_manager(&db, 1);
    let id = "parked-torrent";
    let save_dir = dir.path().to_str().expect("fixture directory");
    db.insert_task(
        id,
        "torrent-file://fixture.torrent",
        "main.bin",
        save_dir,
        1,
        7,
        "",
        crate::model::MAIN_QUEUE_ID,
        "",
        0,
    )
    .await
    .expect("insert torrent");
    db.update_task_status(id, 4, "").await.expect("fail move");
    let parked = dir.path().join(".fluxdown-bt-publish-test");
    std::fs::write(&parked, b"torrent").expect("park only copy");
    let move_key = crate::bt_move::journal_key(id);
    let ownership_key = format!("bt_completion_flat_{id}");
    db.set_config(&move_key, "move intent")
        .await
        .expect("store move");
    db.set_config(&ownership_key, "parked identity")
        .await
        .expect("store ownership");

    let error = manager
        .delete_task(id, true)
        .await
        .expect_err("unfinished move blocks deleting files");
    assert!(error.to_string().contains("move is unfinished"));
    insert_task_at_status(&db, "sibling", save_dir, "sibling.bin", 4).await;
    let outcome = manager
        .delete_tasks_batch(&[id.to_owned(), "sibling".to_owned()], true)
        .await
        .expect("batch delete");
    assert_eq!((outcome.deleted, outcome.failed), (1, 1));
    let outcome = manager
        .delete_unfinished_tasks(&[id.to_owned()])
        .await
        .expect("delete unfinished");
    assert_eq!((outcome.deleted, outcome.failed), (0, 1));
    assert!(db.load_task_by_id(id).await.unwrap().is_some());
    assert_eq!(
        db.get_config(&move_key).await.unwrap().as_deref(),
        Some("move intent")
    );
    assert_eq!(
        db.get_config(&ownership_key).await.unwrap().as_deref(),
        Some("parked identity")
    );
    assert_eq!(std::fs::read(parked).unwrap(), b"torrent");
}

/// 目标盘再也接不回来时，任务不能永远卡在列表里：仅删记录放行，两处的文件都不动。
#[cfg(feature = "bt")]
#[tokio::test]
async fn an_unfinished_bt_move_allows_removing_only_the_record() {
    let dir = tempfile::tempdir().expect("create torrent fixture");
    let save_dir = dir.path().to_str().expect("fixture directory");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect database");
    let mut manager = sched_manager(&db, 1);
    for (id, batch) in [("single", false), ("batch", true)] {
        db.insert_task(
            id,
            "torrent-file://fixture.torrent",
            "main.bin",
            save_dir,
            1,
            7,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            0,
        )
        .await
        .expect("insert torrent");
        db.update_task_status(id, 4, "").await.expect("fail move");
        let stage = crate::bt_downloader::bt_stage_dir(save_dir, id);
        std::fs::create_dir(&stage).expect("stage");
        std::fs::write(stage.join("main.bin"), b"partial").expect("staged data");
        let move_key = crate::bt_move::journal_key(id);
        let ownership_key = format!("bt_completion_flat_{id}");
        for key in [&move_key, &ownership_key] {
            db.set_config(key, "unreadable").await.expect("journal");
        }
        if batch {
            let outcome = manager
                .delete_tasks_batch(&[id.to_owned()], false)
                .await
                .expect("batch delete");
            assert_eq!((outcome.deleted, outcome.failed), (1, 0));
        } else {
            manager.delete_task(id, false).await.expect("delete record");
        }
        assert!(db.load_task_by_id(id).await.expect("load").is_none());
        for key in [&move_key, &ownership_key] {
            assert_eq!(db.get_config(key).await.expect("read journal"), None);
        }
        assert_eq!(
            std::fs::read(stage.join("main.bin")).expect("kept data"),
            b"partial"
        );
    }
}

/// 失败任务的文件名在本机不可能存在（组件超长，`remove_file` 返回
/// `InvalidFilename` 而非 `NotFound`）时，只删记录与连文件一起删都必须
/// 删掉任务行。临时路径被非空目录占住仍是真实清理失败，任务保留。
#[tokio::test]
async fn delete_failed_task_with_impossible_name_removes_record() {
    let dir = unique_filetrack_test_dir("impossible_name");
    std::fs::create_dir_all(&dir).expect("create deletion fixture");
    let probe = dir.join(format!("{}.fdownloading", "a".repeat(300)));
    let probe_error = std::fs::remove_file(&probe)
        .expect_err("impossible name must not resolve to an existing file");
    assert_eq!(
        probe_error.kind(),
        std::io::ErrorKind::InvalidFilename,
        "fixture must reproduce InvalidFilename, got {probe_error}"
    );

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect database");
    let mut manager = sched_manager(&db, 1);
    let save_dir = dir.to_string_lossy();
    let impossible = "a".repeat(300);

    insert_task_at_status(&db, "record-only", &save_dir, &impossible, 4).await;
    manager
        .delete_task("record-only", false)
        .await
        .expect("impossible name must not block deleting the record");
    assert!(
        db.load_task_by_id("record-only")
            .await
            .expect("load")
            .is_none()
    );

    insert_task_at_status(&db, "with-files", &save_dir, &impossible, 4).await;
    db.add_task_artifact("with-files", &impossible)
        .await
        .expect("register artifact");
    manager
        .delete_task("with-files", true)
        .await
        .expect("impossible name must not block deleting task and files");
    assert!(
        db.load_task_by_id("with-files")
            .await
            .expect("load")
            .is_none()
    );

    for (id, delete_files) in [("batch-record", false), ("batch-files", true)] {
        insert_task_at_status(&db, id, &save_dir, &impossible, 4).await;
        if delete_files {
            db.add_task_artifact(id, &impossible)
                .await
                .expect("register artifact");
        }
        let outcome = manager
            .delete_tasks_batch(&[id.to_owned()], delete_files)
            .await
            .expect("batch delete");
        assert_eq!(
            outcome,
            BatchDeleteOutcome {
                deleted: 1,
                failed: 0,
                skipped: 0,
                files_in_use: false,
                shared_outputs_failed: 0,
            },
            "{id} delete_files={delete_files}"
        );
        assert!(
            db.load_task_by_id(id).await.expect("load").is_none(),
            "{id} row must be gone"
        );
    }

    // 两种删除方式均清理已归属的残片；真正的清理错误须保留记录。
    let blocked = "blocked.bin";
    let temp_path = std::path::PathBuf::from(format!(
        "{}{}",
        std::path::PathBuf::from(&*save_dir).join(blocked).display(),
        crate::path_guard::TEMP_EXT
    ));
    std::fs::create_dir_all(&temp_path).expect("create undeletable temp");
    std::fs::write(temp_path.join("payload"), b"keep").expect("write payload");
    insert_task_at_status(&db, "blocked", &save_dir, blocked, 4).await;
    db.update_task_progress("blocked", 4)
        .await
        .expect("own partial");
    for delete_files in [true, false] {
        let error = manager
            .delete_task("blocked", delete_files)
            .await
            .expect_err("directory occupying the owned temp path must keep the task");
        assert!(matches!(error, DeleteTaskError::Cleanup(_)), "{error}");
        assert!(db.load_task_by_id("blocked").await.expect("load").is_some());
    }
    assert_eq!(
        std::fs::read(temp_path.join("payload")).expect("payload preserved"),
        b"keep"
    );

    drop(manager);
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning(
            "download-manager-test",
            "remove impossible-name fixture",
            &error,
        );
    }
}

#[tokio::test]
async fn record_only_delete_cleans_owned_partials_and_keeps_outputs() {
    let dir = unique_filetrack_test_dir("record_only_delete");
    std::fs::create_dir_all(&dir).expect("create fixture");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect database");
    let mut manager = sched_manager(&db, 1);
    let save_dir = dir.to_string_lossy();
    manager.default_save_dir = save_dir.to_string();
    for (id, status) in [
        ("paused", 2),
        ("failed", 4),
        ("unowned", 4),
        ("completed", 3),
    ] {
        insert_task_at_status(&db, id, &save_dir, id, status).await;
    }
    insert_task_at_status(&db, "shared", &save_dir, "shared", 4).await;
    insert_task_at_status(&db, "named-output", &save_dir, "shared.fdownloading", 3).await;
    db.record_http_partial("shared", "shared.fdownloading")
        .await
        .expect("register shared partial");
    db.record_http_partial("paused", "paused.fdownloading")
        .await
        .expect("register paused partial");
    db.record_http_partial("failed", "failed.fdownloading")
        .await
        .expect("register failed partial");
    db.record_audio_output("paused", "paused.audio.m4a")
        .await
        .expect("register audio output");
    db.record_audio_partial("paused", "paused.audio.m4a.fdownloading")
        .await
        .expect("register audio partial");
    let remove = [
        "paused.fdownloading",
        "failed.fdownloading",
        "paused.audio.m4a.fdownloading",
    ];
    let keep = [
        "paused",
        "completed",
        "unowned.fdownloading",
        "shared.fdownloading",
        "paused.audio.m4a",
    ];
    for name in remove.into_iter().chain(keep) {
        std::fs::write(dir.join(name), name).expect("write fixture data");
    }
    #[cfg(feature = "bt")]
    for (id, status) in [("bt-paused", 2), ("bt-completed", 3)] {
        let stage = bt_downloader::bt_stage_dir(&save_dir, id).join("torrent");
        std::fs::create_dir_all(&stage).expect("create BT staging directory");
        let path = stage.join("data.bin");
        std::fs::write(&path, b"data").expect("write BT data");
        db.insert_task(
            id,
            "magnet:?xt=urn:btih:0000000000000000000000000000000000000001",
            "torrent",
            &save_dir,
            1,
            0,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert BT task");
        db.update_task_status(id, status, "")
            .await
            .expect("set BT status");
        manager
            .delete_task(id, false)
            .await
            .expect("delete BT record");
        if status == 3 {
            assert_eq!(
                std::fs::read(&path).expect("preserved recovery data"),
                b"data"
            );
        } else {
            assert!(!path.exists(), "unfinished task staging must be cleaned");
        }
    }
    manager
        .delete_task("paused", false)
        .await
        .expect("delete paused record");
    let outcome = manager
        .delete_tasks_batch(
            &[
                "failed".into(),
                "unowned".into(),
                "completed".into(),
                "shared".into(),
                "named-output".into(),
            ],
            false,
        )
        .await
        .expect("batch delete records");
    assert_eq!((outcome.deleted, outcome.failed), (5, 0));
    for id in [
        "paused",
        "failed",
        "unowned",
        "completed",
        "shared",
        "named-output",
    ] {
        assert!(
            db.load_task_by_id(id).await.expect("load task").is_none(),
            "{id}"
        );
    }
    for name in remove {
        assert!(!dir.join(name).exists(), "{name}");
    }
    for name in keep {
        assert_eq!(
            std::fs::read(dir.join(name)).expect("retained data"),
            name.as_bytes()
        );
    }
    std::fs::remove_dir_all(dir).expect("clean fixture");
}

#[test]
fn file_in_use_is_told_apart_from_other_cleanup_failures() {
    let cleanup =
        |error: std::io::Error| DeleteTaskError::Cleanup(crate::error::DownloadError::Io(error));
    assert!(cleanup(std::io::ErrorKind::ResourceBusy.into()).is_file_in_use());
    assert!(cleanup(std::io::ErrorKind::ExecutableFileBusy.into()).is_file_in_use());
    assert!(!cleanup(std::io::ErrorKind::PermissionDenied.into()).is_file_in_use());
    // Windows 共享冲突 / 锁冲突：std 不归类，只认原始错误码。
    assert_eq!(
        cleanup(std::io::Error::from_raw_os_error(32)).is_file_in_use(),
        cfg!(windows)
    );
    assert_eq!(
        cleanup(std::io::Error::from_raw_os_error(33)).is_file_in_use(),
        cfg!(windows)
    );
    // 记录读写失败不是文件占用。
    assert!(
        !DeleteTaskError::Record(crate::error::DownloadError::Io(
            std::io::ErrorKind::ResourceBusy.into()
        ))
        .is_file_in_use()
    );
}

/// 删除队列后，迁回主队列的排队任务按主队列容量立即重新调度。
#[tokio::test]
async fn deleting_queue_reschedules_migrated_pending_task() {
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
    assert_eq!(mgr.queue.pending.len(), 1);

    mgr.delete_queue("work".into()).await;
    assert!(
        mgr.queue.pending.is_empty(),
        "迁回无限制的主队列后应立即起跑"
    );
    assert!(mgr.runs.is_active("p1"));
    cancel_all_active(&mgr);
}

#[tokio::test]
async fn deleting_tasks_broadcasts_only_affected_rss_sources_after_commit() {
    use crate::model::{RssItemInfo, RssItemStatus, RssSourceInfo};

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let save_dir = unique_dedup_dir("rss-deletion-events");
    let save_dir = save_dir.to_str().expect("temporary path is UTF-8");
    for (source_id, task_id) in [("first", "t1"), ("second", "t2"), ("unaffected", "other")] {
        db.insert_rss_source(&RssSourceInfo {
            source_id: source_id.into(),
            ..Default::default()
        })
        .await
        .expect("insert source");
        db.insert_rss_items(&[RssItemInfo {
            source_id: source_id.into(),
            guid: "episode".into(),
            status: RssItemStatus::Downloaded,
            task_id: task_id.into(),
            ..Default::default()
        }])
        .await
        .expect("insert item");
    }
    for task_id in ["t1", "t2"] {
        db.insert_task(
            task_id,
            "https://feed.test/file",
            "file",
            save_dir,
            3,
            0,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert task");
    }
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.into(),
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

    mgr.delete_task("t1", false).await.expect("delete task");
    let first = sink.events();
    let items: Vec<_> = first
        .iter()
        .filter_map(|event| match event {
            EngineEvent::RssItemsChanged {
                source_id,
                items,
                notify_titles,
                added_count,
            } => {
                assert_eq!(*added_count, 0);
                assert!(notify_titles.is_empty());
                assert_eq!(items[0].status, RssItemStatus::Ignored);
                assert_eq!(items[0].reason, "task_removed");
                assert!(items[0].task_id.is_empty());
                Some(source_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(items, ["first"]);
    assert_eq!(
        first
            .iter()
            .filter(|event| matches!(event, EngineEvent::RssSourcesChanged(_)))
            .count(),
        1
    );

    let outcome = mgr
        .delete_tasks_batch(&["t2".into()], false)
        .await
        .expect("batch delete");
    assert_eq!(outcome.deleted, 1);
    let events = sink.events();
    let second = &events[first.len()..];
    let items: Vec<_> = second
        .iter()
        .filter_map(|event| match event {
            EngineEvent::RssItemsChanged {
                source_id, items, ..
            } => {
                assert_eq!(items[0].status, RssItemStatus::Ignored);
                assert_eq!(items[0].reason, "task_removed");
                Some(source_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(items, ["second"]);
    assert_eq!(
        second
            .iter()
            .filter(|event| matches!(event, EngineEvent::RssSourcesChanged(_)))
            .count(),
        1
    );
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn rss_duplicate_cleanup_on_task_done_preserves_disposition() {
    assert_rss_duplicate_cleanup(false).await;
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn rss_duplicate_cleanup_at_startup_preserves_disposition() {
    assert_rss_duplicate_cleanup(true).await;
}

/// 删除队列时 DB 重归属任务，事件流必须把受影响的任务定向迁回主队列。
#[tokio::test]
async fn delete_queue_emits_task_migrations_before_queue_list() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.seed_builtin_queues().await.expect("seed");
    db.insert_queue("work", "Work", 0, 0, 0, "", 2, 0, "")
        .await
        .expect("insert queue");
    for id in ["a", "b"] {
        db.insert_task(
            id,
            "http://example.com/file",
            "file",
            "/tmp",
            0,
            0,
            "",
            "work",
            "",
            0,
        )
        .await
        .expect("insert task");
    }
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: "/tmp".to_owned(),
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

    mgr.delete_queue("work".to_owned()).await;
    let events = sink.events();
    let mut moved: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            EngineEvent::TaskQueueChanged { task_id, queue_id } if queue_id == MAIN_QUEUE_ID => {
                Some(task_id.as_str())
            }
            _ => None,
        })
        .collect();
    moved.sort_unstable();
    assert_eq!(moved, ["a", "b"]);
    let migration_end = events
        .iter()
        .rposition(|event| matches!(event, EngineEvent::TaskQueueChanged { .. }))
        .expect("migration event");
    // 队列顺序无变化（此处队列始终为空）时不再发布位置事件；其余事件的相对顺序不变。
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, EngineEvent::QueuePositionsChanged(_)))
    );
    let snapshot_index = events
        .iter()
        .position(|event| matches!(event, EngineEvent::TasksSnapshot(_)))
        .expect("task snapshot");
    let queues_index = events
        .iter()
        .position(|event| matches!(event, EngineEvent::QueuesChanged(_)))
        .expect("queue list");
    assert!(migration_end < snapshot_index && snapshot_index < queues_index);
    let EngineEvent::TasksSnapshot(tasks) = &events[snapshot_index] else {
        panic!("task snapshot missing")
    };
    for id in ["a", "b"] {
        let task = tasks
            .iter()
            .find(|task| task.task_id == id)
            .expect("migrated task");
        assert_eq!(task.queue_id, MAIN_QUEUE_ID);
        assert_eq!(task.queue_order, 0, "snapshot must carry DB-reset order");
    }
    for id in ["a", "b"] {
        assert_eq!(
            db.load_task_by_id(id)
                .await
                .expect("load")
                .expect("task")
                .queue_id,
            MAIN_QUEUE_ID,
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ios_paths_reopen_after_container_move_then_scan_with_auto_delete()
-> Result<(), Box<dyn std::error::Error>> {
    let root = unique_filetrack_test_dir("ios_container");
    let apps = root.join("Containers/Data/Application");
    let old = apps.join(uuid::Uuid::new_v4().to_string());
    let new = apps.join(uuid::Uuid::new_v4().to_string());
    let library = "Library/Application Support/fluxdown";
    let folder = "Documents/视频  2026/Documents/分集";
    std::fs::create_dir_all(old.join(library))?;
    std::fs::create_dir_all(old.join(folder))?;
    std::fs::write(old.join(folder).join("kept.mp4"), b"kept")?;
    std::fs::write(old.join(folder).join("recover.mp4"), b"recover")?;
    std::fs::write(old.join(folder).join("cleared.mp4"), b"replacement")?;
    let db = Db::open(&old.join(library)).await?;
    let saved = old.join(folder);
    for id in ["kept", "recover", "gone", "cleared", "paused"] {
        let status = if id == "paused" { 2 } else { 3 };
        insert_task_at_status(
            &db,
            id,
            &saved.to_string_lossy(),
            &format!("{id}.mp4"),
            status,
        )
        .await;
    }
    db.update_task_file_missing("recover", true).await?;
    assert!(db.begin_task_file_clear("cleared").await?);
    db.finish_task_file_clear("cleared", true).await?;
    db.close().await;

    std::fs::rename(&old, &new)?;
    let (db, lease) = Db::open_exclusive(&new.join(library)).await?;
    for record in db.load_all_tasks().await? {
        assert_eq!(Path::new(&record.save_dir), new.join(folder));
    }
    let (tx, mut rx) = mpsc::channel(8);
    scan_missing_files(
        db.clone(),
        Arc::new(RecordingSink::new()),
        Arc::new(AtomicBool::new(false)),
        true,
        tx,
    )
    .await;
    assert_eq!(rx.try_recv()?, ["gone"]);
    assert!(rx.try_recv().is_err());
    for id in ["kept", "recover", "gone", "cleared", "paused"] {
        let task = db.load_task_by_id(id).await?.ok_or("missing record")?;
        assert_eq!(task.file_missing, matches!(id, "gone" | "cleared"));
    }
    db.close().await;
    drop(lease);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

/// 搬移途中成品已离开旧目录、新位置还没落库：不算丢失。
#[tokio::test]
async fn scan_missing_files_skips_a_task_being_moved() -> Result<(), Box<dyn std::error::Error>> {
    let db = Db::connect("sqlite::memory:").await?;
    let dir = std::env::temp_dir().join(format!("fx-scan-move-{}", uuid::Uuid::new_v4()));
    insert_task_at_status(&db, "moving", &dir.to_string_lossy(), "a.bin", 3).await;
    let moving = db.moving_outputs.protect(dir.join("a.bin"));
    for (moving, missing) in [(Some(moving), false), (None, true)] {
        let (tx, _rx) = mpsc::channel(8);
        scan_missing_files(
            db.clone(),
            Arc::new(RecordingSink::new()),
            Arc::new(AtomicBool::new(false)),
            false,
            tx,
        )
        .await;
        drop(moving);
        let task = db.load_task_by_id("moving").await?.ok_or("task row")?;
        assert_eq!(task.file_missing, missing);
    }
    Ok(())
}

/// `file_missing_action` 回流契约：`auto_delete = true` 时，本轮**新**判定
/// 为丢失的任务 id（且仅这些）经清理通道回流一次；`"keep"`（false）时
/// 通道保持空——UI 只看到标记，不删记录。
#[tokio::test]
async fn scan_missing_files_auto_delete_reports_ids() {
    let dir = unique_filetrack_test_dir("scan_autodelete");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let gone_path = dir.join("gone.bin");
    std::fs::write(&gone_path, b"data").expect("write test file");
    std::fs::write(dir.join("kept.bin"), b"data").expect("write kept file");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "t-autodel", &save_dir, "gone.bin", 3).await;
    insert_task_at_status(&db, "t-kept", &save_dir, "kept.bin", 3).await;
    std::fs::remove_file(&gone_path).expect("delete test file");

    let sink = Arc::new(RecordingSink::new());

    // keep 模式：照常标记 + 发事件，但一个 id 都不回流。
    let (keep_tx, mut keep_rx) = mpsc::channel(8);
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
        keep_tx,
    )
    .await;
    assert!(keep_rx.try_recv().is_err(), "keep 模式不得回流任何 task_id");

    // 复位标记，让下一轮扫描重新把它判定为「新丢失」。
    db.update_task_file_missing("t-autodel", false)
        .await
        .expect("reset file_missing");

    // delete 模式：恰好回流那一个丢失的任务，文件仍在的任务不受牵连。
    let (del_tx, mut del_rx) = mpsc::channel(8);
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        true,
        del_tx,
    )
    .await;
    let ids = del_rx
        .try_recv()
        .expect("delete 模式必须回流丢失的 task_id");
    assert_eq!(ids, vec!["t-autodel".to_string()]);
    assert!(del_rx.try_recv().is_err(), "只应回流一批");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

/// 仅删文件、保留任务记录：与 `delete_task(delete_files=true)`
/// 相反。文件被删、`file_missing` 落库为 true、任务行本身原样保留
/// （status 仍是 3，可用 `restart_missing_task_file` 重新下载同一条记录）。
#[tokio::test]
async fn clear_task_file_deletes_disk_file_but_keeps_task_record() {
    let dir = unique_filetrack_test_dir("clear_file");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let file_path = dir.join("done.bin");
    std::fs::write(&file_path, b"finished payload").expect("write test file");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.insert_task(
        "t-clear",
        "http://example.com/done.bin",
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
    db.update_task_progress("t-clear", 4096)
        .await
        .expect("seed progress");
    db.update_task_status("t-clear", 3, "")
        .await
        .expect("mark completed");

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

    {
        let _busy = db.lock_reuse_publication().await;
        let clear = tokio::time::timeout(Duration::from_secs(1), mgr.clear_task_file("t-clear"))
            .await
            .expect("clear does not wait for disk work")
            .expect_err("clear is busy");
        assert!(clear.to_string().contains("retry clearing"));
        let delete = tokio::time::timeout(Duration::from_secs(1), mgr.delete_task("t-clear", true))
            .await
            .expect("delete does not wait for disk work")
            .expect_err("delete is busy");
        assert!(delete.to_string().contains("retry deletion"));
        assert!(file_path.exists());
        let ids = ["t-clear".to_owned()];
        let batch =
            tokio::time::timeout(Duration::from_secs(1), mgr.delete_tasks_batch(&ids, true))
                .await
                .expect("batch delete does not wait for disk work")
                .expect("batch reports busy");
        assert!(batch.files_in_use);
        assert_eq!((batch.deleted, batch.failed), (0, 1));
        assert!(file_path.exists());
        assert_eq!(
            db.load_task_by_id("t-clear").await.unwrap().unwrap().status,
            3
        );
    }

    insert_task_at_status(&db, "t-shared", &save_dir, "done.bin", 3).await;
    assert!(mgr.clear_task_file("t-clear").await.is_err());
    assert!(file_path.exists(), "a shared output must not be removed");
    db.delete_task("t-shared")
        .await
        .expect("remove shared claim");

    let mut stale_scan = db.load_file_tracking_rows().await.expect("scan rows");
    stale_scan.retain(|row| row.task_id == "t-clear");
    assert_eq!(stale_scan.len(), 1);
    for row in &mut stale_scan {
        row.file_missing = true;
    }

    // Simulate a stop after committing the unlink intent but before touching disk.
    assert!(
        db.begin_task_file_clear("t-clear")
            .await
            .expect("mark pending")
    );
    assert!(
        db.update_tasks_file_missing(&stale_scan)
            .await
            .expect("stale scan")
            .is_empty()
    );
    recover_pending_file_clears(&db).await.expect("recover");
    let recovered = db
        .load_task_by_id("t-clear")
        .await
        .expect("load recovered task")
        .expect("task still exists");
    assert!(!recovered.file_missing);
    assert_eq!(
        std::fs::read(&file_path).expect("read output").as_slice(),
        b"finished payload"
    );

    // A directory at the output path makes unlink fail on each desktop OS.
    std::fs::remove_file(&file_path).expect("replace output");
    std::fs::create_dir(&file_path).expect("create directory at output path");
    assert!(matches!(
        mgr.clear_task_file("t-clear").await,
        Err(crate::error::DownloadError::Io(_))
    ));
    assert!(file_path.is_dir());
    let task = db.load_task_by_id("t-clear").await.unwrap().unwrap();
    assert_eq!(task.file_clear_state, FileClearState::None);
    assert_eq!(task.status, 3);
    assert_eq!(task.downloaded_bytes, 4096);
    std::fs::remove_dir(&file_path).expect("remove blocking directory");
    std::fs::write(&file_path, b"finished payload").expect("restore output");

    // Simulate a stop after unlink but before the final DB write on another task.
    insert_task_at_status(&db, "t-unlinked", &save_dir, "gone.bin", 3).await;
    assert!(
        db.begin_task_file_clear("t-unlinked")
            .await
            .expect("mark pending")
    );
    recover_pending_file_clears(&db).await.expect("recover");
    assert!(
        db.load_task_by_id("t-unlinked")
            .await
            .expect("load recovered task")
            .expect("task still exists")
            .file_missing
    );

    mgr.clear_task_file("t-clear")
        .await
        .expect("clear completed output");
    assert!(!file_path.exists(), "磁盘文件必须被删除");

    let task = db
        .load_task_by_id("t-clear")
        .await
        .expect("load")
        .expect("task record must still exist");
    assert_eq!(task.status, 3, "任务记录（含 status）必须原样保留");
    assert!(task.file_missing, "file_missing 必须落库为 true");
    assert_eq!(task.downloaded_bytes, 4096);
    assert!(
        db.update_tasks_file_missing(&stale_scan)
            .await
            .expect("scan update")
            .is_empty()
    );
    assert!(
        db.unexpectedly_missing_task_ids(&["t-clear".to_owned(), "t-unlinked".to_owned()])
            .await
            .expect("recheck queued cleanup")
            .is_empty()
    );

    let (cleanup_tx, mut cleanup_rx) = mpsc::channel(1);
    scan_missing_files(
        db.clone(),
        sink.clone(),
        Arc::new(AtomicBool::new(false)),
        true,
        cleanup_tx,
    )
    .await;
    assert!(
        cleanup_rx.try_recv().is_err(),
        "explicit cleanup must retain history"
    );

    assert!(
        sink.events().iter().any(|e| matches!(
            e,
            EngineEvent::FileMissingChanged(changes)
                if changes == &[("t-clear".to_string(), true)]
        )),
        "must broadcast FileMissingChanged(true) for the cleared task"
    );

    db.insert_segments("t-clear", &[(0, 0, 4095)])
        .await
        .expect("seed a segment");
    sqlx::query(
        "CREATE TRIGGER reject_restart BEFORE DELETE ON task_segments \
             BEGIN SELECT RAISE(ABORT, 'restart rejected'); END",
    )
    .execute(db.pool())
    .await
    .expect("install failure trigger");
    assert!(mgr.restart_missing_task_file("t-clear").await.is_err());
    let retained = db
        .load_task_by_id("t-clear")
        .await
        .expect("load task after rejected restart")
        .expect("restart failure must retain history");
    assert_eq!(retained.status, 3);
    assert!(retained.file_missing);
    assert_eq!(retained.downloaded_bytes, 4096);
    assert_eq!(retained.completed_at, task.completed_at);

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[tokio::test]
async fn clear_task_file_rejects_uncommitted_relocation() {
    use crate::task_edit::{EditTask, snapshot};

    let dir = unique_filetrack_test_dir("clear_during_relocation");
    std::fs::create_dir_all(&dir).expect("create source directory");
    let destination = dir.join("relocated");
    let source = dir.join("done.bin");
    let target = destination.join("done.bin");
    std::fs::write(&source, b"finished payload").expect("write output");
    let save_dir = dir.to_string_lossy().into_owned();
    let new_save_dir = destination.to_string_lossy().into_owned();
    let id = "t-relocating";
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, id, &save_dir, "done.bin", 3).await;
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.clone(),
            app_data_dir: String::new(),
            data_dir: dir.clone(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        sink.clone(),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    let before = snapshot(&db, id).await.expect("snapshot task");
    let step = mgr
        .begin_task_edit(EditTask {
            task_id: id.into(),
            expected_revision: before.revision,
            save_dir: Some(new_save_dir),
            ..Default::default()
        })
        .await
        .expect("begin relocation");
    let super::super::task_properties::TaskEditStep::Started(publish) = step else {
        panic!("completed task relocation must start immediately");
    };
    let outcome = publish.await;
    assert_eq!(
        std::fs::read(&target).expect("published output").as_slice(),
        b"finished payload"
    );
    assert!(mgr.clear_task_file(id).await.is_err());
    assert_eq!(
        std::fs::read(&source).expect("source preserved").as_slice(),
        b"finished payload"
    );
    let task = db
        .load_task_by_id(id)
        .await
        .expect("load task")
        .expect("task retained");
    assert_eq!(task.save_dir, save_dir);
    assert_eq!(task.file_clear_state, FileClearState::None);
    assert!(!task.file_missing);
    assert!(!sink.events().iter().any(|event| matches!(
        event,
        EngineEvent::FileMissingChanged(changes)
            if changes.iter().any(|(task_id, missing)| task_id == id && *missing)
    )));

    mgr.finish_task_edit(outcome)
        .await
        .expect("commit relocation");
    mgr.clear_task_file(id)
        .await
        .expect("clear relocated output");
    assert!(!source.exists());
    assert!(!target.exists());
    let task = db
        .load_task_by_id(id)
        .await
        .expect("load task")
        .expect("task retained");
    assert_eq!(task.status, 3);
    assert!(task.file_missing);
    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[tokio::test]
async fn timed_out_batch_unlink_keeps_file_protected_until_it_finishes() {
    let dir = unique_filetrack_test_dir("batch_unlink_timeout");
    std::fs::create_dir_all(&dir).expect("create test directory");
    let path = dir.join("reusable.bin");
    std::fs::write(&path, b"existing candidate").expect("create candidate");
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let publication = Arc::new(db.try_lock_reuse_publication().expect("publication guard"));
    let (release, proceed) = tokio::sync::oneshot::channel();
    let output = path.clone();
    let error = await_batch_file_cleanup(
        "late-unlink",
        Some(publication),
        tokio::time::Instant::now(),
        async move {
            proceed.await.expect("release simulated slow unlink");
            tokio::fs::remove_file(output).await?;
            Ok(())
        },
    )
    .await
    .expect_err("batch returns despite the outstanding unlink");
    assert!(error.to_string().contains("removing files"));
    assert!(path.is_file());
    assert!(
        db.try_lock_reuse_publication().is_none(),
        "reuse publication must not start while the unlink is outstanding"
    );
    release.send(()).expect("unlink still running");
    let _gate = tokio::time::timeout(Duration::from_secs(1), db.lock_reuse_publication())
        .await
        .expect("publication resumes after the unlink");
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).expect("clean test directory");
}

#[tokio::test]
async fn deletion_pauses_active_torrent_when_file_lock_becomes_busy_during_stop() {
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let id = "active-torrent";
    db.insert_task(
        id,
        "magnet:?xt=urn:btih:abc",
        "payload.bin",
        "",
        1,
        0,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert active torrent");
    let mut manager = sched_manager(&db, 1);
    occupy_slot(&mut manager, id, 1, "", true);
    let entry = manager.runs.active_mut(id).expect("active torrent");
    let token = entry.token.clone();
    let worker_db = db.clone();
    let (locked, guard) = tokio::sync::oneshot::channel();
    entry.handle = Some(tokio::spawn(async move {
        token.cancelled().await;
        let publication = worker_db
            .try_lock_reuse_publication()
            .expect("lock after stop");
        locked
            .send(publication)
            .expect("retain file lock after worker exit");
    }));
    let (deletion, guard) = tokio::join!(manager.delete_task(id, true), guard);
    let _guard = guard.expect("file lock was acquired during cancellation");
    let error = deletion.expect_err("in-flight file operation prevents deletion");
    assert!(error.to_string().contains("retry deletion"));
    assert_eq!(db.load_task_by_id(id).await.unwrap().unwrap().status, 2);
}

#[tokio::test]
async fn pending_file_clear_restarts_same_task_after_save_dir_returns() {
    let dir = unique_filetrack_test_dir("pending_clear");
    let save_dir = dir.join("mounted");
    let detached = dir.join("detached");
    std::fs::create_dir_all(&save_dir).expect("create save directory");
    let path = save_dir.join("done.bin");
    std::fs::write(&path, b"completed").expect("seed output");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let id = "pending-clear";
    insert_task_at_status(&db, id, &save_dir.to_string_lossy(), "done.bin", 3).await;
    db.update_task_progress(id, 9).await.expect("seed progress");
    assert!(db.begin_task_file_clear(id).await.expect("commit intent"));
    std::fs::remove_file(&path).expect("unlink before interrupted DB commit");
    std::fs::rename(&save_dir, &detached).expect("simulate detached save directory");
    recover_pending_file_clears(&db)
        .await
        .expect("startup recovery");

    let mut manager = sched_manager(&db, 1);
    occupy_slot(&mut manager, "running", 1, "", false);
    assert!(manager.try_restart_missing_task_file(id).await.is_err());
    let retained = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(retained.status, 3);
    assert_eq!(retained.downloaded_bytes, 9);
    assert_eq!(retained.file_clear_state, FileClearState::Pending);

    std::fs::rename(&detached, &save_dir).expect("restore save directory");
    std::fs::write(&path, b"output for a slow unlink").expect("seed the pending output");
    let publication = db.try_lock_reuse_publication().expect("publication guard");
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    let worker = spawn_file_clear_worker(publication, move || {
        entered.send(()).expect("report worker start");
        wait.blocking_recv().expect("release unlink worker");
        std::fs::remove_file(path)
    });
    started.await.expect("worker started before the timeout");
    let error = manager
        .await_primary_file_unlink(id, worker, Duration::ZERO)
        .await
        .expect_err("clear returns before the running unlink finishes");
    assert!(error.to_string().contains("removing output"));
    assert!(
        db.try_lock_reuse_publication().is_none(),
        "a reuse candidate must not publish while the timed-out unlink can still remove it"
    );
    assert!(manager.try_restart_missing_task_file(id).await.is_err());
    assert!(manager.clear_task_file(id).await.is_err());
    let retained = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(retained.file_clear_state, FileClearState::Pending);

    release.send(()).expect("unlink worker still waiting");
    manager
        .pending_file_unlinks
        .get_mut(id)
        .expect("retained unlink worker")
        .await
        .expect("join unlink reaper");
    assert!(db.try_lock_reuse_publication().is_some());
    assert!(
        manager
            .try_restart_missing_task_file(id)
            .await
            .expect("redownload")
    );
    let restarted = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(restarted.status, 0);
    assert_eq!(restarted.downloaded_bytes, 0);
    assert!(!restarted.file_missing);
    assert!(manager.queue.pending.iter().any(|task| task.task_id == id));
    assert!(manager.try_restart_missing_task_file(id).await.is_err());
    cancel_all_active(&manager);
    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[tokio::test]
async fn clearing_again_while_pending_never_unlinks_or_marks_unreachable_dir_cleared() {
    let dir = unique_filetrack_test_dir("pending_reclear");
    let save_dir = dir.join("mounted");
    let detached = dir.join("detached");
    std::fs::create_dir_all(&save_dir).expect("create save directory");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let id = "pending-reclear";
    insert_task_at_status(&db, id, &save_dir.to_string_lossy(), "done.bin", 3).await;
    let path = save_dir.join("done.bin");
    std::fs::write(&path, b"completed output").expect("seed output");
    assert!(db.begin_task_file_clear(id).await.expect("commit intent"));
    std::fs::rename(&save_dir, &detached).expect("simulate detached save directory");

    // An unreachable directory is not evidence of a successful unlink.
    recover_pending_file_clears(&db)
        .await
        .expect("startup recovery");
    let mut manager = sched_manager(&db, 1);
    assert!(manager.try_restart_missing_task_file(id).await.is_err());
    assert!(manager.clear_task_file(id).await.is_err());
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.file_clear_state, FileClearState::Pending);

    // The drive returns and another task has since claimed the same name: the retry must
    // observe the file, return to "present" and refuse to touch the claimed output.
    std::fs::rename(&detached, &save_dir).expect("restore save directory");
    insert_task_at_status(&db, "other", &save_dir.to_string_lossy(), "done.bin", 3).await;
    assert!(manager.clear_task_file(id).await.is_err());
    assert_eq!(
        std::fs::read(&path).expect("claimed output"),
        b"completed output"
    );
    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.file_clear_state, FileClearState::None);
    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[tokio::test]
async fn deleting_cleared_tasks_preserves_replacement_files() {
    let dir = unique_filetrack_test_dir("delete_cleared");
    std::fs::create_dir_all(&dir).expect("create test directory");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let mut manager = sched_manager(&db, 1);
    for id in ["single", "batch-a", "batch-b"] {
        let name = format!("{id}.bin");
        let path = dir.join(&name);
        std::fs::write(&path, b"completed").expect("seed output");
        insert_task_at_status(&db, id, &dir.to_string_lossy(), &name, 3).await;
        manager.clear_task_file(id).await.expect("clear output");
        std::fs::write(&path, b"replacement").expect("write unrelated file");
    }

    manager
        .delete_task("single", true)
        .await
        .expect("delete single task");
    let batch = manager
        .delete_tasks_batch(&["batch-a".to_owned(), "batch-b".to_owned()], true)
        .await
        .expect("delete batch");
    assert_eq!(batch.deleted, 2);
    for id in ["single", "batch-a", "batch-b"] {
        assert!(db.load_task_by_id(id).await.unwrap().is_none());
        assert_eq!(
            std::fs::read(dir.join(format!("{id}.bin"))).expect("read replacement"),
            b"replacement"
        );
    }
    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[tokio::test]
async fn deleting_cleared_tasks_preserves_reused_partials() {
    let dir = unique_filetrack_test_dir("delete_cleared_reused_partials");
    std::fs::create_dir_all(&dir).expect("create test directory");
    let save_dir = dir.to_string_lossy();
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let mut manager = sched_manager(&db, 1);
    let cases = [("single", "new-single"), ("batch", "new-batch")];
    for (history, replacement) in cases {
        let name = format!("{history}.mp4");
        let path = dir.join(&name);
        std::fs::write(&path, b"completed").expect("seed output");
        insert_task_at_status(&db, history, &save_dir, &name, 3).await;
        db.save_audio_url(history, "http://example.com/audio.m4a")
            .await
            .expect("set companion audio URL");
        manager
            .clear_task_file(history)
            .await
            .expect("clear output");
        insert_task_at_status(&db, replacement, &save_dir, &name, 2).await;
        let audio_path = crate::output::build_audio_path(&path);
        for (output, bytes) in [(&path, b"video"), (&audio_path, b"audio")] {
            let temp = format!("{}{}", output.display(), crate::path_guard::TEMP_EXT);
            std::fs::write(temp, bytes).expect("seed replacement partial");
        }
    }

    manager
        .delete_task("single", false)
        .await
        .expect("delete single history record");
    let batch = manager
        .delete_tasks_batch(&["batch".to_owned()], false)
        .await
        .expect("delete batch history record");
    assert_eq!(batch.deleted, 1);
    for (history, replacement) in cases {
        assert!(db.load_task_by_id(history).await.unwrap().is_none());
        assert!(db.load_task_by_id(replacement).await.unwrap().is_some());
        let path = dir.join(format!("{history}.mp4"));
        let audio_path = crate::output::build_audio_path(&path);
        for (output, bytes) in [(&path, b"video"), (&audio_path, b"audio")] {
            let temp = format!("{}{}", output.display(), crate::path_guard::TEMP_EXT);
            let actual = std::fs::read(temp).expect("read replacement partial");
            assert_eq!(actual.as_slice(), bytes);
        }
    }
    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[tokio::test]
async fn pending_file_clear_rejects_rename_and_move_until_resolved() {
    let temp = FiletrackTestDir::new("edit_pending_clear");
    let dir = temp.0.join("original");
    std::fs::create_dir(&dir).unwrap();
    let source = dir.join("done.bin");
    let destination = temp.0.join("relocated");
    std::fs::write(&source, b"completed").unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "pending-clear-edit";
    insert_task_at_status(&db, id, &dir.to_string_lossy(), "done.bin", 3).await;
    assert!(db.begin_task_file_clear(id).await.unwrap());
    let mut manager = sched_manager(&db, 1);

    assert_eq!(
        manager.rename_task(id, "renamed.bin").await,
        Err("file-clear-pending".into())
    );
    let patch = crate::task_edit::storage_move(&db, id, &destination.to_string_lossy())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        manager.begin_task_edit(patch).await,
        Err(error) if error == "file-clear-pending"
    ));
    let pending = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(pending.file_clear_state, FileClearState::Pending);
    assert_eq!(Path::new(&pending.save_dir), dir);
    assert_eq!(pending.file_name, "done.bin");
    assert_eq!(std::fs::read(&source).unwrap(), b"completed");
    assert!(!destination.exists());
    assert!(!dir.join("renamed.bin").exists());

    manager.clear_task_file(id).await.unwrap();
    assert!(!source.exists());
    manager.rename_task(id, "renamed.bin").await.unwrap();
    let cleared = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(cleared.status, 3);
    assert_eq!(cleared.file_clear_state, FileClearState::Cleared);
    assert_eq!(cleared.file_name, "renamed.bin");
}

#[tokio::test]
async fn failed_rename_quarantine_survives_restart_and_delete() {
    let dir = FiletrackTestDir::new("failed_rollback");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    insert_task_at_status(&db, "done", dir.0.to_str().unwrap(), "old.bin", 3).await;
    let old = dir.0.join("old.bin");
    let new = dir.0.join("new.bin");
    std::fs::write(&old, b"original").unwrap();
    let source = rename::Source::open(&old, false).await.unwrap();
    source.publish(&old, &new).await.unwrap();
    std::fs::write(&old, b"foreign").unwrap();
    assert!(source.publish(&new, &old).await.is_err());
    db.quarantine_failed_rename("done").await.unwrap();
    recover_pending_file_clears(&db).await.unwrap();
    sched_manager(&db, 1)
        .delete_task("done", true)
        .await
        .unwrap();
    assert_eq!(std::fs::read(old).unwrap(), b"foreign");
    assert_eq!(std::fs::read(new).unwrap(), b"original");
}

#[tokio::test]
async fn editing_metadata_does_not_make_a_reused_file_deletable() {
    use crate::task_edit::{EditTask, snapshot};

    let dir = FiletrackTestDir::new("edit_reused_output");
    let save_dir = dir.0.to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    let path = dir.0.join("existing.bin");
    std::fs::write(&path, b"outside FluxDown").unwrap();
    let id = "reused";
    insert_task_at_status(&db, id, save_dir, "download.bin", 1).await;
    assert!(
        db.complete_reused_file(
            id,
            (save_dir, "existing.bin"),
            16,
            &format!("sha256={}", "0".repeat(64)),
            crate::file_exists::ExistsDecision::None,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
    );
    let edit = snapshot(&db, id).await.unwrap();
    assert!(!edit.capabilities.rename);
    assert!(!edit.capabilities.storage);

    assert!(matches!(
        manager
            .begin_task_edit(EditTask {
                task_id: id.to_owned(),
                expected_revision: edit.revision,
                category: Some("Reviewed".to_owned()),
                ..Default::default()
            })
            .await
            .unwrap(),
        TaskEditStep::Applied
    ));
    let edited = db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(edited.properties.category, "Reviewed");
    assert_eq!(edited.file_name, "existing.bin");
    manager.delete_task(id, true).await.unwrap();
    assert!(db.load_task_by_id(id).await.unwrap().is_none());
    assert_eq!(std::fs::read(path).unwrap(), b"outside FluxDown");
}

#[tokio::test]
async fn clear_task_file_allows_name_reused_after_clear() {
    let dir = unique_filetrack_test_dir("clear_reused_name");
    std::fs::create_dir_all(&dir).expect("create test directory");
    let save_dir = dir.to_string_lossy();
    let name = "done.bin";
    let path = dir.join(name);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let mut manager = sched_manager(&db, 1);

    std::fs::write(&path, b"first output").expect("seed first output");
    insert_task_at_status(&db, "first", &save_dir, name, 3).await;
    manager.clear_task_file("first").await.expect("clear first");
    assert!(!path.exists());

    std::fs::write(&path, b"second output").expect("seed replacement output");
    insert_task_at_status(&db, "second", &save_dir, name, 3).await;
    manager
        .clear_task_file("second")
        .await
        .expect("clear second while first remains in history");
    assert!(!path.exists());
    for id in ["first", "second"] {
        let task = db.load_task_by_id(id).await.unwrap().unwrap();
        assert_eq!(task.status, 3);
        assert_eq!(task.file_name, name);
        assert_eq!(task.file_clear_state, FileClearState::Cleared);
    }
    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[tokio::test]
async fn deleting_new_owner_of_a_cleared_name_removes_its_file() {
    let dir = unique_filetrack_test_dir("delete_reused_name");
    std::fs::create_dir_all(&dir).expect("create test directory");
    let save_dir = dir.to_string_lossy();
    let name = "done.bin";
    let path = dir.join(name);
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let mut manager = sched_manager(&db, 1);

    std::fs::write(&path, b"first output").expect("seed first output");
    insert_task_at_status(&db, "first", &save_dir, name, 3).await;
    manager.clear_task_file("first").await.expect("clear first");

    // A cleared record keeps only a historical name: the new owner's delete-with-files
    // must remove its own output instead of treating the history row as a claim.
    std::fs::write(&path, b"second output").expect("seed replacement output");
    insert_task_at_status(&db, "second", &save_dir, name, 3).await;
    manager
        .delete_task("second", true)
        .await
        .expect("delete second with files");
    assert!(!path.exists());
    assert!(db.load_task_by_id("second").await.unwrap().is_none());
    let first = db.load_task_by_id("first").await.unwrap().unwrap();
    assert_eq!(first.file_clear_state, FileClearState::Cleared);
    std::fs::remove_dir_all(&dir).expect("remove test directory");
}

#[tokio::test]
async fn clear_task_file_refuses_non_completed_task() {
    let dir = unique_filetrack_test_dir("clear_file_active");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    let file_path = dir.join("partial.bin");
    std::fs::write(&file_path, b"still downloading").expect("write test file");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.insert_task(
        "t-active",
        "http://example.com/partial.bin",
        "partial.bin",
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
    // status stays 0 (pending) — not completed.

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
        Arc::new(RecordingSink::new()),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");

    let result = mgr.clear_task_file("t-active").await;
    assert!(
        matches!(result, Err(crate::error::DownloadError::Other(_))),
        "non-completed task must be refused: {result:?}"
    );
    assert!(
        file_path.exists(),
        "must not touch the file of a non-completed task"
    );

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}
