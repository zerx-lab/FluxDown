//! BT 存储操作端到端：重命名文件（会话里 / 不在会话里）、强制重新校验（下载中 / 离线）、
//! 移动数据（下载中 / 做种中 / 中断后下次启动接着搬）。

use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use fluxdown_engine::bt_move::{MoveJournal, journal_key};
use fluxdown_engine::bt_task_files::{BtTaskFiles, BtTaskOpError};
use fluxdown_engine::model::SEEDING_STATUS_ACTIVE;

use super::swarm::{Downloader, PIECE_LEN, Seeder, TORRENT_NAME, Tracker, patterned};

/// 做种端限速（B/s）：每秒三块，下载慢到测试能在途中动手。
const SLOW: u32 = 48 * 1024;
const PIECE: u64 = PIECE_LEN as u64;

fn pack() -> Vec<(&'static str, Vec<u8>)> {
    let big = 24 * PIECE_LEN as usize;
    vec![
        ("a.bin", patterned(big, 1)),
        ("sub/b.bin", patterned(big, 2)),
        ("c.txt", patterned(3 * 1024 + 5, 3)),
    ]
}

#[cfg(all(windows, any(feature = "plugins", feature = "components")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn completed_files_allow_shared_read_during_upload_and_after_restart() {
    check_shared_read_while_seeding(false).await;
}

#[cfg(all(windows, any(feature = "plugins", feature = "components")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn magnet_completed_files_allow_shared_read_during_upload_and_after_restart() {
    check_shared_read_while_seeding(true).await;
}

#[cfg(all(windows, any(feature = "plugins", feature = "components")))]
async fn check_shared_read_while_seeding(use_magnet: bool) {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;

    let tracker = Tracker::start().await;
    let payload = patterned(128 * 1024, 42);
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("payload.bin", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&payload).unwrap();
    let files = vec![
        ("sample.zip", zip.finish().unwrap().into_inner()),
        ("other.bin", patterned(24_490, 9)),
    ];
    let origin = Seeder::start(&files, &tracker, None).await;
    let mut host = Downloader::start(&tracker).await;
    let id = if use_magnet {
        let share = fluxdown_engine::bt_local_seed::torrent_share(&origin.torrent_bytes, &[])
            .expect("create magnet link");
        host.add_magnet(&share.magnet).await
    } else {
        host.add(&origin, &[], false).await
    };
    let task = host.wait_done(&id).await;
    assert_eq!(task.status, 3, "{}", task.error_message);
    origin.session.stop().await;
    for phase in ["fresh", "restart", "legacy"] {
        if phase != "fresh" {
            if phase == "legacy" {
                let parts =
                    fluxdown_engine::bt_partfile::sidecar_path(&host.work.to_string_lossy(), &id);
                std::fs::remove_file(parts).expect("simulate an older download without a sidecar");
            }
            host = host.restart(&tracker).await;
            host.engine.manager.load_and_send_all_tasks().await;
        }
        wait_until("active seeder", || async {
            host.task(&id).await.seeding_status == SEEDING_STATUS_ACTIVE
        })
        .await;
        let path = Path::new(&task.save_dir)
            .join(&task.file_name)
            .join("sample.zip");
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(path)
            .expect("open with FILE_SHARE_READ while seeding");
        let mut archive = zip::ZipArchive::new(reader).expect("open ZIP while seeding");
        let mut bytes = Vec::new();
        archive
            .by_name("payload.bin")
            .unwrap()
            .read_to_end(&mut bytes)
            .expect("extract member and verify CRC");
        assert_eq!(bytes, payload);

        let target = host.work.join(format!("receiver-{phase}"));
        receive_and_check(
            &origin.torrent_bytes,
            host.engine.manager.bt_port_status().listen_port,
            &target,
            &files,
        )
        .await;
        drop(archive);
    }
    host.shutdown().await;
}

#[cfg(windows)]
async fn receive_and_check(
    torrent_bytes: &[u8],
    port: u16,
    target: &Path,
    files: &[(&str, Vec<u8>)],
) {
    use std::net::Ipv4Addr;
    let peer = librqbit::Session::new_with_opts(
        target.to_path_buf(),
        librqbit::SessionOptions {
            dht: None,
            disable_trackers: true,
            disable_local_service_discovery: true,
            mse_mode: librqbit::MseMode::Disabled,
            ..Default::default()
        },
    )
    .await
    .expect("isolated receiving peer");
    let received = peer
        .add_torrent(
            librqbit::AddTorrent::from_bytes(torrent_bytes.to_vec()),
            Some(librqbit::AddTorrentOptions {
                initial_peers: Some(vec![(Ipv4Addr::LOCALHOST, port).into()]),
                output_folder: Some(target.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .expect("add to receiver")
        .into_handle()
        .expect("receiving torrent");
    tokio::time::timeout(Duration::from_secs(60), received.wait_until_completed())
        .await
        .expect("seed did not deliver all pieces")
        .expect("receiver verification failed");
    for (rel, expected) in files {
        assert_eq!(
            &std::fs::read(target.join(rel)).expect("received file"),
            expected
        );
    }
    peer.stop().await;
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_seed_uploads_cross_file_piece_after_staging_cleanup() {
    let tracker = Tracker::start().await;
    // Both files fit in one piece. The receiver needs the unselected tail to verify it.
    let files = vec![("a.bin", patterned(7001, 3)), ("b.bin", patterned(9001, 7))];
    assert!(files.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() <= PIECE_LEN as usize);
    let origin = Seeder::start(&files, &tracker, None).await;
    let mut host = Downloader::start(&tracker).await;
    let id = host.add(&origin, &[origin.index_of("a.bin")], false).await;
    let task = host.wait_done(&id).await;
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(
        task.seeding_status, SEEDING_STATUS_ACTIVE,
        "{}",
        task.seeding_message
    );
    // 暂存目录在完成状态落库后由后台清理。
    let stage = host.stage_dir(&id).await;
    wait_until("staging cleanup", || async { !stage.try_exists().unwrap() }).await;
    assert!(host.landed(&task, "b.bin").await.is_none());
    origin.session.stop().await;
    receive_and_check(
        &origin.torrent_bytes,
        host.engine.manager.bt_port_status().listen_port,
        &host.work.join("receiver-partial"),
        &files,
    )
    .await;
    host.shutdown().await;
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seed_storage_failure_keeps_download_completed() {
    let tracker = Tracker::start().await;
    let files = pack();
    let origin = Seeder::start(&files, &tracker, Some(SLOW)).await;
    let mut host = Downloader::start(&tracker).await;
    let id = host.add(&origin, &[], false).await;
    let sidecar = fluxdown_engine::bt_partfile::sidecar_path(&host.work.to_string_lossy(), &id);
    std::fs::create_dir_all(sidecar).expect("block sidecar publication with a directory");
    let task = host.wait_done(&id).await;
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(
        task.seeding_status,
        fluxdown_engine::bt_seeding::SeedingStopReason::UserStopped.as_i32()
    );
    assert!(
        task.seeding_message.contains("could not start seeding"),
        "{}",
        task.seeding_message
    );
    for (rel, bytes) in files {
        assert_eq!(host.landed(&task, rel).await.as_ref(), Some(&bytes));
    }
    host.shutdown().await;
}

fn path_of(files: &BtTaskFiles, index: u32) -> &str {
    files
        .files
        .iter()
        .find(|file| file.index == index)
        .unwrap_or_else(|| panic!("file {index} is not listed: {files:?}"))
        .path
        .as_str()
}

fn downloaded(files: &BtTaskFiles, index: u32) -> u64 {
    files
        .files
        .iter()
        .find(|file| file.index == index)
        .unwrap_or_else(|| panic!("file {index} is not listed: {files:?}"))
        .downloaded
}

/// 把整个文件写成零、长度不变（模拟磁盘上的数据坏了）。哪些片已下完取决于选片顺序，
/// 整个文件写坏才能保证命中已校验的片。
fn zero_file(path: &Path) {
    let len = std::fs::metadata(path)
        .unwrap_or_else(|error| panic!("stat {}: {error}", path.display()))
        .len();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    file.seek(SeekFrom::Start(0)).expect("seek");
    file.write_all(&vec![0u8; usize::try_from(len).expect("fits")])
        .expect("zero the file");
    file.sync_all().expect("sync");
}

async fn wait_until<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(60);
    while !cond().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renamed_files_land_under_their_new_names() {
    let tracker = Tracker::start().await;
    let seeder = Seeder::start(&pack(), &tracker, Some(SLOW)).await;
    let (a, b, c) = (
        seeder.index_of("a.bin"),
        seeder.index_of("sub/b.bin"),
        seeder.index_of("c.txt"),
    );
    let mut leech = Downloader::start(&tracker).await;
    let id = leech.add(&seeder, &[], false).await;
    leech
        .wait_for_files(&id, "a.bin to make progress", |files| {
            files.editable && downloaded(files, a) >= PIECE
        })
        .await;

    // 会话里：librqbit 当场挪文件。
    let manager = &mut leech.engine.manager;
    manager
        .rename_bt_file(&id, b, "Renamed\\B.bin")
        .await
        .expect("rename b.bin while downloading");
    assert_eq!(path_of(&leech.files(&id).await, b), "Renamed/B.bin");
    let manager = &mut leech.engine.manager;
    for bad in ["../escape.bin", "", "x/./y"] {
        assert!(
            matches!(
                manager.rename_bt_file(&id, c, bad).await,
                Err(BtTaskOpError::InvalidArgument(_))
            ),
            "{bad:?}"
        );
    }
    // 与别的文件（含刚改过名的）撞名，不区分大小写。
    assert!(matches!(
        manager.rename_bt_file(&id, c, "renamed/b.bin").await,
        Err(BtTaskOpError::InvalidArgument(_))
    ));
    assert!(matches!(
        manager.rename_bt_file("missing", c, "x").await,
        Err(BtTaskOpError::NotFound)
    ));

    // 不在会话里（暂停后重启）：直接挪 staging 里的文件，下次启动带上重命名表。
    leech.engine.manager.pause_task(&id).await;
    let paused = leech.wait_done(&id).await;
    assert_eq!(paused.status, 2, "{}", paused.error_message);
    let mut leech = leech.restart(&tracker).await;
    assert_eq!(path_of(&leech.files(&id).await, b), "Renamed/B.bin");
    leech
        .engine
        .manager
        .rename_bt_file(&id, c, "docs/说明 c.txt")
        .await
        .expect("rename c.txt while the task is not running");
    let stage = leech.stage_dir(&id).await;
    assert!(
        stage.join("docs/说明 c.txt").is_file() && !stage.join("c.txt").exists(),
        "the staged file moved"
    );
    // 改回原名就是撤销。
    leech
        .engine
        .manager
        .rename_bt_file(&id, c, "c.txt")
        .await
        .expect("rename back");
    leech
        .engine
        .manager
        .rename_bt_file(&id, c, "docs/说明 c.txt")
        .await
        .expect("rename again");

    leech.engine.manager.resume_task(&id).await;
    seeder.unthrottle();
    let task = leech.wait_done(&id).await;
    assert_eq!(task.status, 3, "download failed: {}", task.error_message);
    assert_eq!(task.file_name, TORRENT_NAME);
    assert_eq!(
        leech.landed(&task, "a.bin").await.as_deref(),
        Some(seeder.content_of("a.bin"))
    );
    assert_eq!(
        leech.landed(&task, "Renamed/B.bin").await.as_deref(),
        Some(seeder.content_of("sub/b.bin"))
    );
    assert_eq!(
        leech.landed(&task, "docs/说明 c.txt").await.as_deref(),
        Some(seeder.content_of("c.txt"))
    );
    assert_eq!(leech.landed(&task, "sub/b.bin").await, None);
    assert_eq!(leech.landed(&task, "c.txt").await, None);
    // 已完成的任务不能再改名。
    assert!(matches!(
        leech.engine.manager.rename_bt_file(&id, a, "z.bin").await,
        Err(BtTaskOpError::StateConflict(_))
    ));
    leech.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn force_recheck_while_running_downloads_the_damaged_piece_again() {
    let tracker = Tracker::start().await;
    let seeder = Seeder::start(&pack(), &tracker, Some(SLOW)).await;
    let a = seeder.index_of("a.bin");
    let mut leech = Downloader::start(&tracker).await;
    let id = leech.add(&seeder, &[], false).await;
    leech
        .wait_for_files(&id, "a.bin to have pieces", |files| {
            downloaded(files, a) >= 3 * PIECE
        })
        .await;

    // 把已校验的数据写坏。新加的任务完成时不再全量重哈希（位图都来自读盘 / 写盘校验），
    // 不重新校验的话坏数据会原样落盘。
    zero_file(&leech.stage_dir(&id).await.join("a.bin"));
    leech
        .engine
        .manager
        .recheck_bt_task(&id)
        .await
        .expect("recheck while running");
    seeder.unthrottle();
    let task = leech.wait_done(&id).await;
    assert_eq!(task.status, 3, "download failed: {}", task.error_message);
    for rel in ["a.bin", "sub/b.bin", "c.txt"] {
        assert_eq!(
            leech.landed(&task, rel).await.as_deref(),
            Some(seeder.content_of(rel)),
            "{rel}"
        );
    }
    assert!(matches!(
        leech.engine.manager.recheck_bt_task(&id).await,
        Err(BtTaskOpError::StateConflict(_))
    ));
    assert!(matches!(
        leech.engine.manager.recheck_bt_task("missing").await,
        Err(BtTaskOpError::NotFound)
    ));
    leech.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn force_recheck_of_a_paused_task_saves_the_checked_progress() {
    let tracker = Tracker::start().await;
    let seeder = Seeder::start(&pack(), &tracker, Some(SLOW)).await;
    let a = seeder.index_of("a.bin");
    let mut leech = Downloader::start(&tracker).await;
    let id = leech.add(&seeder, &[], false).await;
    leech
        .wait_for_files(&id, "a.bin to have pieces", |files| {
            downloaded(files, a) >= 3 * PIECE
        })
        .await;
    leech.engine.manager.pause_task(&id).await;
    let paused = leech.wait_done(&id).await;
    assert_eq!(paused.status, 2, "{}", paused.error_message);

    // 重启后任务不在会话里：以暂停态加入会话校验，校验出的进度落库（坏掉的片不算），仍是暂停。
    let mut leech = leech.restart(&tracker).await;
    let before = downloaded(&leech.files(&id).await, a);
    assert!(
        before >= 3 * PIECE,
        "a.bin has pieces before the damage: {before}"
    );
    zero_file(&leech.stage_dir(&id).await.join("a.bin"));
    leech
        .engine
        .manager
        .recheck_bt_task(&id)
        .await
        .expect("recheck a paused task");
    let db_progress = || {
        let db = leech.engine.db.clone();
        let id = id.clone();
        async move {
            db.load_task_by_id(&id)
                .await
                .expect("load")
                .expect("task")
                .downloaded_bytes
        }
    };
    let files_total = |files: &BtTaskFiles| {
        files
            .files
            .iter()
            .map(|file| i64::try_from(file.downloaded).expect("fits"))
            .sum::<i64>()
    };
    // 校验结束后进度落库一次：库里的值等于句柄校验出的各文件之和；写坏的 a.bin 一片不剩。
    let mut checked = leech.files(&id).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    while !(downloaded(&checked, a) == 0 && files_total(&checked) == db_progress().await) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the checked progress to be saved: {checked:?}, saved {}",
            db_progress().await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        checked = leech.files(&id).await;
    }
    assert_eq!(leech.task(&id).await.status, 2, "still paused");
    // 校验中 / 校验后再来一次也行（会话里的暂停句柄当场重新校验）。
    leech
        .engine
        .manager
        .recheck_bt_task(&id)
        .await
        .expect("recheck the paused handle again");

    leech.engine.manager.resume_task(&id).await;
    seeder.unthrottle();
    let task = leech.wait_done(&id).await;
    assert_eq!(task.status, 3, "download failed: {}", task.error_message);
    for rel in ["a.bin", "sub/b.bin", "c.txt"] {
        assert_eq!(
            leech.landed(&task, rel).await.as_deref(),
            Some(seeder.content_of(rel)),
            "{rel}"
        );
    }
    leech.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_a_download_and_a_seed_keeps_them_going() {
    let tracker = Tracker::start().await;
    let seeder = Seeder::start(&pack(), &tracker, Some(SLOW)).await;
    let a = seeder.index_of("a.bin");
    let mut leech = Downloader::start(&tracker).await;
    let id = leech.add(&seeder, &[], false).await;
    leech
        .wait_for_files(&id, "a.bin to make progress", |files| {
            downloaded(files, a) >= PIECE
        })
        .await;
    // 搬移只接受已开始的任务：等「下载中」落库，否则校验目标前先被状态检查拒掉。
    leech.wait_for_status(&id, 1).await;
    let old_dir = leech.work.clone();
    let old_stage = leech.stage_dir(&id).await;

    // 拒绝：相对路径、搬进自己的数据里。目标与当前相同什么都不做。
    for bad in ["relative/dir".into(), old_stage.join("inside")] {
        let result = leech.move_storage(&id, &bad).await;
        assert!(
            matches!(result, Err(BtTaskOpError::InvalidArgument(_))),
            "{bad:?}: {result:?}"
        );
    }
    leech
        .move_storage(&id, &old_dir)
        .await
        .expect("same folder");
    assert_eq!(leech.task(&id).await.save_dir, old_dir.to_string_lossy());

    // 下载中：暂停、搬走 staging、在新目录继续下载。
    let moved_dir = old_dir.join("moved");
    leech
        .move_storage(&id, &moved_dir)
        .await
        .expect("move a running download");
    let moved = leech.task(&id).await;
    assert_eq!(moved.save_dir, moved_dir.to_string_lossy());
    assert!(!old_stage.exists(), "nothing left at the old place");
    assert!(leech.stage_dir(&id).await.join("a.bin").is_file());
    seeder.unthrottle();
    let task = leech.wait_done(&id).await;
    assert_eq!(task.status, 3, "download failed: {}", task.error_message);
    assert_eq!(task.save_dir, moved_dir.to_string_lossy());
    for rel in ["a.bin", "sub/b.bin", "c.txt"] {
        assert_eq!(
            leech.landed(&task, rel).await.as_deref(),
            Some(seeder.content_of(rel)),
            "{rel}"
        );
    }

    // 做种中：目标里已有同名条目时什么都不动。
    let seed_dir = old_dir.join("seed here");
    std::fs::create_dir_all(seed_dir.join(TORRENT_NAME)).expect("taken name");
    assert!(matches!(
        leech.move_storage(&id, &seed_dir).await,
        Err(BtTaskOpError::Conflict(_))
    ));
    assert!(moved_dir.join(TORRENT_NAME).join("a.bin").is_file());
    std::fs::remove_dir(seed_dir.join(TORRENT_NAME)).expect("free the name");

    let seeding = |leech: &Downloader| {
        let db = leech.engine.db.clone();
        let id = id.clone();
        async move {
            db.load_task_by_id(&id)
                .await
                .expect("load")
                .expect("task")
                .seeding_status
                == SEEDING_STATUS_ACTIVE
        }
    };
    wait_until("the task to seed", || seeding(&leech)).await;
    leech
        .move_storage(&id, &seed_dir)
        .await
        .expect("move a seeding task");
    let task = leech.task(&id).await;
    assert_eq!(task.save_dir, seed_dir.to_string_lossy());
    assert!(!moved_dir.join(TORRENT_NAME).exists());
    for rel in ["a.bin", "sub/b.bin", "c.txt"] {
        assert_eq!(
            leech.landed(&task, rel).await.as_deref(),
            Some(seeder.content_of(rel)),
            "{rel}"
        );
    }
    // 搬完重新挂载做种（本地数据校验通过后）。
    wait_until("the moved task to seed again", || seeding(&leech)).await;
    leech.shutdown().await;
}

/// 文件都已落盘、还没记成完成时被强杀：下次接着完成，不重下，也不多出「(1)」。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kill_between_landing_and_completion_does_not_download_again() {
    let tracker = Tracker::start().await;
    // 整块对齐：只选一个文件时不依赖未选文件的边界字节（真实强杀时它们还在暂存目录里）。
    let size = 4 * PIECE_LEN as usize;
    let files = [
        ("a.bin", patterned(size, 1)),
        ("sub/b.bin", patterned(size, 2)),
    ];
    let seeder = Seeder::start(&files, &tracker, None).await;
    for selected in [&["a.bin", "sub/b.bin"][..], &["sub/b.bin"][..]] {
        seeder.unthrottle();
        let mut leech = Downloader::start(&tracker).await;
        let indices: Vec<_> = selected.iter().map(|rel| seeder.index_of(rel)).collect();
        let id = leech.add(&seeder, &indices, false).await;
        let done = leech.wait_done(&id).await;
        assert_eq!(done.status, 3, "{}", done.error_message);

        // 回到落盘后、提交前的样子：哨兵还在，状态未完成；做种者已离线。
        let mut leech = leech.restart(&tracker).await;
        let db = leech.engine.db.clone();
        db.set_config(&format!("bt_completion_top_{id}"), &done.file_name)
            .await
            .expect("sentinel");
        db.update_task_status(&id, 2, "").await.expect("unfinished");
        seeder.throttle();

        leech.engine.manager.load_and_send_all_tasks().await;
        leech.engine.manager.resume_task(&id).await;
        let again = leech.wait_done(&id).await;
        assert_eq!(again.status, 3, "{}", again.error_message);
        assert_eq!(again.file_name, done.file_name);
        for rel in selected {
            assert_eq!(
                leech.landed(&again, rel).await.as_deref(),
                Some(seeder.content_of(rel)),
                "{rel}"
            );
        }
        let work = leech.work.clone();
        let extra = move |mark: &str| {
            std::fs::read_dir(&work)
                .expect("work dir")
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .any(|name| name.contains(mark))
        };
        assert!(!extra("(1)"));
        wait_until("the staging folder to go", || {
            std::future::ready(!extra(".bt_stage_"))
        })
        .await;
        leech.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_move_is_finished_on_the_next_start() {
    let tracker = Tracker::start().await;
    let seeder = Seeder::start(&pack(), &tracker, Some(SLOW)).await;
    let a = seeder.index_of("a.bin");
    let mut leech = Downloader::start(&tracker).await;
    let id = leech.add(&seeder, &[], false).await;
    leech
        .wait_for_files(&id, "a.bin to make progress", |files| {
            downloaded(files, a) >= PIECE
        })
        .await;
    leech.engine.manager.pause_task(&id).await;
    let paused = leech.wait_done(&id).await;
    assert_eq!(paused.status, 2, "{}", paused.error_message);
    let have = downloaded(&leech.files(&id).await, a);

    // 模拟搬到一半进程退出：日志已写，staging 里的一个文件已在新目录。
    let from = leech.work.clone();
    let to = from.join("target");
    let stage_name = format!(".bt_stage_{id}");
    std::fs::create_dir_all(to.join(&stage_name)).expect("target stage");
    std::fs::rename(
        from.join(&stage_name).join("c.txt"),
        to.join(&stage_name).join("c.txt"),
    )
    .expect("half of the move");
    let journal = MoveJournal {
        from: from.to_string_lossy().into_owned(),
        to: to.to_string_lossy().into_owned(),
        names: vec![stage_name.clone()],
        reseed: false,
        track_flat: None,
    };
    leech
        .engine
        .db
        .set_config(&journal_key(&id), &journal.encode())
        .await
        .expect("write journal");

    let mut leech = leech.restart(&tracker).await;
    leech.engine.manager.load_and_send_all_tasks().await;
    let task = leech.task(&id).await;
    assert_eq!(task.save_dir, to.to_string_lossy());
    assert!(!from.join(&stage_name).exists());
    assert!(to.join(&stage_name).join("a.bin").is_file());
    assert!(to.join(&stage_name).join("c.txt").is_file());
    assert_eq!(
        leech
            .engine
            .db
            .get_config(&journal_key(&id))
            .await
            .expect("read"),
        None,
        "the journal is gone"
    );
    assert_eq!(
        downloaded(&leech.files(&id).await, a),
        have,
        "the progress survived the move"
    );

    leech.engine.manager.resume_task(&id).await;
    seeder.unthrottle();
    let task = leech.wait_done(&id).await;
    assert_eq!(task.status, 3, "download failed: {}", task.error_message);
    for rel in ["a.bin", "sub/b.bin", "c.txt"] {
        assert_eq!(
            leech.landed(&task, rel).await.as_deref(),
            Some(seeder.content_of(rel)),
            "{rel}"
        );
    }
    leech.shutdown().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bt_archive_moves_only_the_single_selected_file_and_preserves_torrent_layout() {
    use fluxdown_engine::category_route::CategoryRoute;

    const ARCHIVE: &str = r#"globalThis.archive = ctx => ctx.phase === "complete" && ctx.detectedType?.mime === "image/png" ? {category:"image"} : null;"#;
    let tracker = Tracker::start().await;
    let png = [
        b"\x89PNG\r\n\x1a\n".as_slice(),
        &patterned(PIECE_LEN as usize * 2 + 37, 7),
    ]
    .concat();
    let files = vec![
        ("sub/photo.txt", png.clone()),
        ("sub/neighbor.bin", patterned(PIECE_LEN as usize * 3, 8)),
        ("outside.bin", patterned(PIECE_LEN as usize + 19, 9)),
    ];
    let seeder = Seeder::start(&files, &tracker, None).await;
    let mut downloader = Downloader::start(&tracker).await;
    downloader.install_archive_plugin(ARCHIVE).await;
    let route = CategoryRoute {
        base_dir: downloader.work.to_string_lossy().into_owned(),
        archive_categories: [(
            "image".to_owned(),
            downloader
                .work
                .join("Configured Photos")
                .to_string_lossy()
                .into_owned(),
        )]
        .into(),
        ..Default::default()
    };

    let selected = seeder.index_of("sub/photo.txt");
    let task_id = downloader
        .add_with_route(&seeder, &[selected], false, Some(route.clone()))
        .await;
    let done = downloader.wait_done(&task_id).await;
    assert_eq!(done.status, 3, "download failed: {}", done.error_message);
    let destination = downloader.work.join("Configured Photos");
    let archived = downloader
        .drain_done_until_save_dir(&task_id, &destination)
        .await;
    assert_eq!(archived.file_name, TORRENT_NAME);
    let archived_file = destination.join(TORRENT_NAME).join("sub/photo.txt");
    assert_eq!(
        tokio::fs::read(&archived_file)
            .await
            .expect("archived file"),
        png
    );
    assert!(
        !destination
            .join(TORRENT_NAME)
            .join("sub/neighbor.bin")
            .exists(),
        "unselected neighbor must not be installed despite shared boundary pieces"
    );
    assert!(
        !downloader.work.join(TORRENT_NAME).exists(),
        "original torrent root should have moved"
    );

    let mut downloader = downloader.restart(&tracker).await;
    downloader.engine.manager.load_and_send_all_tasks().await;
    let restored = downloader.task(&task_id).await;
    assert_eq!(restored.save_dir, destination.to_string_lossy());
    assert_eq!(
        tokio::fs::read(&archived_file)
            .await
            .expect("reseeded file"),
        seeder.content_of("sub/photo.txt"),
        "restart must retain valid BT sidecar/storage mapping"
    );
    wait_until("the archived task to reseed", || async {
        downloader.task(&task_id).await.seeding_status == SEEDING_STATUS_ACTIVE
    })
    .await;
    assert_eq!(
        downloaded(&downloader.files(&task_id).await, selected),
        u64::try_from(png.len()).expect("PNG size")
    );
    downloader.shutdown().await;

    let mut downloader = Downloader::start(&tracker).await;
    downloader.install_archive_plugin(ARCHIVE).await;
    let all_selected = downloader
        .add_with_route(
            &seeder,
            &[],
            false,
            Some(CategoryRoute {
                base_dir: downloader.work.to_string_lossy().into_owned(),
                ..Default::default()
            }),
        )
        .await;
    let done = downloader.wait_done(&all_selected).await;
    assert_eq!(done.status, 3, "download failed: {}", done.error_message);
    assert_eq!(Path::new(&done.save_dir), downloader.work);
    downloader.shutdown().await;

    let mut downloader = Downloader::start(&tracker).await;
    downloader.install_archive_plugin(ARCHIVE).await;
    let explicit_dir = downloader
        .add_with_route(&seeder, &[selected], false, None)
        .await;
    let done = downloader.wait_done(&explicit_dir).await;
    assert_eq!(done.status, 3, "download failed: {}", done.error_message);
    assert_eq!(Path::new(&done.save_dir), downloader.work);
    downloader.shutdown().await;
}

/// 下载刚完成、归档还没开始就退出：下次启动补做，只做一次。
#[cfg(feature = "plugins")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archive_interrupted_by_quitting_is_done_on_the_next_start() {
    use fluxdown_engine::category_route::CategoryRoute;

    const ARCHIVE: &str =
        r#"globalThis.archive = ctx => ctx.phase === "complete" ? {category:"image"} : null;"#;
    let tracker = Tracker::start().await;
    let files = vec![("photo.bin", patterned(PIECE_LEN as usize + 37, 7))];
    let seeder = Seeder::start(&files, &tracker, None).await;
    let mut downloader = Downloader::start(&tracker).await;
    downloader.install_archive_plugin(ARCHIVE).await;
    let destination = downloader.work.join("Photos");
    let route = CategoryRoute {
        base_dir: downloader.work.to_string_lossy().into_owned(),
        archive_categories: [(
            "image".to_owned(),
            destination.to_string_lossy().into_owned(),
        )]
        .into(),
        ..Default::default()
    };
    let task_id = downloader
        .add_with_route(&seeder, &[0], false, Some(route))
        .await;
    let done = downloader.wait_done(&task_id).await;
    assert_eq!(done.status, 3, "download failed: {}", done.error_message);
    assert_eq!(Path::new(&done.save_dir), downloader.work);

    let mut downloader = downloader.restart(&tracker).await;
    downloader.engine.manager.load_and_send_all_tasks().await;
    downloader
        .drain_done_until_save_dir(&task_id, &destination)
        .await;
    let pending = format!("bt_pending_archive_{task_id}");
    let record = downloader.engine.db.get_config(&pending).await;
    assert_eq!(record.expect("read pending archive"), None);
    downloader.shutdown().await;
}
