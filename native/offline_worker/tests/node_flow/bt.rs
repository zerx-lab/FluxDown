//! BT 来源（种子 / 磁力）的有界窗口中转端到端：真实做种端（一台完整引擎做本机做种）+ 假节点上的本地 tracker
//! + 真 worker（共享窗口会话、经本机 SOCKS 出口连 tracker 与对端）。
//!
//! worker 与做种端都不加入公共 swarm（无 DHT、无公共 tracker），对端只来自假节点的 tracker。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::bt_local_seed::{
    LocalSeedOptions, TorrentBuildOptions, TorrentFormat, build_torrent, plan_local_seed,
};
use fluxdown_engine::bt_window::parse_torrent;
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
use fluxdown_offline_worker::worker::Exit;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::fake_node::{FakeNode, wait_until};
use super::harness::{MIB, Running, Tuning, sample_bytes, start_worker_tuned};
use super::loopback;

const PIECE_LEN: u32 = 256 * 1024;

/// 种子内容（种子名 `pack`）：嵌套目录、带空格的目录名；文件大小都不是分片 / piece 的整数倍。
fn pack() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a.bin", sample_bytes(2 * MIB as usize + 100)),
        ("disc 2/sub/b.bin", sample_bytes(MIB as usize + 300 * 1024)),
        ("z.txt", sample_bytes(5000)),
    ]
}

/// 做种端：一台完整引擎，把磁盘上已有的内容登记为本机做种。
struct Seeder {
    /// 驱动引擎的后台任务，收到 `stop` 后关停引擎并结束。
    engine: JoinHandle<()>,
    stop: oneshot::Sender<()>,
    _dir: TempDir,
    torrent: Vec<u8>,
    /// 非 padding 文件：（种子内下标，种子内相对路径（不含种子名），内容）。
    files: Vec<(u32, String, Vec<u8>)>,
}

impl Seeder {
    /// `private`：私有种子（BEP 27）。librqbit 不为私有种子提供 `ut_metadata`，磁力来源必须用公开种子。
    async fn start(node: &FakeNode, version: TorrentFormat, private: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let content = dir.path().join("pack");
        let inputs = pack();
        for (rel, bytes) in &inputs {
            let path = content.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
        }
        let torrent = build_torrent(
            &content,
            &TorrentBuildOptions {
                trackers: vec![node.tracker_url()],
                version,
                private,
                piece_length: Some(PIECE_LEN),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let parsed = parse_torrent(&torrent).unwrap();
        let files = parsed
            .paths
            .iter()
            .zip(parsed.geometry.files())
            .enumerate()
            .filter(|(_, (_, file))| !file.padding)
            .map(|(idx, (rel, _))| {
                let (_, bytes) = inputs.iter().find(|(input, _)| input == rel).unwrap();
                (u32::try_from(idx).unwrap(), rel.clone(), bytes.clone())
            })
            .collect();
        let mut engine = start_engine(&dir.path().join("engine"), &node.tracker_url()).await;
        let plan = plan_local_seed(&content, torrent.clone()).unwrap();
        engine
            .manager
            .create_local_seed(
                plan,
                "main".to_owned(),
                LocalSeedOptions {
                    unlimited: true,
                    skip_check: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let (stop, stopped) = oneshot::channel();
        let seeder = Self {
            engine: tokio::spawn(run_engine(engine, stopped)),
            stop,
            _dir: dir,
            torrent,
            files,
        };
        wait_until("seeder announced to the tracker", 30, || {
            !node.inner.bt_peers.lock().unwrap().is_empty()
        })
        .await;
        seeder
    }

    fn index_of(&self, rel: &str) -> u32 {
        self.files
            .iter()
            .find(|(_, path, _)| path == rel)
            .unwrap()
            .0
    }

    /// 登记时应有的文件清单：（下标，`pack/` + 种子内路径，大小），按下标升序、不含 padding。
    fn expected_registration(&self) -> Vec<(u64, String, u64)> {
        self.files
            .iter()
            .map(|(idx, rel, bytes)| (u64::from(*idx), format!("pack/{rel}"), bytes.len() as u64))
            .collect()
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.engine.await.unwrap();
    }
}

/// 像真实宿主一样驱动引擎，直到收到停止信号，然后关停它。
async fn run_engine(mut engine: Engine, mut stopped: oneshot::Receiver<()>) {
    loop {
        tokio::select! {
            wake = engine.next() => {
                engine.handle(wake).await;
            }
            _ = &mut stopped => break,
        }
    }
    engine.manager.shutdown().await;
}

/// 引擎只开 TCP 监听：不碰 DHT / 端口映射 / 局域网发现 / uTP，追加 tracker 只有测试 tracker（否则公开种子会去连
/// 内置的公共 tracker）。
async fn start_engine(work: &Path, tracker: &str) -> Engine {
    std::fs::create_dir_all(work).unwrap();
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let port_start = port.min(u16::MAX - 15);
    Engine::new(
        EngineConfig {
            max_concurrent: 2,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: work.to_string_lossy().into_owned(),
            app_data_dir: work.to_string_lossy().into_owned(),
            bt_config: BtConfig {
                enabled: true,
                enable_dht: false,
                enable_upnp: false,
                enable_utp: false,
                enable_lsd: false,
                custom_trackers: tracker.to_owned(),
                port_start,
                port_end: port_start + 15,
                ..Default::default()
            },
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
            data_dir_override: Some(work.to_path_buf()),
            database_url: None,
        },
        Arc::new(NoopSink),
        Arc::new(NoopSelection),
    )
    .await
    .unwrap()
}

async fn wait_complete(node: &FakeNode) {
    wait_until("complete", 120, || {
        let fails = node.inner.fails.lock().unwrap();
        assert!(fails.is_empty(), "任务失败: {fails:?}");
        !node.inner.completes.lock().unwrap().is_empty()
    })
    .await;
}

/// 首次带 `files` 的 `progress`（文件清单登记）。
fn registration(node: &FakeNode) -> Value {
    let progress = node.inner.progress.lock().unwrap();
    let registrations: Vec<&Value> = progress
        .iter()
        .filter(|request| request.get("files").is_some())
        .collect();
    assert_eq!(registrations.len(), 1, "文件清单只登记一次");
    registrations[0].clone()
}

fn registered_files(registration: &Value) -> Vec<(u64, String, u64)> {
    registration["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["idx"].as_u64().unwrap(),
                file["path"].as_str().unwrap().to_owned(),
                file["size"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// 一个文件上传的全部分片按分片号拼起来。
fn uploaded(node: &FakeNode, idx: u32) -> Vec<u8> {
    node.inner
        .puts
        .lock()
        .unwrap()
        .range((idx, 0)..=(idx, u32::MAX))
        .flat_map(|(_, bytes)| bytes.iter().copied())
        .collect()
}

fn completed_files(node: &FakeNode) -> Vec<(u64, u64)> {
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    complete["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["idx"].as_u64().unwrap(),
                file["size"].as_u64().unwrap(),
            )
        })
        .collect()
}

async fn finish(worker: Running, seeder: Seeder) {
    let tasks_dir = worker.tasks_dir();
    wait_until("task dir cleaned", 20, || {
        std::fs::read_dir(&tasks_dir).is_ok_and(|mut entries| entries.next().is_none())
    })
    .await;
    wait_until("ledger returned", 20, || worker.ledger.is_idle()).await;
    assert_eq!(worker.stop().await, Exit::Shutdown);
    seeder.stop().await;
}

/// 混合种子（文件之间有 BEP 47 padding）+ 嵌套目录，账本（2 MiB）比种子（约 3.3 MiB）小：padding 不登记、
/// 嵌套目录原样登记在种子名之下；分片凑齐即传、传完即删，暂存占用峰值不超过账本；上传内容与源文件逐字节一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn torrent_with_nested_dirs_and_padding_is_relayed_through_a_bounded_window() {
    let node = FakeNode::start(Vec::new()).await;
    let seeder = Seeder::start(&node, TorrentFormat::Hybrid, true).await;
    let parsed = parse_torrent(&seeder.torrent).unwrap();
    assert!(
        parsed.geometry.files().iter().any(|file| file.padding),
        "混合种子必须带 padding 文件"
    );
    node.queue_bt(
        "bt-window",
        json!({"kind": "torrent", "torrentBase64": STANDARD.encode(&seeder.torrent)}),
    );
    let capacity = 2 * MIB;
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(capacity));
    let watch = worker.watch_staged();

    wait_complete(&node).await;
    let peak = watch.finish().await;

    let registration = registration(&node);
    assert_eq!(
        registered_files(&registration),
        seeder.expected_registration()
    );
    assert_eq!(registration["private"], true);
    assert!(
        registration.get("torrentInfo").is_none(),
        "种子来源不附 info 字典: {registration}"
    );
    for (idx, rel, bytes) in &seeder.files {
        assert!(
            uploaded(&node, *idx) == *bytes,
            "{rel} 上传内容与源文件不一致"
        );
    }
    assert_eq!(
        completed_files(&node),
        seeder
            .files
            .iter()
            .map(|(idx, _, bytes)| (u64::from(*idx), bytes.len() as u64))
            .collect::<Vec<_>>()
    );
    assert!(peak > 0, "采样器必须看到过暂存文件");
    assert!(
        peak <= capacity,
        "本地暂存占用峰值 {peak} 超过账本容量 {capacity}"
    );
    finish(worker, seeder).await;
}

/// 磁力来源：元数据经 tracker 找到的做种端解析（不落盘），登记附 info 字典（供跨来源秒传匹配），之后照常取完。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn magnet_source_registers_the_info_dict_and_completes() {
    let node = FakeNode::start(Vec::new()).await;
    let seeder = Seeder::start(&node, TorrentFormat::V1, false).await;
    let parsed = parse_torrent(&seeder.torrent).unwrap();
    let magnet = format!(
        "magnet:?xt=urn:btih:{}&dn=pack&tr={}",
        parsed.info_hash,
        url::form_urlencoded::byte_serialize(node.tracker_url().as_bytes()).collect::<String>()
    );
    node.queue_bt("bt-magnet", json!({"kind": "magnet", "url": magnet}));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;

    let registration = registration(&node);
    assert_eq!(
        registered_files(&registration),
        seeder.expected_registration()
    );
    let info = STANDARD
        .decode(registration["torrentInfo"].as_str().unwrap())
        .unwrap();
    assert_eq!(info, parsed.info_bytes, "附的是种子 info 字典的原始字节");
    for (idx, rel, bytes) in &seeder.files {
        assert!(
            uploaded(&node, *idx) == *bytes,
            "{rel} 上传内容与源文件不一致"
        );
    }
    assert_eq!(completed_files(&node).len(), seeder.files.len());
    finish(worker, seeder).await;
}

/// 建任务时就部分命中：租约 `partialFiles` 只列出服务端已匹配落定的文件。节点照常登记完整清单，命中的文件
/// 不签名、不上传、不进 `complete`，其余文件照常取完。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_lease_registers_everything_and_skips_the_matched_file() {
    let node = FakeNode::start(Vec::new()).await;
    let seeder = Seeder::start(&node, TorrentFormat::V1, true).await;
    let matched = seeder.index_of("disc 2/sub/b.bin");
    let matched_size = seeder
        .files
        .iter()
        .find(|(idx, _, _)| *idx == matched)
        .unwrap()
        .2
        .len();
    node.queue_lease(json!({
        "taskId": "bt-partial",
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "pack",
        "source": {"kind": "torrent", "torrentBase64": STANDARD.encode(&seeder.torrent)},
        "files": [{
            "idx": matched,
            "path": "pack/disc 2/sub/b.bin",
            "size": matched_size,
            "done": true,
            "matched": true,
        }],
        "partialFiles": true,
    }));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;

    let registration = registration(&node);
    assert_eq!(
        registered_files(&registration),
        seeder.expected_registration()
    );
    assert!(
        node.inner
            .sign_requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request["idx"] != matched),
        "命中的文件不签名"
    );
    assert!(uploaded(&node, matched).is_empty(), "命中的文件不上传");
    let expected: Vec<(u64, u64)> = seeder
        .files
        .iter()
        .filter(|(idx, _, _)| *idx != matched)
        .map(|(idx, _, bytes)| (u64::from(*idx), bytes.len() as u64))
        .collect();
    assert_eq!(completed_files(&node), expected);
    for (idx, rel, bytes) in seeder.files.iter().filter(|(idx, _, _)| *idx != matched) {
        assert!(
            uploaded(&node, *idx) == *bytes,
            "{rel} 上传内容与源文件不一致"
        );
    }
    finish(worker, seeder).await;
}
