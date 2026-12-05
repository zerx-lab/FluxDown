//! 离线节点的有界窗口 BT 取数（`bt_window`）端到端：真实做种端 + 本地 tracker，下载端是窗口会话。
//!
//! 覆盖：嵌套目录与 padding 的种子按「文件序号 / 分片号」落盘、分片与 piece 边界不对齐、服务端已有的分片与
//! 不上传的文件只进 piece 草稿；窗口只取打开的 piece，窗口取空之后再打开新的 piece 仍能继续；磁力只解析元数据。

#![cfg(feature = "bt-window")]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use fluxdown_engine::bt_window::{
    FileRoute, WindowAddSpec, WindowSession, WindowSessionOptions, WindowTorrent, parse_torrent,
};
use librqbit::TorrentVersion;
use tokio::time::timeout;

use super::swarm::{PIECE_LEN, Seeder, TORRENT_NAME, Tracker, patterned, remove_dir, unique_dir};

const PIECE: u64 = PIECE_LEN as u64;
const STEP: Duration = Duration::from_secs(30);

fn pack() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a.bin", patterned(40 * 1024 + 100, 1)),
        ("disc 2/sub/b.bin", patterned(70 * 1024, 2)),
        ("z.txt", patterned(5 * 1024, 3)),
    ]
}

async fn session(work: &Path) -> Arc<WindowSession> {
    WindowSession::start(WindowSessionOptions {
        work_dir: work.to_path_buf(),
        listen_port: 0,
        proxy_url: None,
        admit: Arc::new(|_| true),
        dht: false,
        public_trackers: Vec::new(),
    })
    .await
    .expect("window session")
}

/// 收齐 `want` 里的 piece 校验通知（顺序不限）。
async fn wait_pieces(torrent: &mut WindowTorrent, want: &BTreeSet<u32>) {
    let mut got = BTreeSet::new();
    while !want.is_subset(&got) {
        let piece = timeout(STEP, torrent.next_completed())
            .await
            .unwrap_or_else(|_| panic!("pieces {want:?} not verified in time, got {got:?}"))
            .expect("torrent still in the session");
        got.insert(piece);
    }
}

fn slice(bytes: &[u8], start: u64, end: u64) -> &[u8] {
    let start = usize::try_from(start).expect("start");
    let end = usize::try_from(end).expect("end");
    &bytes[start..end]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nested_and_padded_torrents_stage_upload_parts_and_scratch_only_what_is_skipped() {
    for version in [TorrentVersion::V1, TorrentVersion::Hybrid] {
        let tracker = Tracker::start().await;
        let seeder = Seeder::start_versioned(&pack(), &tracker, None, version).await;
        let parsed = parse_torrent(&seeder.torrent_bytes).expect("parsed torrent");
        assert_eq!(parsed.name.as_deref(), Some(TORRENT_NAME), "{version:?}");
        let rels: Vec<&str> = seeder.files.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(parsed.paths, rels, "{version:?}: 嵌套目录原样保留");

        let a = seeder.index_of("a.bin");
        let b = seeder.index_of("disc 2/sub/b.bin");
        // a 按 20 KiB 分片（与 16 KiB piece 不对齐）；b 按 32 KiB 分片、第 2 片服务端已有；z 与 padding 不上传。
        let mut routes = vec![FileRoute::Scratch; seeder.files.len()];
        routes[usize::try_from(a).expect("index")] = FileRoute::Parts {
            part_bytes: 20 * 1024,
            skip: Vec::new(),
        };
        routes[usize::try_from(b).expect("index")] = FileRoute::Parts {
            part_bytes: 32 * 1024,
            skip: vec![2],
        };
        let work = unique_dir("window_work");
        let root = unique_dir("window_root");
        let session = session(&work).await;
        let all: BTreeSet<u32> = (0..parsed.geometry.total_pieces()).collect();
        let mut torrent = session
            .add(WindowAddSpec {
                torrent_bytes: seeder.torrent_bytes.clone(),
                trackers: Vec::new(),
                initial_peers: vec![seeder.addr],
                root: root.clone(),
                routes,
                window: all.iter().copied().collect(),
            })
            .await
            .expect("add window torrent");
        wait_pieces(&mut torrent, &all).await;

        let a_bytes = seeder.content_of("a.bin");
        let a_len = u64::try_from(a_bytes.len()).expect("length");
        for number in 1..=3u32 {
            let start = u64::from(number - 1) * 20 * 1024;
            let end = (start + 20 * 1024).min(a_len);
            let staged = std::fs::read(torrent.part_path(a, number)).expect("a part staged");
            assert_eq!(
                staged,
                slice(a_bytes, start, end),
                "{version:?}: a part {number}"
            );
        }
        let b_bytes = seeder.content_of("disc 2/sub/b.bin");
        for (number, start, end) in [(1u32, 0u64, 32 * 1024u64), (3, 64 * 1024, 70 * 1024)] {
            let staged = std::fs::read(torrent.part_path(b, number)).expect("b part staged");
            assert_eq!(
                staged,
                slice(b_bytes, start, end),
                "{version:?}: b part {number}"
            );
        }
        assert!(
            !torrent.part_path(b, 2).exists(),
            "{version:?}: 服务端已有的分片不落分片文件"
        );
        let z = seeder.index_of("z.txt");
        assert!(
            !root.join(z.to_string()).exists(),
            "{version:?}: 不上传的文件没有分片目录"
        );
        // 草稿只装不上传的字节：z 与 b 的第 2 片所在的 piece 才有。
        let scratch: BTreeSet<u32> = std::fs::read_dir(root.join("scratch"))
            .expect("scratch dir")
            .map(|entry| {
                entry
                    .expect("scratch entry")
                    .file_name()
                    .to_string_lossy()
                    .parse()
                    .expect("piece number")
            })
            .collect();
        let geometry = torrent.geometry();
        let z_file = geometry.file(z).expect("z in geometry");
        let mut expected: BTreeSet<u32> = geometry.pieces_of(z, 0, z_file.len).collect();
        expected.extend(geometry.pieces_of(b, 32 * 1024, 64 * 1024));
        assert_eq!(scratch, expected, "{version:?}");

        for piece in &all {
            torrent
                .forget_scratch(*piece)
                .await
                .expect("forget scratch");
        }
        assert_eq!(
            std::fs::read_dir(root.join("scratch"))
                .expect("scratch dir")
                .count(),
            0,
            "{version:?}"
        );
        torrent.release_part(a, 1).await.expect("release part");
        assert!(!torrent.part_path(a, 1).exists(), "{version:?}");
        torrent.abandon_file(b).await.expect("abandon file");
        assert!(!root.join(b.to_string()).exists(), "{version:?}");

        torrent.remove().await.expect("remove window torrent");
        assert!(!root.exists(), "{version:?}: 移除即删暂存目录");
        session.stop().await;
        remove_dir(&work);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_open_pieces_are_fetched_and_a_drained_window_can_reopen() {
    let tracker = Tracker::start().await;
    let seeder = Seeder::start(&pack(), &tracker, None).await;
    let parsed = parse_torrent(&seeder.torrent_bytes).expect("parsed torrent");
    let total = parsed.geometry.total_pieces();
    assert!(total >= 4, "种子至少要有 4 个 piece");
    let work = unique_dir("window_work");
    let root = unique_dir("window_root");
    let session = session(&work).await;
    let mut torrent = session
        .add(WindowAddSpec {
            torrent_bytes: seeder.torrent_bytes.clone(),
            trackers: vec![tracker.url.clone()],
            initial_peers: Vec::new(),
            root: root.clone(),
            routes: vec![FileRoute::Scratch; seeder.files.len()],
            window: vec![0],
        })
        .await
        .expect("add window torrent");
    wait_pieces(&mut torrent, &BTreeSet::from([0])).await;
    // 窗口外的 piece 不取：等一阵也没有别的校验通知，草稿里只有第 0 片。
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(torrent.try_completed(), None);
    let staged: Vec<String> = std::fs::read_dir(root.join("scratch"))
        .expect("scratch dir")
        .map(|entry| {
            entry
                .expect("scratch entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(staged, ["0"]);

    // 窗口取空之后（librqbit 视为「已完成」）再打开新的 piece：照样继续取。
    let rest: BTreeSet<u32> = (1..total).collect();
    let open: Vec<u32> = rest.iter().copied().collect();
    torrent.set_window(&open, &[]).await.expect("reopen window");
    wait_pieces(&mut torrent, &rest).await;
    assert_eq!(torrent.status().error, None);
    assert!(torrent.status().fetched_bytes >= u64::from(total - 1) * PIECE);

    torrent.remove().await.expect("remove window torrent");
    session.stop().await;
    remove_dir(&work);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn magnet_resolution_returns_the_same_torrent_without_staging_anything() {
    let tracker = Tracker::start().await;
    let seeder = Seeder::start(&pack(), &tracker, None).await;
    let parsed = parse_torrent(&seeder.torrent_bytes).expect("parsed torrent");
    let work = unique_dir("window_work");
    let session = session(&work).await;
    let magnet = format!(
        "magnet:?xt=urn:btih:{}&tr={}",
        parsed.info_hash,
        url::form_urlencoded::byte_serialize(tracker.url.as_bytes()).collect::<String>()
    );
    let resolved = timeout(STEP, session.resolve_magnet(&magnet))
        .await
        .expect("magnet resolved in time")
        .expect("magnet resolution");
    let again = parse_torrent(&resolved.torrent_bytes).expect("resolved torrent parses");
    assert_eq!(again.info_hash, parsed.info_hash);
    assert_eq!(again.info_bytes, parsed.info_bytes);
    assert_eq!(again.paths, parsed.paths);
    assert_eq!(resolved.trackers, vec![tracker.url.clone()]);
    session.stop().await;
    remove_dir(&work);
}
