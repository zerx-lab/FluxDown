//! 在进程内启动真实的 worker（真引擎、真 SOCKS 出口、真签名），指向假节点。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use fluxdown_offline_worker::config::{StateDirs, WorkerConfig};
use fluxdown_offline_worker::content_match::HOLD_BUDGET;
use fluxdown_offline_worker::ledger::DiskLedger;
use fluxdown_offline_worker::parts::MIN_PART_BYTES;
use fluxdown_offline_worker::worker::{self, Exit, WorkerError, WorkerOptions};
use ipnet::IpNet;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::fake_node::{FakeNode, JOIN_TOKEN};

/// 发布签名私钥（测试用）：固定种子。
pub fn release_key() -> SigningKey {
    SigningKey::from_bytes(&[9u8; 32])
}

/// 平台控制流量（节点 API、预签名 PUT、升级包下载、元数据）都在回环上，所以 `allowPlatform` 放行回环；
/// 用户来源**不**受它影响。
pub fn profile_json(base: &str) -> Value {
    json!({
        "metadataBase": base,
        "instanceIdPath": "/meta/instance-id",
        "denyExtra": [],
        "allowPlatform": ["127.0.0.0/8"],
    })
}

pub struct Running {
    pub dir: TempDir,
    pub exe: PathBuf,
    pub shutdown: CancellationToken,
    pub handle: JoinHandle<Result<Exit, WorkerError>>,
    /// worker 用的节点磁盘账本（与 worker 共享同一份账）：任务结束后断言预留都已归还。
    pub ledger: DiskLedger,
}

impl Running {
    pub fn tasks_dir(&self) -> PathBuf {
        self.dir.path().join("state").join("tasks")
    }

    pub async fn stop(self) -> Exit {
        self.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(60), self.handle)
            .await
            .expect("worker 没有在 60s 内停下")
            .expect("worker 任务 panic")
            .expect("worker 返回错误")
    }

    /// 开始采样任务目录里全部文件的总大小（本地盘上的暂存占用）并记录峰值。
    pub fn watch_staged(&self) -> StagedWatch {
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(AtomicU64::new(0));
        let dir = self.tasks_dir();
        let handle = tokio::spawn({
            let (stop, peak) = (Arc::clone(&stop), Arc::clone(&peak));
            async move {
                while !stop.load(Ordering::SeqCst) {
                    peak.fetch_max(dir_bytes(&dir), Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        });
        StagedWatch { stop, peak, handle }
    }
}

/// 暂存占用采样器（见 [`Running::watch_staged`]）。
pub struct StagedWatch {
    stop: Arc<AtomicBool>,
    peak: Arc<AtomicU64>,
    handle: JoinHandle<()>,
}

impl StagedWatch {
    /// 停止采样，返回观察到的峰值字节数。
    pub async fn finish(self) -> u64 {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.await.unwrap();
        self.peak.load(Ordering::SeqCst)
    }
}

/// 目录下全部文件的总大小；采样与任务的清理并发进行，中途消失的文件 / 目录按 0 计。
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => dir_bytes(&entry.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

pub const MIB: u64 = 1024 * 1024;

/// 测试可调的节点参数：账本容量与分片大小下限（生产里一个取自磁盘可用空间、一个恒为 16 MiB）。
#[derive(Clone, Copy)]
pub struct Tuning {
    pub ledger_capacity: u64,
    pub min_part_bytes: u64,
    /// 假服务端按它算分片大小；`None` = 与 worker 的下限相同（生产里两边恒为 16 MiB）。
    pub server_part_floor: Option<u64>,
    /// 一个任务等服务端内容匹配指令的总时长上限（生产恒为 45 s）。
    pub hold_budget: Duration,
}

impl Default for Tuning {
    /// 与生产的分片公式一致（16 MiB 下限），账本大到不构成约束。
    fn default() -> Self {
        Self {
            ledger_capacity: 512 * MIB,
            min_part_bytes: MIN_PART_BYTES,
            server_part_floor: None,
            hold_budget: HOLD_BUDGET,
        }
    }
}

impl Tuning {
    /// 小窗口：1 MiB 起的分片 + 给定容量的账本，用小文件演练「文件比账本大」。
    pub fn small_window(ledger_capacity: u64) -> Self {
        Self {
            ledger_capacity,
            min_part_bytes: MIB,
            server_part_floor: None,
            hold_budget: HOLD_BUDGET,
        }
    }
}

/// `source_allow` 为空 = 与生产一致（用户来源不放行任何被拒绝的网段）。
pub fn start_worker(node: &FakeNode, source_allow: Vec<IpNet>) -> Running {
    start_worker_tuned(node, source_allow, Tuning::default())
}

pub fn start_worker_tuned(node: &FakeNode, source_allow: Vec<IpNet>, tuning: Tuning) -> Running {
    let dir = TempDir::new().unwrap();
    let exe = dir.path().join("fluxdown-offline-worker");
    std::fs::write(&exe, b"old binary").unwrap();
    let config: WorkerConfig = serde_json::from_value(json!({
        "apiHosts": [node.inner.base],
        "joinToken": JOIN_TOKEN,
        "profile": profile_json(&node.inner.base),
        "workerVersion": "0.0.1",
        "releasePubkey": STANDARD.encode(release_key().verifying_key().to_bytes()),
        "slots": 2,
    }))
    .unwrap();
    let shutdown = CancellationToken::new();
    let mut options = WorkerOptions::new(
        config,
        StateDirs::new(dir.path().join("state")),
        exe.clone(),
        shutdown.clone(),
    );
    options.source_allow = source_allow;
    options.lease_poll = Duration::from_millis(100);
    let ledger = DiskLedger::new(tuning.ledger_capacity);
    options.ledger = Some(ledger.clone());
    options.min_part_bytes = tuning.min_part_bytes;
    options.hold_budget = tuning.hold_budget;
    options.bt_public_swarm = false;
    node.inner.part_floor.store(
        tuning.server_part_floor.unwrap_or(tuning.min_part_bytes),
        Ordering::SeqCst,
    );
    let handle = tokio::spawn(worker::run(options));
    Running {
        dir,
        exe,
        shutdown,
        handle,
        ledger,
    }
}

/// 确定性的伪随机字节。
pub fn sample_bytes(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_u32;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state.to_be_bytes()[0]
        })
        .collect()
}
