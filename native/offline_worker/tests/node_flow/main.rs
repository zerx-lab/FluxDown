//! worker 与假节点 API 的端到端集成测试（唯一的集成测试二进制，按场景分模块）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fake_node;
mod harness;

use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::Signer as _;
use fluxdown_offline_worker::worker::Exit;
use ipnet::IpNet;
use serde_json::json;
use sha2::{Digest, Sha256};

use fake_node::{FakeNode, wait_until};
use harness::{release_key, sample_bytes, start_worker};

fn loopback() -> Vec<IpNet> {
    vec!["127.0.0.0/8".parse().unwrap()]
}

/// join -> lease -> parts/sign -> PUT -> progress -> complete：16 MiB + 4097 字节的来源切成两个分片。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_task_flows_from_join_to_complete() {
    let source = sample_bytes(16 * 1024 * 1024 + 4097);
    let node = FakeNode::start(source.clone()).await;
    node.queue_fetch("task-1", &node.source_url());
    let worker = start_worker(&node, loopback());

    wait_until("complete", 90, || {
        !node.inner.completes.lock().unwrap().is_empty()
    })
    .await;

    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        vec![(0, 1), (0, 2)]
    );
    let joined: Vec<u8> = puts.values().flatten().copied().collect();
    assert!(joined == source, "上传的分片拼起来必须与来源逐字节一致");
    assert_eq!(puts[&(0, 1)].len(), 16 * 1024 * 1024);

    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["taskId"], "task-1");
    assert_eq!(complete["leaseEpoch"], 1);
    assert_eq!(
        complete["files"],
        json!([{"idx": 0, "sha256": hex::encode(Sha256::digest(&source)), "size": source.len()}])
    );

    let progress = node.inner.progress.lock().unwrap().clone();
    let registrations: Vec<_> = progress
        .iter()
        .filter(|p| p.get("files").is_some())
        .collect();
    assert_eq!(registrations.len(), 1, "文件清单只登记一次");
    assert_eq!(registrations[0]["files"][0]["size"], source.len());
    let reported: Vec<u64> = progress
        .iter()
        .filter_map(|p| p["parts"].as_array())
        .flatten()
        .filter_map(|part| part["number"].as_u64())
        .collect();
    assert!(
        reported.contains(&1) && reported.contains(&2),
        "两个分片的 ETag 都要回报: {reported:?}"
    );
    let etag = progress
        .iter()
        .filter_map(|p| p["parts"].as_array())
        .flatten()
        .find(|part| part["number"] == 2)
        .map(|part| part["etag"].clone())
        .unwrap();
    assert_eq!(etag, "\"etag-0-2\"", "ETag 原样回报");

    assert_eq!(node.inner.joins.load(Ordering::SeqCst), 1);
    assert!(node.inner.heartbeats.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        node.inner.bad_signatures.load(Ordering::SeqCst),
        0,
        "全部节点请求验签通过"
    );
    assert!(node.inner.fails.lock().unwrap().is_empty());

    let tasks_dir = worker.tasks_dir();
    wait_until("task dir cleaned", 20, || {
        std::fs::read_dir(&tasks_dir).is_ok_and(|mut entries| entries.next().is_none())
    })
    .await;
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 用户来源是回环地址、且没有测试放行：连接期校验拦下，`allowPlatform` 对它无效，且不重试。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_source_on_loopback_is_blocked_even_though_platform_traffic_is_allowed() {
    let node = FakeNode::start(sample_bytes(1024)).await;
    node.queue_fetch("task-ssrf", &node.source_url());
    let worker = start_worker(&node, Vec::new());

    wait_until("fail", 90, || !node.inner.fails.lock().unwrap().is_empty()).await;

    let fail = node.inner.fails.lock().unwrap()[0].clone();
    assert_eq!(fail["code"], "source_blocked", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert!(node.inner.completes.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// `terminate`：停止领任务、停止心跳，进程不退出（退出只会被 systemd 拉起再被拒一次），直到收到停止信号。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminate_directive_parks_the_worker() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.set_heartbeat_reply(json!({"state": "terminate"}));
    node.queue_fetch("never", &node.source_url());
    let worker = start_worker(&node, loopback());

    wait_until("first heartbeat", 30, || {
        node.inner.heartbeats.load(Ordering::SeqCst) >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        node.inner.heartbeats.load(Ordering::SeqCst),
        1,
        "terminate 之后不再心跳"
    );
    assert_eq!(
        node.inner.lease_calls.load(Ordering::SeqCst),
        0,
        "terminate 之前不得 lease"
    );
    assert!(!worker.handle.is_finished());
    assert_eq!(worker.stop().await, Exit::Parked);
}

/// join 被拒（401）：不重试、不心跳，停着等停止信号。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_join_parks_without_heartbeats() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.inner.join_status.store(401, Ordering::SeqCst);
    let worker = start_worker(&node, loopback());

    wait_until("join attempt", 30, || {
        node.inner.joins.load(Ordering::SeqCst) >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(node.inner.joins.load(Ordering::SeqCst), 1);
    assert_eq!(node.inner.heartbeats.load(Ordering::SeqCst), 0);
    assert_eq!(worker.stop().await, Exit::Parked);
}

fn offer(node: &FakeNode, bytes: &[u8], sign_with: &[u8]) {
    *node.inner.binary.lock().unwrap() = bytes.to_vec();
    node.set_heartbeat_reply(json!({
        "state": "ready",
        "upgrade": {
            "version": "9.9.9",
            "url": format!("{}/bin/worker", node.inner.base),
            "sha256": hex::encode(Sha256::digest(bytes)),
            "signature": STANDARD.encode(release_key().sign(sign_with).to_bytes()),
        }
    }));
}

/// 签名正确的升级包：原子替换自身并以 `Upgraded` 退出，交给 systemd 重启。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signed_upgrade_replaces_the_binary_and_exits() {
    let node = FakeNode::start(sample_bytes(16)).await;
    let new_binary = b"#!/bin/sh\nnew worker\n";
    offer(&node, new_binary, new_binary);
    let worker = start_worker(&node, loopback());

    let outcome = tokio::time::timeout(Duration::from_secs(60), worker.handle)
        .await
        .expect("升级后 worker 应当退出")
        .unwrap()
        .unwrap();
    assert_eq!(outcome, Exit::Upgraded);
    assert_eq!(std::fs::read(&worker.exe).unwrap(), new_binary);
}

/// 签名与内容不符：保持当前版本继续工作，不替换文件。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn badly_signed_upgrade_is_refused() {
    let node = FakeNode::start(sample_bytes(16)).await;
    offer(&node, b"evil binary", b"something else");
    let worker = start_worker(&node, loopback());

    wait_until("binary download", 30, || {
        node.inner.binary_gets.load(Ordering::SeqCst) >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!worker.handle.is_finished());
    assert_eq!(std::fs::read(&worker.exe).unwrap(), b"old binary");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}
