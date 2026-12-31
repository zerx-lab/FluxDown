//! BitTorrent v2 / 混合种子端到端：引擎下载到完成、完成时逐片复核（v2 = 逐文件 merkle，纯 v2
//! 种子每个文件从分片边界开始、末片较短）、落地内容逐字节一致；只选部分文件时（parts 边车 +
//! 分片对齐的布局）同样正确；之后的完整性校验也按 v2 判定为完好。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fluxdown_engine::bt_verify::BtIntegrityStatus;
use fluxdown_engine::download_manager::NewTaskSpec;
use fluxdown_engine::model::SEEDING_STATUS_ACTIVE;
use librqbit::TorrentVersion;

use super::rule_restart::select_extension;
use super::swarm::{Downloader, PIECE_LEN, Seeder, TORRENT_NAME, Tracker, patterned};

/// 大文件长度不是整片（v2 末片较短 / 混合种子补 padding），另有一个小于一片的文件
/// （v2 只按 pieces root 校验）与子目录。
fn pack() -> Vec<(&'static str, Vec<u8>)> {
    let piece = PIECE_LEN as usize;
    vec![
        ("a.bin", patterned(9 * piece + 100, 1)),
        ("sub/b.bin", patterned(3 * piece + 7, 2)),
        ("c.txt", patterned(3 * 1024 + 5, 3)),
    ]
}

async fn assert_intact(leech: &Downloader, task_id: &str) {
    let check = leech
        .engine
        .manager
        .bt_integrity_check_future(task_id)
        .await
        .expect("integrity check starts");
    let report = check.await.expect("integrity check runs");
    assert_eq!(report.status, BtIntegrityStatus::Intact, "{report:?}");
    assert_eq!(report.bad_pieces, 0, "{report:?}");
    assert!(report.verified_pieces > 0, "{report:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v2_and_hybrid_torrents_download_verify_and_land_byte_identical() {
    for version in [TorrentVersion::V2, TorrentVersion::Hybrid] {
        let tracker = Tracker::start().await;
        let seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        let mut leech = Downloader::start(&tracker).await;
        let id = leech.add(&seeder, &[], false).await;
        let task = leech.wait_done(&id).await;
        assert_eq!(
            (task.status, task.error_message.as_str()),
            (3, ""),
            "{version:?}"
        );
        assert_eq!(task.file_name, TORRENT_NAME, "{version:?}");
        for (rel, bytes) in seeder
            .files
            .iter()
            .filter(|(rel, _)| !rel.starts_with(".pad"))
        {
            assert_eq!(
                leech.landed(&task, rel).await.as_deref(),
                Some(bytes.as_slice()),
                "{version:?} {rel}"
            );
        }
        assert_intact(&leech, &id).await;
        leech.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v2_and_hybrid_partial_selection_lands_only_the_chosen_file() {
    for version in [TorrentVersion::V2, TorrentVersion::Hybrid] {
        let tracker = Tracker::start().await;
        let seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        let b = seeder.index_of("sub/b.bin");
        let mut leech = Downloader::start(&tracker).await;
        let id = leech.add(&seeder, &[b], false).await;
        let task = leech.wait_done(&id).await;
        assert_eq!(
            (task.status, task.error_message.as_str()),
            (3, ""),
            "{version:?}"
        );
        assert_eq!(task.file_name, TORRENT_NAME, "{version:?}");
        assert_eq!(
            leech.landed(&task, "sub/b.bin").await.as_deref(),
            Some(seeder.content_of("sub/b.bin")),
            "{version:?}"
        );
        for rel in ["a.bin", "c.txt"] {
            assert_eq!(leech.landed(&task, rel).await, None, "{version:?} {rel}");
        }
        assert_intact(&leech, &id).await;
        leech.shutdown().await;
    }
}

/// v2 磁力（纯 v2 只有 `btmh`、混合两个 `xt` 都带）：元数据经 BEP 9 取得并按磁力里的哈希核对，
/// 分片层再向对端要，下载完成落地一致；分享出去的磁力与种子的哈希一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v2_and_hybrid_magnets_download_and_share_both_hashes() {
    for version in [TorrentVersion::V2, TorrentVersion::Hybrid] {
        let tracker = Tracker::start().await;
        let seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        let share = fluxdown_engine::bt_local_seed::torrent_share(&seeder.torrent_bytes, &[])
            .expect("share");
        assert_eq!(
            share.magnet.contains("xt=urn:btih:"),
            version == TorrentVersion::Hybrid,
            "{version:?}: {}",
            share.magnet
        );
        assert!(
            share.magnet.contains("xt=urn:btmh:1220"),
            "{}",
            share.magnet
        );
        let mut leech = Downloader::start(&tracker).await;
        let id = leech.add_magnet(&share.magnet).await;
        let task = leech.wait_done(&id).await;
        assert_eq!(
            (task.status, task.error_message.as_str()),
            (3, ""),
            "{version:?}"
        );
        assert_eq!(task.file_name, TORRENT_NAME, "{version:?}");
        for (rel, bytes) in seeder
            .files
            .iter()
            .filter(|(rel, _)| !rel.starts_with(".pad"))
        {
            assert_eq!(
                leech.landed(&task, rel).await.as_deref(),
                Some(bytes.as_slice()),
                "{version:?} {rel}"
            );
        }
        let status = leech
            .engine
            .manager
            .bt_status(&id)
            .await
            .expect("bt status");
        assert_eq!(status.info_hash_v2, share.info_hash_v2, "{version:?}");
        assert_intact(&leech, &id).await;
        leech.shutdown().await;
    }
}

/// 等任务重新挂载完：做种中即返回；回落到「已停止」时连同原因一起报出来。
async fn wait_reseeded(leech: &Downloader, task_id: &str, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let task = leech.task(task_id).await;
        if task.seeding_status == SEEDING_STATUS_ACTIVE {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: not seeding again: status={} message={:?}",
            task.seeding_status,
            task.seeding_message
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 磁力任务完成后搬移、重启都要重新挂载做种：v2 分片层不在元数据交换里，缺了它每一片都无法
/// 校验，文件完好也会报「本地数据不完整 (0 / N)」（#1527）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn magnets_of_every_version_seed_again_after_a_move_and_a_restart() {
    for version in [
        TorrentVersion::V1,
        TorrentVersion::Hybrid,
        TorrentVersion::V2,
    ] {
        let tracker = Tracker::start().await;
        let seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        let share = fluxdown_engine::bt_local_seed::torrent_share(&seeder.torrent_bytes, &[])
            .expect("share");
        let mut leech = Downloader::start(&tracker).await;
        let id = leech.add_magnet(&share.magnet).await;
        let task = leech.wait_done(&id).await;
        assert_eq!(task.status, 3, "{version:?}: {}", task.error_message);
        wait_reseeded(&leech, &id, &format!("{version:?} after completion")).await;

        let moved = leech.work.join("software");
        leech.move_storage(&id, &moved).await.expect("move");
        wait_reseeded(&leech, &id, &format!("{version:?} after the move")).await;

        let mut leech = leech.restart(&tracker).await;
        leech.engine.manager.load_and_send_all_tasks().await;
        wait_reseeded(&leech, &id, &format!("{version:?} after the restart")).await;
        leech.shutdown().await;
    }
}

/// 去掉根级 `piece layers`：磁力元数据交换只传 info，会话目录与任务库里留下的都可能是这个样子。
fn without_piece_layers(torrent: &[u8]) -> Vec<u8> {
    let parsed = librqbit::torrent_from_bytes(torrent).expect("parse torrent");
    [b"d4:info".as_slice(), parsed.info.raw_bytes.as_ref(), b"e"].concat()
}

/// 会话目录里缓存的种子。
fn cached_torrent(leech: &Downloader, torrent: &[u8]) -> PathBuf {
    let hash = librqbit::torrent_from_bytes(torrent)
        .expect("parse torrent")
        .info_hash
        .as_string();
    fluxdown_engine::bt_partfile::persistence_dir(&leech.work.to_string_lossy())
        .join(format!("{hash}.torrent"))
}

/// 按规则导入的磁力从任务库里的元数据快照挂载，快照没有分片层。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rule_imported_v2_magnets_seed_again_after_a_move_and_a_restart() {
    for version in [TorrentVersion::Hybrid, TorrentVersion::V2] {
        let tracker = Tracker::start().await;
        let seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        let share = fluxdown_engine::bt_local_seed::torrent_share(&seeder.torrent_bytes, &[])
            .expect("share");
        let mut leech = Downloader::start(&tracker).await;
        select_extension(&leech, "bin").await;
        let id = leech
            .engine
            .manager
            .create_task(NewTaskSpec {
                url: share.magnet,
                save_dir: leech.work.to_string_lossy().into_owned(),
                bt_rule_import: true,
                unattended_selection: true,
                ..Default::default()
            })
            .await
            .expect("import magnet");
        let task = leech.wait_done(&id).await;
        assert_eq!(task.status, 3, "{version:?}: {}", task.error_message);
        wait_reseeded(&leech, &id, &format!("{version:?} after completion")).await;

        let moved = leech.work.join("software");
        leech.move_storage(&id, &moved).await.expect("move");
        wait_reseeded(&leech, &id, &format!("{version:?} after the move")).await;

        let mut leech = leech.restart(&tracker).await;
        leech.engine.manager.load_and_send_all_tasks().await;
        wait_reseeded(&leech, &id, &format!("{version:?} after the restart")).await;
        leech.shutdown().await;
    }
}

/// v0.6.15-rc.1 续种失败一次就删掉缓存的种子，之后从节点重新取到的没有分片层。文件完好时
/// 按文件算出分片层即可接着做种；文件已损坏时不能算数。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn intact_files_seed_again_when_the_cached_torrent_lost_its_piece_layers() {
    for version in [TorrentVersion::Hybrid, TorrentVersion::V2] {
        let tracker = Tracker::start().await;
        let seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        let share = fluxdown_engine::bt_local_seed::torrent_share(&seeder.torrent_bytes, &[])
            .expect("share");
        let mut leech = Downloader::start(&tracker).await;
        let id = leech.add_magnet(&share.magnet).await;
        let task = leech.wait_done(&id).await;
        assert_eq!(task.status, 3, "{version:?}: {}", task.error_message);
        wait_reseeded(&leech, &id, &format!("{version:?} after completion")).await;

        let cache = cached_torrent(&leech, &seeder.torrent_bytes);
        leech.engine.manager.shutdown().await;
        std::fs::write(&cache, without_piece_layers(&seeder.torrent_bytes)).expect("strip layers");
        let mut leech = leech.restart(&tracker).await;
        leech.engine.manager.load_and_send_all_tasks().await;
        wait_reseeded(&leech, &id, &format!("{version:?} without layers")).await;
        librqbit::torrent_from_bytes(&std::fs::read(&cache).expect("cached torrent"))
            .expect("parse cached torrent")
            .validate_with_piece_layers()
            .expect("the layers are kept for the next start");

        // 缓存整个没了：先向节点取元数据，同样不带分片层。
        leech.engine.manager.shutdown().await;
        std::fs::remove_file(&cache).expect("drop the cached torrent");
        let mut leech = leech.restart(&tracker).await;
        leech.engine.manager.load_and_send_all_tasks().await;
        wait_reseeded(
            &leech,
            &id,
            &format!("{version:?} without a cached torrent"),
        )
        .await;

        leech.engine.manager.shutdown().await;
        std::fs::write(&cache, without_piece_layers(&seeder.torrent_bytes)).expect("strip layers");
        let landed = Path::new(&task.save_dir)
            .join(&task.file_name)
            .join("a.bin");
        let mut bytes = std::fs::read(&landed).expect("landed file");
        bytes[5] ^= 1;
        std::fs::write(&landed, bytes).expect("damage the file");
        let mut leech = leech.restart(&tracker).await;
        leech.engine.manager.load_and_send_all_tasks().await;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let task = leech.task(&id).await;
            assert_ne!(task.seeding_status, SEEDING_STATUS_ACTIVE, "{version:?}");
            if task.seeding_message.contains("local data incomplete") {
                break;
            }
            assert!(Instant::now() < deadline, "{version:?}: {task:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        leech.shutdown().await;
    }
}

/// 用户给的种子文件本来就没有分片层：下载时向对端补齐，重启后仍从库里的原文件挂载。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn torrent_files_without_piece_layers_seed_again_after_a_restart() {
    for version in [TorrentVersion::Hybrid, TorrentVersion::V2] {
        let tracker = Tracker::start().await;
        let mut seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        seeder.torrent_bytes = without_piece_layers(&seeder.torrent_bytes);
        let mut leech = Downloader::start(&tracker).await;
        let id = leech.add(&seeder, &[], false).await;
        let task = leech.wait_done(&id).await;
        assert_eq!(task.status, 3, "{version:?}: {}", task.error_message);
        let mut leech = leech.restart(&tracker).await;
        leech.engine.manager.load_and_send_all_tasks().await;
        wait_reseeded(&leech, &id, &format!("{version:?} after the restart")).await;
        leech.shutdown().await;
    }
}
