//! 落盘名与占名。

use super::*;

#[cfg(feature = "bt")]
#[test]
fn webhook_provisional_file_name_follows_source_protocol() {
    assert_eq!(
        webhook_provisional_file_name("https://cdn.example.com/a/My%20File.iso?token=x"),
        "My File.iso"
    );
    assert_eq!(
        webhook_provisional_file_name("ftp://mirror.example.com/pub/f.tar.gz"),
        "f.tar.gz"
    );
    assert_eq!(
        webhook_provisional_file_name("magnet:?xt=urn:btih:abc&dn=Ubuntu%2024.04"),
        "Ubuntu 24.04"
    );
    // 无 dn 的磁力 / 本地哨兵给不出可靠名字，宁可留空也不编造。
    assert_eq!(webhook_provisional_file_name("magnet:?xt=urn:btih:abc"), "");
    assert_eq!(webhook_provisional_file_name("torrent-file://local"), "");
}

#[test]
fn dedup_filename_sync_overwrite_keeps_name_when_only_final_exists() {
    let dir = unique_dedup_dir("final");
    std::fs::create_dir_all(&dir).expect("prepare or clean test files");
    std::fs::write(dir.join("test.txt"), b"old").expect("prepare or clean test files");

    let result = dedup_filename_sync(
        &dir,
        "test.txt",
        &HashSet::new(),
        &OverwritePolicy::Any,
        false,
        false,
    );
    assert_eq!(
        result, "test.txt",
        "overwrite 模式下仅最终文件存在必须保留原名（finalize 时覆盖）"
    );
    // rename 模式(默认)对同一状态照旧编号改名。
    let result = dedup_filename_sync(
        &dir,
        "test.txt",
        &HashSet::new(),
        &OverwritePolicy::Never,
        false,
        false,
    );
    assert_eq!(result, "test (1).txt");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[test]
fn dedup_filename_sync_overwrite_temp_file_still_conflicts() {
    let dir = unique_dedup_dir("temp");
    std::fs::create_dir_all(&dir).expect("prepare or clean test files");
    // 在途下载的临时文件是硬冲突——绝不覆盖其他任务的在途产物。
    std::fs::write(
        dir.join(format!("test.txt{}", crate::path_guard::TEMP_EXT)),
        b"partial",
    )
    .expect("prepare or clean test files");

    let result = dedup_filename_sync(
        &dir,
        "test.txt",
        &HashSet::new(),
        &OverwritePolicy::Any,
        false,
        false,
    );
    assert_eq!(result, "test (1).txt");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[test]
fn dedup_filename_sync_overwrite_reserved_hit_still_conflicts() {
    let dir = unique_dedup_dir("reserved");
    std::fs::create_dir_all(&dir).expect("prepare or clean test files");
    // 磁盘干净,但兄弟任务已预订同名 temp 路径。
    let mut reserved = HashSet::new();
    reserved.insert(dir.join(format!("video.mp4{}", crate::path_guard::TEMP_EXT)));

    let result = dedup_filename_sync(
        &dir,
        "video.mp4",
        &reserved,
        &OverwritePolicy::Any,
        false,
        false,
    );
    assert_eq!(result, "video (1).mp4");

    // 同名目录也不覆盖(文件不能盖到目录上)。
    std::fs::create_dir_all(dir.join("data.bin")).expect("prepare or clean test files");
    let result = dedup_filename_sync(
        &dir,
        "data.bin",
        &HashSet::new(),
        &OverwritePolicy::Any,
        false,
        false,
    );
    assert_eq!(result, "data (1).bin");
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[test]
fn file_exists_behavior_from_config_str_parses_known_values_and_falls_back_to_rename() {
    assert_eq!(
        FileExistsBehavior::from_config_str("overwrite"),
        FileExistsBehavior::Overwrite
    );
    assert_eq!(
        FileExistsBehavior::from_config_str("skip"),
        FileExistsBehavior::Skip
    );
    assert_eq!(
        FileExistsBehavior::from_config_str("rename"),
        FileExistsBehavior::Rename
    );
    // 未识别 / 缺省值一律回退到 Rename（现状默认行为）。
    assert_eq!(
        FileExistsBehavior::from_config_str(""),
        FileExistsBehavior::Rename
    );
    assert_eq!(
        FileExistsBehavior::from_config_str("bogus"),
        FileExistsBehavior::Rename
    );
}

/// F042 回归：`is_safe_file_name` 必须拒绝所有会使
/// `save_dir.join(name)` 退化为 `save_dir` 本身或逃逸出 `save_dir` 的输入。
/// 尤其是 `"."`（CurDir），历史上被漏判为安全，可导致 BT 删除路径
/// `remove_dir_all` 整个保存目录。
#[test]
fn is_safe_file_name_rejects_dangerous_names() {
    // 危险输入：必须返回 false。
    assert!(!is_safe_file_name(""), "empty string must be rejected");
    assert!(!is_safe_file_name("."), "CurDir must be rejected (F042)");
    assert!(!is_safe_file_name(".."), "ParentDir must be rejected");
    assert!(
        !is_safe_file_name("../escape.txt"),
        "leading parent traversal must be rejected"
    );
    assert!(
        !is_safe_file_name("foo/../bar"),
        "embedded parent traversal must be rejected"
    );
    assert!(
        !is_safe_file_name("./file.txt"),
        "leading CurDir must be rejected"
    );
    #[cfg(unix)]
    assert!(
        !is_safe_file_name("/etc/passwd"),
        "absolute path must be rejected"
    );
}

/// 合法的单段文件名（含中文、空格、点号扩展名）必须仍判为安全，
/// 确保 F042 的收紧没有误伤正常下载文件名。
#[test]
fn is_safe_file_name_accepts_normal_names() {
    assert!(is_safe_file_name("movie.mp4"));
    assert!(is_safe_file_name("我的文件 (1).zip"));
    assert!(is_safe_file_name("archive.tar.gz"));
    assert!(is_safe_file_name("name_without_ext"));
    // BT 单顶层目录名（无分隔符）仍是合法的直接子项。
    assert!(is_safe_file_name("My Torrent Folder"));
}

#[test]
fn split_relative_file_name_moves_subdirs_into_save_dir() {
    let base = std::path::Path::new("dl");
    let joined = |parts: &[&str]| {
        parts
            .iter()
            .fold(base.to_path_buf(), |dir, part| dir.join(part))
            .to_string_lossy()
            .into_owned()
    };
    // #716：aria2 `out=folder/file.zip` 落到 `dl/folder/file.zip`，不是 `folder_file.zip`。
    assert_eq!(
        split_relative_file_name("dl", "folder/sub\\file.zip"),
        (joined(&["folder", "sub"]), "file.zip".to_string())
    );
    assert_eq!(
        split_relative_file_name("dl", ".git/.gitattributes"),
        (joined(&["git"]), ".gitattributes".to_string())
    );
    // 穿越与根前缀不能逃出 save_dir。
    assert_eq!(
        split_relative_file_name("dl", "../../etc/passwd"),
        (joined(&["etc"]), "passwd".to_string())
    );
    assert_eq!(
        split_relative_file_name("dl", "C:\\x\\a.bin"),
        (joined(&["C_", "x"]), "a.bin".to_string())
    );
    // 无分隔符、或 save_dir 未定时原样返回。
    assert_eq!(
        split_relative_file_name("dl", "a b.zip"),
        ("dl".to_string(), "a b.zip".to_string())
    );
    assert_eq!(
        split_relative_file_name("", "x/a.zip"),
        (String::new(), "x/a.zip".to_string())
    );
}

// -------------------------------------------------------------------------
// 文件跟踪（FluxDown #11）：task_target_path / probe_artifact / scan_missing_files
// -------------------------------------------------------------------------

/// FluxDown #11：空名与路径穿越/绝对路径必须解析为 `None`——无法安全判定
/// 存在性时跳过该任务，而不是把 `save_dir` 本身或盘外路径当成目标文件。
#[test]
fn task_target_path_rejects_unsafe_or_empty_names() {
    assert_eq!(
        task_target_path("save/dir", ""),
        None,
        "empty name must be rejected"
    );
    assert_eq!(
        task_target_path("save/dir", "."),
        None,
        "CurDir must be rejected"
    );
    assert_eq!(
        task_target_path("save/dir", ".."),
        None,
        "ParentDir must be rejected"
    );
    #[cfg(unix)]
    assert_eq!(
        task_target_path("save/dir", "/etc/passwd"),
        None,
        "absolute path must be rejected"
    );
    #[cfg(windows)]
    assert_eq!(
        task_target_path("C:\\save\\dir", "C:\\Windows\\System32"),
        None,
        "absolute path must be rejected"
    );
}

/// 正常文件名必须解析为 `save_dir` 下的直接子路径。
#[test]
fn task_target_path_joins_safe_name_onto_save_dir() {
    assert_eq!(
        task_target_path("save/dir", "movie.mp4"),
        Some(PathBuf::from("save/dir").join("movie.mp4"))
    );
}

#[tokio::test]
async fn rename_database_failure_rolls_back_main_temp_and_audio_files() {
    let (dir, db, injector) = sqlite_fault_fixture("rename_db_failure").await;
    insert_task_at_status(&db, "rename-db", &dir.to_string_lossy(), "old.bin", 2).await;
    db.record_audio_output("rename-db", "old.audio.m4a")
        .await
        .expect("register audio output");
    db.record_audio_partial("rename-db", "old.audio.m4a.fdownloading")
        .await
        .expect("register audio partial");
    let files = [
        ("old.bin", b"final".as_slice()),
        ("old.bin.fdownloading", b"partial".as_slice()),
        ("old.audio.m4a", b"audio".as_slice()),
        ("old.audio.m4a.fdownloading", b"audio partial".as_slice()),
    ];
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).expect("write rename fixture");
    }
    sqlx::query("CREATE TRIGGER reject_name BEFORE UPDATE OF file_name ON tasks BEGIN SELECT RAISE(FAIL, 'name write rejected'); END")
            .execute(&injector).await.expect("install name failure");
    let mut manager = sched_manager(&db, 1);
    let error = manager
        .rename_task("rename-db", "new.bin")
        .await
        .expect_err("DB failure must fail rename");
    assert!(error.contains("name write rejected"), "{error}");
    for (name, bytes) in files {
        assert_eq!(
            std::fs::read(dir.join(name)).expect("old file restored"),
            bytes
        );
        assert!(
            !dir.join(name.replacen("old", "new", 1)).exists(),
            "new path must be rolled back"
        );
    }
    assert_eq!(
        db.load_task_by_id("rename-db")
            .await
            .expect("load")
            .expect("task")
            .file_name,
        "old.bin"
    );
    drop(manager);
    injector.close().await;
    db.close().await;
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning(
            "download-manager-test",
            "remove rename failure fixture",
            &error,
        );
    }
}

#[tokio::test]
async fn start_name_failure_releases_reservation_and_reports_error() {
    let (dir, db, injector) = sqlite_fault_fixture("start_name_failure").await;
    std::fs::write(dir.join("old.bin"), b"existing data").expect("write conflicting final file");
    sqlx::query("CREATE TRIGGER reject_start_name BEFORE UPDATE OF file_name ON tasks BEGIN SELECT RAISE(FAIL, 'start name write rejected'); END")
            .execute(&injector).await.expect("install start failure");
    let mut manager = sched_manager(&db, 1);
    let mut done = manager.take_done_rx().expect("done receiver");
    let mut progress = manager.take_progress_rx().expect("progress receiver");
    let id = manager
        .create_task(NewTaskSpec {
            url: "http://127.0.0.1:1/old.bin".to_string(),
            save_dir: dir.to_string_lossy().into_owned(),
            file_name: "old.bin".to_string(),
            hint_file_size: -1,
            ..Default::default()
        })
        .await
        .expect("task row creation succeeds");
    let finished = tokio::time::timeout(std::time::Duration::from_secs(2), done.recv())
        .await
        .expect("failed prelude must terminate")
        .expect("done frame");
    assert_eq!(finished.task_id, id);
    assert!(
        lock_reserved(&manager.reserved_temp_paths).is_empty(),
        "failed name persistence must release its reservation"
    );
    manager.on_task_done(finished).await;
    let frame = progress.recv().await.expect("failure progress");
    assert_eq!(frame.status, 4);
    assert!(frame.error_message.contains("start name write rejected"));
    assert_eq!(
        std::fs::read(dir.join("old.bin")).expect("read existing final"),
        b"existing data"
    );
    let task = db.load_task_by_id(&id).await.expect("load").expect("task");
    assert_eq!(task.status, 4);
    assert_eq!(task.file_name, "old.bin");
    manager.shutdown().await;
    drop(manager);
    injector.close().await;
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning(
            "download-manager-test",
            "remove start failure fixture",
            &error,
        );
    }
}

/// dedup_same_url 开启时，活跃任务的重复 URL 直接返回既有任务 id，不建
/// 新任务；关闭（默认）时行为不变，允许重复。
#[tokio::test]
async fn create_task_dedup_same_url_returns_existing_active_task() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.set_config("dedup_same_url", "true")
        .await
        .expect("set config");
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db,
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
    // 占满唯一并发槽：两次 create_task 都走排队分支，不触发真实下载。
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

    let first_id = mgr
        .create_task(NewTaskSpec {
            url: "http://example.com/dup.bin#ignored-fragment".to_string(),
            save_dir: "/tmp".to_string(),
            file_name: "dup.bin".to_string(),
            ..Default::default()
        })
        .await
        .expect("create first task");

    // 同一 URL（fragment 不同）第二次创建：应返回同一个任务 id，DB 里
    // 仍然只有一条任务记录。
    let second_id = mgr
        .create_task(NewTaskSpec {
            url: "http://example.com/dup.bin#other-fragment".to_string(),
            save_dir: "/tmp".to_string(),
            file_name: "dup.bin".to_string(),
            ..Default::default()
        })
        .await
        .expect("dedup should return existing task id");
    assert_eq!(first_id, second_id);

    let all_tasks = mgr.db.load_all_tasks().await.expect("load tasks");
    assert_eq!(
        all_tasks.len(),
        1,
        "dedup_same_url 必须阻止建第二条重复任务记录"
    );
}

#[tokio::test]
async fn create_task_without_dedup_config_allows_duplicate_urls() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    // dedup_same_url 未设置 → 默认关闭，保持历史行为。
    let sink = Arc::new(RecordingSink::new());
    let mut mgr = DownloadManager::new(
        db,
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

    let first_id = mgr
        .create_task(NewTaskSpec {
            url: "http://example.com/dup2.bin".to_string(),
            save_dir: "/tmp".to_string(),
            file_name: "dup2.bin".to_string(),
            ..Default::default()
        })
        .await
        .expect("create first task");
    let second_id = mgr
        .create_task(NewTaskSpec {
            url: "http://example.com/dup2.bin".to_string(),
            save_dir: "/tmp".to_string(),
            file_name: "dup2.bin".to_string(),
            ..Default::default()
        })
        .await
        .expect("create second task");
    assert_ne!(first_id, second_id);
    let all_tasks = mgr.db.load_all_tasks().await.expect("load tasks");
    assert_eq!(all_tasks.len(), 2);
}

/// 重命名核心契约：最终文件与 `.fdownloading` 临时文件随 DB `file_name`
/// 一并迁移；成功后广播一次任务快照。
#[tokio::test]
async fn rename_task_moves_files_and_updates_db() {
    let dir = unique_filetrack_test_dir("rename_ok");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let save_dir = dir.to_string_lossy().to_string();
    std::fs::write(dir.join("old.bin"), b"data").expect("write final");
    std::fs::write(
        dir.join(format!("old2.bin{}", crate::path_guard::TEMP_EXT)),
        b"partial",
    )
    .expect("write temp");

    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "r-done", &save_dir, "old.bin", 3).await;
    insert_task_at_status(&db, "r-paused", &save_dir, "old2.bin", 2).await;
    db.update_task_progress("r-paused", 7)
        .await
        .expect("record progress");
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

    let partial = dir.join(format!("new.bin{}", crate::path_guard::TEMP_EXT));
    let reservation =
        super::super::ReservedTempPath::try_new(&mgr.reserved_temp_paths, partial.clone())
            .expect("reserve destination");
    assert_eq!(
        mgr.rename_task("r-done", "new.bin").await.unwrap_err(),
        "target-exists"
    );
    drop(reservation);
    std::fs::write(&partial, b"another download").unwrap();
    assert_eq!(
        mgr.rename_task("r-done", "new.bin").await.unwrap_err(),
        "target-exists"
    );
    assert_eq!(std::fs::read(&partial).unwrap(), b"another download");
    assert_eq!(std::fs::read(dir.join("old.bin")).unwrap(), b"data");
    std::fs::remove_file(partial).unwrap();
    mgr.rename_task("r-done", "new.bin").await.expect("rename");
    assert!(!dir.join("old.bin").exists(), "old final must be gone");
    assert!(dir.join("new.bin").exists(), "new final must exist");
    let t = db
        .load_task_by_id("r-done")
        .await
        .expect("load")
        .expect("task");
    assert_eq!(t.file_name, "new.bin");
    assert!(
        sink.events()
            .iter()
            .any(|e| matches!(e, EngineEvent::TasksSnapshot(_))),
        "successful rename must broadcast a tasks snapshot"
    );

    // 暂停任务：`.fdownloading` 临时文件迁移，续传路径按新名重建。
    mgr.rename_task("r-paused", "new2.bin")
        .await
        .expect("rename paused");
    assert!(
        dir.join(format!("new2.bin{}", crate::path_guard::TEMP_EXT))
            .exists(),
        "temp file must follow the rename"
    );
    let t = db
        .load_task_by_id("r-paused")
        .await
        .expect("load")
        .expect("task");
    assert_eq!(t.file_name, "new2.bin");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        // Windows 上 DB 句柄可能仍持有目录；清理不改变行为断言结果。
        crate::logger::report_warning("download-manager-test", "remove test directory", &error);
    }
}

#[tokio::test]
async fn rename_task_rejects_shared_audio_before_moving_primary() {
    let dir = unique_filetrack_test_dir("rename_shared_audio");
    std::fs::create_dir_all(dir.join("alias")).expect("create test directory");
    let save_dir = dir.to_string_lossy();
    let alias = dir.join("alias").join("..");
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let mut mgr = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: save_dir.to_string(),
            app_data_dir: String::new(),
            data_dir: dir.clone(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
        },
        Arc::new(crate::NoopSink),
        Arc::new(crate::NoopSelection),
    )
    .expect("construct manager");
    for (id, primary, sidecar, status) in [
        ("final", "movie.mp4", "movie.audio.m4a".into(), 3),
        (
            "partial",
            "clip.mp4",
            format!("clip.audio.m4a{}", crate::path_guard::TEMP_EXT),
            2,
        ),
    ] {
        insert_task_at_status(&db, id, &save_dir, primary, status).await;
        db.save_audio_url(id, "https://example.com/audio")
            .await
            .expect("record audio");
        if status == 3 {
            db.record_audio_output(id, &sidecar).await.unwrap();
        } else {
            db.record_audio_partial(id, &sidecar).await.unwrap();
        }
        std::fs::write(dir.join(primary), b"video").expect("write primary");
        std::fs::write(dir.join(&sidecar), b"audio").expect("write sidecar");
        let owner = format!("owner-{id}");
        insert_task_at_status(&db, &owner, &save_dir, "incoming", 1).await;
        assert!(
            db.complete_reused_file(
                &owner,
                (&alias.to_string_lossy(), &sidecar),
                5,
                &format!("sha256={}", "0".repeat(64)),
                crate::file_exists::ExistsDecision::None,
                &CancellationToken::new(),
            )
            .await
            .expect("record preexisting reuse")
        );

        assert_eq!(
            mgr.rename_task(id, "renamed.mp4").await,
            Err("shared-source-file".into())
        );
        assert_eq!(
            std::fs::read(dir.join(primary)).expect("keep primary"),
            b"video"
        );
        assert_eq!(
            std::fs::read(dir.join(sidecar)).expect("keep sidecar"),
            b"audio"
        );
        assert!(!dir.join("renamed.mp4").exists());
        let task = db.load_task_by_id(id).await.expect("load").expect("task");
        assert_eq!(task.file_name, primary);
    }
    std::fs::remove_dir_all(dir).expect("clean test directory");
}

/// 没起跑过的任务只有候选名：改名不得带走同名的成品，或另一个下载的残片。
#[tokio::test]
async fn renaming_a_task_that_never_ran_leaves_foreign_files_alone()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = FiletrackTestDir::new("rename_never_ran");
    let db = Db::connect("sqlite::memory:").await?;
    insert_task_at_status(&db, "later", &dir.0.to_string_lossy(), "movie.mp4", 2).await;
    let partial = format!("movie.mp4{}", crate::path_guard::TEMP_EXT);
    std::fs::write(dir.0.join("movie.mp4"), b"finished earlier")?;
    std::fs::write(dir.0.join(&partial), b"another download")?;

    let mut manager = sched_manager(&db, 1);
    manager.rename_task("later", "movie2.mp4").await?;

    let task = db.load_task_by_id("later").await?.ok_or("task row")?;
    assert_eq!(task.file_name, "movie2.mp4");
    let mut names = std::fs::read_dir(&dir.0)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort_unstable();
    assert_eq!(names, ["movie.mp4".to_owned(), partial]);
    Ok(())
}

/// 改属性时只改大小写：不区分大小写的卷上目标就是源文件自己，不算重名。
#[tokio::test]
async fn editing_only_the_name_casing_succeeds() -> Result<(), Box<dyn std::error::Error>> {
    use crate::task_edit::{EditTask, snapshot};

    let partial = crate::path_guard::TEMP_EXT;
    for (status, suffix, stopping) in [
        (3, "", false),
        (2, partial, false),
        (4, partial, false),
        (0, partial, false),
        (2, partial, true),
    ] {
        let dir = FiletrackTestDir::new(&format!("edit_case_only_{status}_{stopping}"));
        let db = Db::connect("sqlite::memory:").await?;
        insert_task_at_status(&db, "t", &dir.0.to_string_lossy(), "Clip.mp4", status).await;
        db.update_task_progress("t", 5).await?;
        std::fs::write(dir.0.join(format!("Clip.mp4{suffix}")), b"video")?;
        let mut manager = sched_manager(&db, 1);
        if stopping {
            occupy_slot(&mut manager, "t", 1, "", false);
            manager.runs.active_mut("t").ok_or("run")?.handle = Some(tokio::spawn(async {}));
            manager.runs.stop("t", false, true);
        }
        let patch = EditTask {
            task_id: "t".to_owned(),
            expected_revision: snapshot(&db, "t").await?.revision,
            file_name: Some("clip.mp4".to_owned()),
            tags: Some(vec!["kept".to_owned()]),
            ..Default::default()
        };
        let mut step = manager.begin_task_edit(patch).await?;
        if let TaskEditStep::Waiting(session) = step {
            assert!(stopping);
            let done = crate::downloader::outcome::WorkerOutcome::Cancelled;
            manager
                .on_task_done(TaskDone::finished("t".to_owned(), 1, done))
                .await;
            step = manager.continue_task_edit(session).await?;
        }
        assert!(matches!(step, TaskEditStep::Applied));

        let task = db.load_task_by_id("t").await?.ok_or("task row")?;
        assert_eq!(task.file_name, "clip.mp4");
        assert_eq!(task.properties.tags, ["kept"]);
        let names = std::fs::read_dir(&dir.0)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(names, [format!("clip.mp4{suffix}")]);
    }
    Ok(())
}

/// 同一分享的条目地址相同：不同条目不是重复链接，同一条目与分享链接本身仍命中既有任务。
#[tokio::test]
async fn url_dedup_tells_share_members_apart() -> Result<(), Box<dyn std::error::Error>> {
    let share = "https://share.example.com/s/abc";
    let db = Db::connect("sqlite::memory:").await?;
    db.set_config("dedup_same_url", "true").await?;
    db.insert_task("first", share, "a.bin", "/tmp", 1, 0, "", "", "", 0)
        .await?;
    db.set_task_resolver_item("first", "item-a").await?;
    db.update_task_status("first", 2, "").await?;
    let mut manager = sched_manager(&db, 1);
    let spec = |item: &str| NewTaskSpec {
        url: share.to_owned(),
        save_dir: "/tmp".to_owned(),
        file_name: "member.bin".to_owned(),
        resolver_item: item.to_owned(),
        start_paused: true,
        ..Default::default()
    };
    let same = manager.create_task(spec("item-a")).await;
    assert_eq!(same.as_deref(), Some("first"));
    let page = manager.create_task(spec("")).await;
    assert_eq!(page.as_deref(), Some("first"));
    let other = manager.create_task(spec("item-b")).await;
    assert!(other.is_some_and(|id| id != "first"));
    Ok(())
}

#[tokio::test]
async fn rename_task_case_only_renames_primary_and_registered_audio() {
    let dir = FiletrackTestDir::new("rename_case_only");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "rename-case", &dir.0.to_string_lossy(), "Clip.mp4", 3).await;
    db.record_audio_output("rename-case", "Clip.audio.m4a")
        .await
        .expect("register audio");
    std::fs::write(dir.0.join("Clip.mp4"), b"video").expect("write video");
    std::fs::write(dir.0.join("Clip.audio.m4a"), b"audio").expect("write audio");

    let mut manager = sched_manager(&db, 1);
    manager
        .rename_task("rename-case", "clip.mp4")
        .await
        .expect("rename video and audio");
    let mut names: Vec<_> = std::fs::read_dir(&dir.0)
        .expect("list renamed files")
        .map(|entry| entry.expect("directory entry").file_name())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            std::ffi::OsString::from("clip.audio.m4a"),
            std::ffi::OsString::from("clip.mp4"),
        ]
    );
    assert_eq!(
        std::fs::read(dir.0.join("clip.mp4")).expect("video"),
        b"video"
    );
    assert_eq!(
        std::fs::read(dir.0.join("clip.audio.m4a")).expect("audio"),
        b"audio"
    );
    let task = db
        .load_task_by_id("rename-case")
        .await
        .expect("load task")
        .expect("task");
    assert_eq!(task.file_name, "clip.mp4");
    let cleanup = db
        .load_cleanup_task("rename-case")
        .await
        .expect("load cleanup record")
        .expect("cleanup record");
    assert_eq!(cleanup.audio_output_name, "clip.audio.m4a");
}

#[tokio::test]
async fn rename_task_case_only_rejects_distinct_primary_and_sidecar_targets() {
    let dir = FiletrackTestDir::new("rename_case_collision");
    std::fs::write(dir.0.join("Clip.mp4"), b"video").expect("write video");
    if dir.0.join("clip.mp4").try_exists().expect("check casing") {
        // This filesystem treats the two spellings as one entry.
        return;
    }
    std::fs::write(dir.0.join("Clip.audio.m4a"), b"audio").expect("write audio");
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task_at_status(&db, "rename-case", &dir.0.to_string_lossy(), "Clip.mp4", 3).await;
    db.record_audio_output("rename-case", "Clip.audio.m4a")
        .await
        .expect("register audio");
    let mut manager = sched_manager(&db, 1);

    for target in ["clip.audio.m4a", "clip.mp4"] {
        let target = dir.0.join(target);
        std::fs::write(&target, b"unrelated").expect("write collision");
        assert_eq!(
            manager.rename_task("rename-case", "clip.mp4").await,
            Err("target-exists".into()),
            "{}",
            target.display()
        );
        assert_eq!(std::fs::read(&target).expect("foreign file"), b"unrelated");
        assert_eq!(
            std::fs::read(dir.0.join("Clip.mp4")).expect("original video"),
            b"video"
        );
        assert_eq!(
            std::fs::read(dir.0.join("Clip.audio.m4a")).expect("original audio"),
            b"audio"
        );
        std::fs::remove_file(target).expect("reset collision");
    }
    assert_eq!(
        db.load_task_by_id("rename-case")
            .await
            .expect("load task")
            .expect("task")
            .file_name,
        "Clip.mp4"
    );
}

#[tokio::test]
async fn fresh_mpd_tracks_are_named_and_cleared_by_ownership() {
    let dir = unique_filetrack_test_dir("fresh_mpd_audio_conflict");
    std::fs::create_dir_all(&dir).unwrap();
    let existing_audio = dir.join("video.audio.m4a");
    std::fs::write(&existing_audio, b"existing audio").unwrap();
    let ffmpeg = dir.join("unusable-ffmpeg");
    std::fs::write(&ffmpeg, b"not an executable").unwrap();
    let (base, server) = redownload_test_server(None, None).await;
    let db = Db::connect("sqlite::memory:").await.unwrap();
    db.set_config(
        crate::components::CONFIG_FFMPEG_PATH,
        &ffmpeg.to_string_lossy(),
    )
    .await
    .unwrap();
    let mut manager = sched_manager(&db, 1);
    let mut done_rx = manager.take_done_rx().unwrap();
    for (manifest, video, has_audio) in [
        ("video.mpd", "video (1).mp4", true),
        ("solo.mpd", "solo.mp4", false),
    ] {
        let id = manager
            .create_task(NewTaskSpec {
                url: format!("{base}/{manifest}"),
                file_name: manifest.to_owned(),
                save_dir: dir.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.task_id, id);
        manager.on_task_done(done).await;
        let task = db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert_eq!(task.file_name, video);
        let video = dir.join(video);
        let audio = crate::output::build_audio_path(&video);
        assert_eq!(std::fs::read(&video).unwrap(), b"new video");
        if has_audio {
            assert_eq!(std::fs::read(&audio).unwrap(), b"new audio");
        } else {
            std::fs::write(&audio, b"independent audio").unwrap();
        }

        manager.clear_task_file(&id).await.unwrap();
        assert!(!video.exists());
        if has_audio {
            assert!(!audio.exists());
        } else {
            assert_eq!(std::fs::read(&audio).unwrap(), b"independent audio");
        }
        let retained = db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(retained.file_clear_state, FileClearState::Cleared);
    }
    assert_eq!(std::fs::read(existing_audio).unwrap(), b"existing audio");
    server.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_hls_fallback_checks_audio_at_the_final_mp4_name() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = unique_filetrack_test_dir("fresh_hls_audio_conflict");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("video.audio.m4a"), b"existing audio").unwrap();
    let ffmpeg = dir.join("failing-mux");
    // HLS fetches the separate audio rendition only if the version probe succeeds.
    std::fs::write(&ffmpeg, "#!/bin/sh\n[ \"$1\" = -version ]\n").unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (base, server) = redownload_test_server(Some(dir.clone()), None).await;
    let db = Db::connect("sqlite::memory:").await.unwrap();
    db.set_config(
        crate::components::CONFIG_FFMPEG_PATH,
        &ffmpeg.to_string_lossy(),
    )
    .await
    .unwrap();
    let mut manager = sched_manager(&db, 1);
    let mut done_rx = manager.take_done_rx().unwrap();
    let id = manager
        .create_task(NewTaskSpec {
            url: format!("{base}/video.m3u8"),
            file_name: "video.m3u8".into(),
            save_dir: dir.to_string_lossy().into_owned(),
            unattended_selection: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let done = tokio::time::timeout(Duration::from_secs(15), done_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.task_id, id);
    manager.on_task_done(done).await;
    let task = db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(task.file_name, "video (1) (2).mp4");
    let video = dir.join(task.file_name);
    let audio = crate::output::build_audio_path(&video);
    assert_eq!(std::fs::read(&video).unwrap(), b"initnew video");
    assert_eq!(std::fs::read(&audio).unwrap(), b"new audio");

    manager.rename_task(&id, "renamed.mp4").await.unwrap();
    assert!(!video.exists());
    assert!(!audio.exists());
    std::fs::write(&audio, b"replacement at old name").unwrap();
    let video = dir.join("renamed.mp4");
    let renamed_audio = crate::output::build_audio_path(&video);
    assert_eq!(std::fs::read(&renamed_audio).unwrap(), b"new audio");
    manager.clear_task_file(&id).await.unwrap();
    assert!(!video.exists());
    assert!(!renamed_audio.exists());
    assert_eq!(std::fs::read(audio).unwrap(), b"replacement at old name");
    for (name, bytes) in [
        ("video.audio.m4a", b"existing audio".as_slice()),
        ("video (1).mp4", b"late video".as_slice()),
        ("video (1) (1).audio.m4a", b"late audio".as_slice()),
    ] {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), bytes);
    }
    server.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn editing_completed_video_renames_registered_audio_only() {
    use crate::task_edit::{EditTask, snapshot};

    let dir = FiletrackTestDir::new("edit_completed_video_audio");
    let save_dir = dir.0.to_str().unwrap();
    let destination = dir.0.join("destination");
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let id = "done";
    insert_task_at_status(&db, id, save_dir, "movie.mp4", 3).await;
    db.record_audio_output(id, "registered-audio.m4a")
        .await
        .unwrap();
    db.record_audio_partial(id, "registered-partial.m4a.fdownloading")
        .await
        .unwrap();
    db.add_task_artifact(id, "registered-audio.m4a")
        .await
        .unwrap();
    db.add_task_artifact(id, "registered-partial.m4a.fdownloading")
        .await
        .unwrap();
    let companions = [
        (
            "registered-audio.m4a",
            "clip.audio.m4a",
            b"audio".as_slice(),
        ),
        (
            "registered-partial.m4a.fdownloading",
            "clip.audio.m4a.fdownloading",
            b"audio partial".as_slice(),
        ),
    ];
    for (old, _, bytes) in companions {
        std::fs::write(dir.0.join(old), bytes).unwrap();
    }
    std::fs::write(dir.0.join("movie.mp4"), b"video").unwrap();
    let unrelated = dir.0.join("movie.audio.m4a");
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let patch = EditTask {
        task_id: id.to_owned(),
        expected_revision: snapshot(&db, id).await.unwrap().revision,
        file_name: Some("clip.mp4".to_owned()),
        save_dir: Some(destination.to_str().unwrap().to_owned()),
        ..Default::default()
    };
    let mut manager = sched_manager(&db, 1);
    let TaskEditStep::Started(relocate) = manager.begin_task_edit(patch).await.unwrap() else {
        panic!("renaming a completed task must relocate its files");
    };
    manager.finish_task_edit(relocate.await).await.unwrap();

    assert!(!dir.0.join("movie.mp4").exists());
    assert_eq!(
        std::fs::read(destination.join("clip.mp4")).unwrap(),
        b"video"
    );
    assert_eq!(std::fs::read(unrelated).unwrap(), b"unrelated");
    for (old, new, bytes) in companions {
        assert!(!dir.0.join(old).exists());
        assert_eq!(std::fs::read(destination.join(new)).unwrap(), bytes);
    }
    let owned = db.load_cleanup_task(id).await.unwrap().unwrap();
    assert_eq!(Path::new(&owned.save_dir), destination);
    assert_eq!(owned.file_name, "clip.mp4");
    assert_eq!(owned.audio_output_name, "clip.audio.m4a");
    assert_eq!(owned.audio_partial_name, "clip.audio.m4a.fdownloading");
    let mut artifacts = db.load_task_artifacts(id).await.unwrap();
    artifacts.sort_unstable();
    assert_eq!(artifacts, ["clip.audio.m4a", "clip.audio.m4a.fdownloading"]);
}

#[tokio::test]
async fn ordinary_completed_rename_requires_audio_registration() {
    let dir = FiletrackTestDir::new("ordinary_completed_rename_audio");
    let save_dir = dir.0.to_str().unwrap();
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut manager = sched_manager(&db, 1);
    for (id, registered) in [("legacy", true), ("unrelated", false)] {
        let old_video = format!("{id}.mp4");
        let old_audio = format!("{id}.audio.m4a");
        let new_video = format!("{id}-clip.mp4");
        let new_audio = format!("{id}-clip.audio.m4a");
        insert_task_at_status(&db, id, save_dir, &old_video, 3).await;
        db.save_audio_url(id, "https://example.com/audio.m4a")
            .await
            .unwrap();
        if registered {
            db.add_task_artifact(id, &old_audio).await.unwrap();
        }
        std::fs::write(dir.0.join(&old_video), b"video").unwrap();
        std::fs::write(dir.0.join(&old_audio), b"audio").unwrap();

        manager.rename_task(id, &new_video).await.unwrap();

        assert_eq!(std::fs::read(dir.0.join(new_video)).unwrap(), b"video");
        let (kept, absent) = if registered {
            assert_eq!(
                db.load_task_artifacts(id).await.unwrap(),
                [new_audio.as_str()]
            );
            (new_audio, old_audio)
        } else {
            (old_audio, new_audio)
        };
        assert_eq!(std::fs::read(dir.0.join(kept)).unwrap(), b"audio");
        assert!(!dir.0.join(absent).exists());
    }
}

#[tokio::test]
async fn standalone_pair_rename_preserves_audio_and_rebinds_the_video_checkpoint() {
    assert_paused_pair_path_edit_preserves_checkpoint(false).await;
}
