//! 在进程内启动真实的 worker（真引擎、真 SOCKS 出口、真签名），指向假节点。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use fluxdown_offline_worker::config::{StateDirs, WorkerConfig};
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
}

/// `source_allow` 为空 = 与生产一致（用户来源不放行任何被拒绝的网段）。
pub fn start_worker(node: &FakeNode, source_allow: Vec<IpNet>) -> Running {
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
    let handle = tokio::spawn(worker::run(options));
    Running {
        dir,
        exe,
        shutdown,
        handle,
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
