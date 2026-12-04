//! worker 与假节点 API 的端到端集成测试（唯一的集成测试二进制，按场景分模块）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fake_node;
mod harness;

use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::Signer as _;
use fluxdown_offline_worker::config::load_node_state;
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
    let first_part = progress
        .iter()
        .filter_map(|p| p["parts"].as_array())
        .flatten()
        .find(|part| part["number"] == 1)
        .unwrap();
    assert!(
        first_part["elapsedMs"].is_u64(),
        "分片回报带 PUT 实际耗时: {first_part}"
    );
    assert!(
        first_part.get("failures").is_none(),
        "没有失败重试时不带 failures: {first_part}"
    );

    // 节点路由挂在 `/api/v1` 下：处理函数看到的是被剥掉前缀的路径，验签用的是完整原始路径。
    let seen = node.inner.seen_paths.lock().unwrap().clone();
    assert!(!seen.is_empty());
    for (stripped, original) in &seen {
        assert!(stripped.starts_with("/offline-node/"), "{stripped}");
        assert_eq!(original, &format!("/api/v1{stripped}"));
    }
    let heartbeat = node.inner.heartbeat_bodies.lock().unwrap()[0].clone();
    assert_eq!(
        heartbeat["binarySha256"],
        hex::encode(Sha256::digest(b"old binary")),
        "心跳带正在运行的二进制 sha256"
    );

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

/// 节点时钟与服务端相差超过窗口：401 `node_clock_skew` 带 `Date` 头，worker 校时后重发，不停靠。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clock_skew_is_resynced_from_the_date_header_and_retried() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.inner.clock_offset.store(3600, Ordering::SeqCst);
    let worker = start_worker(&node, loopback());

    wait_until("heartbeat and lease accepted", 30, || {
        node.inner.heartbeats.load(Ordering::SeqCst) >= 1
            && node.inner.lease_calls.load(Ordering::SeqCst) >= 1
    })
    .await;
    let rejected = node.inner.skew_rejections.load(Ordering::SeqCst);
    assert!(rejected >= 1, "第一次请求应被判时钟偏差");
    assert_eq!(
        node.inner.bad_signatures.load(Ordering::SeqCst),
        0,
        "时钟偏差不算验签失败"
    );
    let calls = node.inner.lease_calls.load(Ordering::SeqCst);
    wait_until("more leases", 30, || {
        node.inner.lease_calls.load(Ordering::SeqCst) >= calls + 3
    })
    .await;
    assert_eq!(
        node.inner.skew_rejections.load(Ordering::SeqCst),
        rejected,
        "校时之后不再被判偏差"
    );
    assert!(!worker.handle.is_finished(), "偏差不能让 worker 停靠");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 租约里 `done` 的文件服务端已落定：全部 done 时不建引擎任务、不签名、不上传，直接收尾。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fully_done_lease_completes_without_downloading_or_uploading() {
    let node = FakeNode::start(sample_bytes(1024)).await;
    node.queue_lease(json!({
        "taskId": "task-done",
        "leaseEpoch": 4,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url()},
        "files": [
            {"idx": 0, "path": "file.bin", "size": 1024, "done": true, "doneParts": []},
            {"idx": 1, "path": "empty.bin", "size": 0, "done": true, "doneParts": []},
        ],
    }));
    let worker = start_worker(&node, loopback());

    wait_until("complete", 30, || {
        !node.inner.completes.lock().unwrap().is_empty()
    })
    .await;
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["taskId"], "task-done");
    assert_eq!(complete["leaseEpoch"], 4);
    assert_eq!(complete["files"], json!([]), "done 文件不再带摘要");
    assert_eq!(node.inner.source_gets.load(Ordering::SeqCst), 0);
    assert!(node.inner.sign_requests.lock().unwrap().is_empty());
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 租约按文件下发的 `partBytes` 决定分片切法（8 MiB：16 MiB + 4097 字节切成 3 片）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lease_part_bytes_decides_the_part_split() {
    let source = sample_bytes(16 * 1024 * 1024 + 4097);
    let node = FakeNode::start(source.clone()).await;
    node.queue_lease(json!({
        "taskId": "task-parts",
        "leaseEpoch": 2,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url()},
        "files": [{
            "idx": 0,
            "path": "file.bin",
            "size": source.len(),
            "partBytes": 8 * 1024 * 1024,
            "doneParts": [],
        }],
    }));
    let worker = start_worker(&node, loopback());

    wait_until("complete", 90, || {
        !node.inner.completes.lock().unwrap().is_empty()
    })
    .await;
    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        vec![(0, 1), (0, 2), (0, 3)]
    );
    assert_eq!(puts[&(0, 1)].len(), 8 * 1024 * 1024);
    assert_eq!(puts[&(0, 3)].len(), 4097);
    let joined: Vec<u8> = puts.values().flatten().copied().collect();
    assert!(joined == source, "上传的分片拼起来必须与来源逐字节一致");
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// `complete` 被服务端以确定性的 4xx 拒绝：不重试，报告不可重试的失败（不换节点整份重下）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deterministic_complete_rejection_fails_without_retrying() {
    let node = FakeNode::start(sample_bytes(1_000_000)).await;
    node.inner.complete_status.store(400, Ordering::SeqCst);
    node.queue_fetch("task-400", &node.source_url());
    let worker = start_worker(&node, loopback());

    wait_until("fail", 90, || !node.inner.fails.lock().unwrap().is_empty()).await;
    let fail = node.inner.fails.lock().unwrap()[0].clone();
    assert_eq!(fail["code"], "node_api_rejected", "{fail}");
    assert_eq!(fail["retryable"], false);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(node.inner.completes.lock().unwrap().len(), 1, "4xx 不重试");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 心跳带回新的 `apiHosts`：整体替换并写回 `node.json`；心跳里带上正在运行的二进制 sha256。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_api_hosts_replace_the_persisted_host_list() {
    let node = FakeNode::start(sample_bytes(16)).await;
    let spare = "http://127.0.0.1:9".to_owned();
    node.set_heartbeat_reply(json!({
        "state": "ready",
        "apiHosts": [node.inner.base, spare],
    }));
    let worker = start_worker(&node, loopback());

    let node_path = worker.dir.path().join("state").join("node.json");
    wait_until("apiHosts persisted", 30, || {
        load_node_state(&node_path)
            .ok()
            .flatten()
            .is_some_and(|state| state.api_hosts == vec![node.inner.base.clone(), spare.clone()])
    })
    .await;
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 升级包的 sha256 与正在运行的二进制相同（登记版本号与二进制内版本号不一致时服务端会反复下发）：
/// 不下载、不重装、不退出。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrade_offer_matching_the_running_binary_is_ignored() {
    let node = FakeNode::start(sample_bytes(16)).await;
    offer(&node, b"old binary", b"old binary");
    let worker = start_worker(&node, loopback());

    wait_until("two heartbeats", 30, || {
        node.inner.heartbeats.load(Ordering::SeqCst) >= 2
    })
    .await;
    assert_eq!(node.inner.binary_gets.load(Ordering::SeqCst), 0);
    assert!(!worker.handle.is_finished());
    assert_eq!(std::fs::read(&worker.exe).unwrap(), b"old binary");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 服务端经心跳下发的域名探测：Range GET、记录状态码，成批回报 `domain-probe-result`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn domain_probes_are_run_and_reported() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.set_heartbeat_reply(json!({
        "state": "ready",
        "domainProbes": [
            {"domainId": "good", "url": node.probe_url("ok"), "expectBytes": 4096},
            {"domainId": "gone", "url": node.probe_url("missing"), "expectBytes": 4096},
        ],
    }));
    let worker = start_worker(&node, loopback());

    wait_until("probe report", 30, || {
        !node.inner.probe_results.lock().unwrap().is_empty()
    })
    .await;
    let report = node.inner.probe_results.lock().unwrap()[0].clone();
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["domainId"], "good");
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[0]["statusCode"], 206);
    assert!(results[0]["ttfbMs"].is_u64());
    assert!(results[0]["mbps"].is_f64());
    assert_eq!(results[1]["domainId"], "gone");
    assert_eq!(results[1]["ok"], false);
    assert_eq!(results[1]["statusCode"], 404);
    assert_eq!(node.inner.bad_signatures.load(Ordering::SeqCst), 0);
    assert_eq!(worker.stop().await, Exit::Shutdown);
}
