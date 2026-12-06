//! worker 与假节点 API 的端到端集成测试（唯一的集成测试二进制，按场景分模块）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod bt;
mod content_match;
mod fake_node;
mod harness;
mod source_failures;
mod source_request;
mod tracks;

use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::Signer as _;
use fluxdown_offline_worker::config::load_node_state;
use fluxdown_offline_worker::worker::Exit;
use ipnet::IpNet;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use fake_node::{
    Corruption, FakeNode, QUIRK_BAD_RANGE, QUIRK_ETAG_FLIPS, QUIRK_SHORT_PROBE_BAD_RANGE,
    QUIRK_SHORT_PROBE_ETAG_FLIPS, QUIRK_THROTTLE_ONCE, wait_until,
};
use harness::{MIB, Tuning, release_key, sample_bytes, start_worker, start_worker_tuned};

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
    assert_eq!(complete["files"], json!([{"idx": 0, "size": source.len()}]));
    // 探测请求（`Range: bytes=0-`）的响应开头直接用作第 1 片，不白白丢弃再取一遍：
    // 来源站只收到探测和第 2 片这两个请求。
    assert_eq!(
        sorted_ranges(&node),
        vec!["bytes=0-", "bytes=16777216-16781312"]
    );

    let progress = node.inner.progress.lock().unwrap().clone();
    let registrations: Vec<_> = progress
        .iter()
        .filter(|p| p.get("files").is_some())
        .collect();
    assert_eq!(registrations.len(), 1, "文件清单只登记一次");
    assert_eq!(registrations[0]["files"][0]["size"], source.len());
    assert!(
        registrations[0]["files"][0].get("validator").is_none(),
        "来源没有 ETag / Last-Modified 时登记不带 validator: {}",
        registrations[0]
    );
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
            {"idx": 0, "path": "file.bin", "size": 1024, "done": true, "doneParts": [1]},
            {"idx": 1, "path": "empty.bin", "size": 0, "done": true, "doneParts": [1]},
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
    assert_eq!(complete["files"], json!([]), "done 文件不进 complete");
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
    let tuning = Tuning {
        server_part_floor: Some(8 * MIB),
        ..Tuning::default()
    };
    let worker = start_worker_tuned(&node, loopback(), tuning);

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

/// 取源站收到的 Range 头（并发取片，到达顺序不定，排序后比较）。
fn sorted_ranges(node: &FakeNode) -> Vec<String> {
    let mut ranges: Vec<String> = node
        .inner
        .source_log
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| request.range.clone())
        .collect();
    ranges.sort();
    ranges
}

/// 对象存储里收到的全部分片按片号拼起来。
fn uploaded(node: &FakeNode) -> Vec<u8> {
    node.inner
        .puts
        .lock()
        .unwrap()
        .values()
        .flatten()
        .copied()
        .collect()
}

async fn wait_complete(node: &FakeNode) {
    wait_until("complete", 90, || {
        !node.inner.completes.lock().unwrap().is_empty()
    })
    .await;
}

async fn wait_fail(node: &FakeNode) -> Value {
    wait_until("fail", 90, || !node.inner.fails.lock().unwrap().is_empty()).await;
    node.inner.fails.lock().unwrap()[0].clone()
}

fn mib(count: u64) -> usize {
    usize::try_from(count * MIB).unwrap()
}

/// 文件（13 MiB）比账本（3 MiB）大得多：Range 模式按分片取、先预留再请求、传完即删，
/// 本地盘上的暂存占用峰值始终不超过账本容量，且每个分片请求都带 `If-Range` 校验器。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_larger_than_the_ledger_is_relayed_through_a_bounded_window() {
    let source = sample_bytes(mib(12) + 123);
    let node = FakeNode::start(source.clone()).await;
    node.inner.put_delay_ms.store(25, Ordering::SeqCst);
    node.queue_fetch("task-window", &node.source_url_of("ranged.bin"));
    let capacity = 3 * MIB;
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(capacity));
    let watch = worker.watch_staged();

    wait_complete(&node).await;
    let peak = watch.finish().await;

    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    assert_eq!(node.inner.puts.lock().unwrap().len(), 13);
    assert!(peak > 0, "采样器必须看到过暂存文件");
    assert!(
        peak <= capacity,
        "本地暂存占用峰值 {peak} 超过账本容量 {capacity}"
    );
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["files"], json!([{"idx": 0, "size": source.len()}]));
    assert!(node.inner.fails.lock().unwrap().is_empty());

    let log = node.inner.source_log.lock().unwrap().clone();
    assert_eq!(log[0].range.as_deref(), Some("bytes=0-"));
    assert_eq!(log[0].if_range, None, "探测请求还没有校验器");
    for request in &log[1..] {
        assert_eq!(request.if_range.as_deref(), Some("\"v1\""), "{request:?}");
        assert!(
            request
                .range
                .as_deref()
                .is_some_and(|range| range.starts_with("bytes=") && !range.ends_with('-')),
            "{request:?}"
        );
    }
    let tasks_dir = worker.tasks_dir();
    wait_until("task dir cleaned", 20, || {
        std::fs::read_dir(&tasks_dir).is_ok_and(|mut entries| entries.next().is_none())
    })
    .await;
    wait_until("ledger returned", 20, || worker.ledger.is_idle()).await;
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 不支持 Range（200 + Content-Length）：只开一条连接顺序读，下一片拿到账本预留之前不读 socket，
/// 本地占用同样不超过账本容量。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_without_range_support_is_read_sequentially_through_the_window() {
    let source = sample_bytes(mib(6) + 7);
    let node = FakeNode::start(source.clone()).await;
    node.inner.put_delay_ms.store(25, Ordering::SeqCst);
    node.queue_fetch("task-seq", &node.source_url_of("plain.bin"));
    let capacity = 3 * MIB;
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(capacity));
    let watch = worker.watch_staged();

    wait_complete(&node).await;
    let peak = watch.finish().await;

    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    assert_eq!(node.inner.puts.lock().unwrap().len(), 7);
    assert!(peak > 0 && peak <= capacity, "峰值 {peak}，账本 {capacity}");
    let log = node.inner.source_log.lock().unwrap().clone();
    assert_eq!(log.len(), 1, "顺序模式只有探测这一条连接: {log:?}");
    assert_eq!(log[0].path, "plain.bin");
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["files"], json!([{"idx": 0, "size": source.len()}]));
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 没有长度（chunked）的来源：先流式写本地缓冲、读完才知道大小，再登记并按片上传。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_without_length_is_buffered_then_registered_and_uploaded() {
    let source = sample_bytes(mib(3) + 17);
    let node = FakeNode::start(source.clone()).await;
    node.queue_fetch("task-chunked", &node.source_url_of("chunked.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;

    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    assert_eq!(node.inner.puts.lock().unwrap().len(), 4);
    let progress = node.inner.progress.lock().unwrap().clone();
    let registrations: Vec<_> = progress
        .iter()
        .filter(|p| p.get("files").is_some())
        .collect();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0]["files"][0]["size"], source.len());
    assert_eq!(registrations[0]["bytesTotal"], source.len());
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["files"], json!([{"idx": 0, "size": source.len()}]));
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 没有长度的来源比账本还大：本地缓冲放不下，不可重试的 `unknown_size_too_large`，且从未登记。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_without_length_larger_than_the_ledger_fails_without_registering() {
    let node = FakeNode::start(sample_bytes(mib(5))).await;
    node.queue_fetch("task-unknown-big", &node.source_url_of("chunked.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(3 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "unknown_size_too_large", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(
        fail["message"].as_str().unwrap().contains("已读取"),
        "消息要写出已读字节: {fail}"
    );
    let progress = node.inner.progress.lock().unwrap().clone();
    assert!(progress.iter().all(|p| p.get("files").is_none()));
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert!(node.inner.completes.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 取到一半来源的 ETag 变了（`If-Range` 不再匹配、来源回 200 全量），而首连接通道只覆盖第 1 片、救不了剩下的分片：
/// 不可重试的 `source_changed`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn etag_change_mid_transfer_fails_as_source_changed() {
    let node = FakeNode::start(sample_bytes(mib(3) + 5)).await;
    node.inner
        .quirk
        .store(QUIRK_SHORT_PROBE_ETAG_FLIPS, Ordering::SeqCst);
    node.queue_fetch("task-etag", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_changed", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(node.inner.completes.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 同样的 ETag 变化，但探测响应覆盖整个文件：通道手里的响应自成一体（全是第一次请求时的内容），
/// 并发请求的「已变」不让任务失败，通道读完全部分片，上传的字节与来源一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn etag_change_is_harmless_while_the_lane_covers_the_whole_file() {
    let source = sample_bytes(mib(3) + 5);
    let node = FakeNode::start(source.clone()).await;
    node.inner.quirk.store(QUIRK_ETAG_FLIPS, Ordering::SeqCst);
    node.queue_fetch("task-etag-lane", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 来源对分片请求回的 `Content-Range` 与请求对不上，但探测响应（首连接通道）覆盖整个文件：并发请求被当成
/// 「来源不允许多连接」，通道读完全部分片，任务照常完成，上传的字节与来源一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mismatched_content_range_is_refused_and_the_lane_finishes_the_file() {
    let source = sample_bytes(mib(3) + 5);
    let node = FakeNode::start(source.clone()).await;
    node.inner.quirk.store(QUIRK_BAD_RANGE, Ordering::SeqCst);
    node.queue_fetch("task-badrange", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 探测响应只覆盖第 1 片、之后的分片请求又都回对不上的 `Content-Range`：通道读完第 1 片就结束，剩下的分片走
/// 普通 Range 请求并失败——可重试的 `source_range_invalid`（换节点也许能好）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mismatched_content_range_after_the_lane_ends_fails_as_source_range_invalid() {
    let node = FakeNode::start(sample_bytes(mib(3) + 5)).await;
    node.inner
        .quirk
        .store(QUIRK_SHORT_PROBE_BAD_RANGE, Ordering::SeqCst);
    node.queue_fetch("task-badrange-short", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_range_invalid", "{fail}");
    assert_eq!(fail["retryable"], true);
    assert!(node.inner.completes.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 来源回 503（限流）：退避后重试同一个分片，任务照常完成。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throttled_part_request_is_retried() {
    let source = sample_bytes(mib(4));
    let node = FakeNode::start(source.clone()).await;
    node.inner
        .quirk
        .store(QUIRK_THROTTLE_ONCE, Ordering::SeqCst);
    node.queue_fetch("task-503", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    // 探测 + 第 2 / 3 / 4 片各一次 + 被限流的那次重试。
    assert_eq!(node.inner.ranged_requests.load(Ordering::SeqCst), 5);
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 本地暂存文件在接收后被破坏（模拟本地盘损坏）：上传流哈希与接收哈希对不上，该片作废、
/// 从来源重取并重传，最终上传的字节与来源一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupted_staged_part_is_refetched_and_reuploaded() {
    let source = sample_bytes(mib(3) + 5);
    let node = FakeNode::start(source.clone()).await;
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));
    *node.inner.corruption.lock().unwrap() = Some(Corruption {
        tasks_dir: worker.tasks_dir(),
        part: 2,
        times: Some(1),
    });
    node.queue_fetch("task-corrupt-once", &node.source_url_of("ranged.bin"));

    wait_complete(&node).await;
    assert!(uploaded(&node) == source, "坏数据不能进对象存储");
    let part_two = format!("bytes={}-{}", MIB, 2 * MIB - 1);
    assert_eq!(
        sorted_ranges(&node)
            .iter()
            .filter(|range| **range == part_two)
            .count(),
        2,
        "第 2 片从来源取了两遍"
    );
    let signed_part_two = node
        .inner
        .sign_requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["parts"] == json!([2]))
        .count();
    assert_eq!(signed_part_two, 2);
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 同一任务里本地数据累计第 2 次对不上：不再重取，可重试的 `local_corruption`（换节点）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_local_corruption_fails_as_local_corruption() {
    let node = FakeNode::start(sample_bytes(mib(3) + 5)).await;
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));
    *node.inner.corruption.lock().unwrap() = Some(Corruption {
        tasks_dir: worker.tasks_dir(),
        part: 2,
        times: None,
    });
    node.queue_fetch("task-corrupt-always", &node.source_url_of("ranged.bin"));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "local_corruption", "{fail}");
    assert_eq!(fail["retryable"], true);
    assert!(
        !node.inner.puts.lock().unwrap().contains_key(&(0, 2)),
        "坏数据不能进对象存储"
    );
    assert!(node.inner.completes.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 续租：租约里 `doneParts` 的分片完全不取、不签名、不上传，`complete` 照常带上整个文件的 `{idx, size}`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumed_lease_fetches_and_uploads_only_the_missing_parts() {
    let source = sample_bytes(mib(4));
    let node = FakeNode::start(source.clone()).await;
    node.queue_lease(json!({
        "taskId": "task-resume",
        "leaseEpoch": 3,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url_of("ranged.bin")},
        "files": [{
            "idx": 0,
            "path": "file.bin",
            "size": source.len(),
            "partBytes": MIB,
            "doneParts": [1, 2],
        }],
    }));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(4 * MIB));

    wait_complete(&node).await;
    assert_eq!(
        sorted_ranges(&node),
        vec!["bytes=0-", "bytes=2097152-3145727", "bytes=3145728-4194303"],
        "第 1、2 片不再请求"
    );
    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        vec![(0, 3), (0, 4)]
    );
    let joined: Vec<u8> = puts.values().flatten().copied().collect();
    assert!(joined == source[2 * mib(1)..], "只上传缺的两片");
    for request in node.inner.sign_requests.lock().unwrap().iter() {
        let numbers = request["parts"].as_array().unwrap();
        assert!(
            numbers.iter().all(|number| number == 3 || number == 4),
            "{request}"
        );
    }
    let progress = node.inner.progress.lock().unwrap().clone();
    assert!(
        progress.iter().all(|p| p.get("files").is_none()),
        "续租不重复登记文件清单"
    );
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["files"], json!([{"idx": 0, "size": source.len()}]));
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 租约里每个分片都已在服务端落定、文件本身还没标 `done`（上一个节点在收尾前掉线）：
/// 不碰来源、不签名，直接 `complete`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lease_with_every_part_done_completes_without_touching_the_source() {
    let size = 16 * mib(1) + 4097;
    let node = FakeNode::start(sample_bytes(1024)).await;
    node.queue_lease(json!({
        "taskId": "task-all-parts",
        "leaseEpoch": 5,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url_of("ranged.bin")},
        "files": [{
            "idx": 0,
            "path": "file.bin",
            "size": size,
            "partBytes": 8 * MIB,
            "doneParts": [1, 2, 3],
        }],
    }));
    let tuning = Tuning {
        server_part_floor: Some(8 * MIB),
        ..Tuning::default()
    };
    let worker = start_worker_tuned(&node, loopback(), tuning);

    wait_complete(&node).await;
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["files"], json!([{"idx": 0, "size": size}]));
    assert!(node.inner.source_log.lock().unwrap().is_empty());
    assert!(node.inner.sign_requests.lock().unwrap().is_empty());
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 续租时来源的大小与已登记的不一致：不可重试的 `source_changed`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumed_lease_with_a_different_source_size_fails_as_source_changed() {
    let node = FakeNode::start(sample_bytes(mib(3))).await;
    node.queue_lease(json!({
        "taskId": "task-resize",
        "leaseEpoch": 2,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url_of("ranged.bin")},
        "files": [{
            "idx": 0,
            "path": "file.bin",
            "size": 4 * MIB,
            "partBytes": MIB,
            "doneParts": [1],
        }],
    }));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_changed", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 单个分片就比账本总量大（租约给了 8 MiB 分片、账本只有 4 MiB）：不可重试的 `exceeds_node_disk`，
/// 不登记也不取。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn part_larger_than_the_ledger_fails_as_exceeds_node_disk() {
    let node = FakeNode::start(sample_bytes(mib(10))).await;
    node.queue_lease(json!({
        "taskId": "task-too-big",
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url_of("ranged.bin")},
        "files": [{
            "idx": 0,
            "path": "file.bin",
            "size": 10 * MIB,
            "partBytes": 8 * MIB,
            "doneParts": [],
        }],
    }));
    let tuning = Tuning {
        server_part_floor: Some(8 * MIB),
        ..Tuning::small_window(4 * MIB)
    };
    let worker = start_worker_tuned(&node, loopback(), tuning);

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "exceeds_node_disk", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 一个续租任务的租约（真服务端形状：`partBytes` 由服务端补，`validator` 是登记时记下的）。
fn resume_lease(
    task_id: &str,
    node: &FakeNode,
    size: u64,
    done_parts: &[u32],
    validator: Option<&str>,
) -> Value {
    let mut file = json!({
        "idx": 0,
        "path": "file.bin",
        "size": size,
        "doneParts": done_parts,
    });
    if let Some(validator) = validator {
        file["validator"] = json!(validator);
    }
    json!({
        "taskId": task_id,
        "leaseEpoch": 2,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url_of("ranged.bin")},
        "files": [file],
    })
}

/// 任务目录已被清空（任务收拾完毕）。
fn tasks_dir_is_empty(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

/// 首次登记带来源校验值（强 ETag 原样、`etag:` 前缀）；服务端只记第一次。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registration_carries_the_source_validator() {
    let source = sample_bytes(mib(3) + 5);
    let node = FakeNode::start(source).await;
    node.queue_fetch("task-validator-report", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    let progress = node.inner.progress.lock().unwrap().clone();
    let registrations: Vec<_> = progress
        .iter()
        .filter(|p| p.get("files").is_some())
        .collect();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0]["files"][0]["validator"], "etag:\"v1\"",
        "{}",
        registrations[0]
    );
    let rows = node.inner.files.lock().unwrap().clone();
    let row = &rows[&("task-validator-report".to_owned(), 0)];
    assert_eq!(row.validator.as_deref(), Some("etag:\"v1\""));
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 续租时租约里的 validator 与探测算出的不一致（同样大小、内容已变）：不可重试的 `source_changed`，
/// 来源只收到探测请求；validator 一致的续租照常只补缺的分片。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_with_a_changed_source_validator_fails_as_source_changed() {
    let source = sample_bytes(mib(3));
    let node = FakeNode::start(source.clone()).await;
    node.queue_lease(resume_lease(
        "task-validator-bad",
        &node,
        source.len() as u64,
        &[1],
        Some("etag:\"v0\""),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_changed", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert_eq!(sorted_ranges(&node), vec!["bytes=0-"], "只有探测请求");
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert!(node.inner.completes.lock().unwrap().is_empty());

    node.queue_lease(resume_lease(
        "task-validator-ok",
        &node,
        source.len() as u64,
        &[1],
        Some("etag:\"v1\""),
    ));
    wait_complete(&node).await;
    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        vec![(0, 2), (0, 3)],
        "validator 一致：只补缺的分片"
    );
    assert_eq!(node.inner.fails.lock().unwrap().len(), 1);
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 传输中租约被收回（409 `lease_lost`）：放弃任务、不报 `fail`、不 `complete`，任务目录删净、账本预留全部归还，
/// worker 本身继续运行。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lease_lost_mid_transfer_abandons_the_task_and_returns_the_ledger() {
    let node = FakeNode::start(sample_bytes(mib(12) + 123)).await;
    node.inner.put_delay_ms.store(150, Ordering::SeqCst);
    node.queue_fetch("task-lost", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(3 * MIB));

    wait_until("first part signed", 60, || {
        !node.inner.sign_requests.lock().unwrap().is_empty()
    })
    .await;
    node.inner.revoke_lease.store(true, Ordering::SeqCst);
    let tasks_dir = worker.tasks_dir();
    wait_until("task cleaned up", 60, || {
        tasks_dir_is_empty(&tasks_dir) && worker.ledger.is_idle()
    })
    .await;

    assert!(node.inner.puts.lock().unwrap().len() < 13, "传到一半就该停");
    assert!(
        node.inner.fails.lock().unwrap().is_empty(),
        "租约丢了不再报 fail"
    );
    assert!(node.inner.completes.lock().unwrap().is_empty());
    assert!(!worker.handle.is_finished());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 服务端经 `progress` 通知任务已取消（`canceled: true`）：同样收拾干净（目录、账本），不报 `fail`、不 `complete`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn canceled_progress_response_stops_the_task_and_returns_the_ledger() {
    let node = FakeNode::start(sample_bytes(mib(30) + 1)).await;
    node.inner.put_delay_ms.store(400, Ordering::SeqCst);
    node.queue_fetch("task-canceled", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(3 * MIB));

    wait_until("first part signed", 60, || {
        !node.inner.sign_requests.lock().unwrap().is_empty()
    })
    .await;
    node.inner.cancel_task.store(true, Ordering::SeqCst);
    let tasks_dir = worker.tasks_dir();
    wait_until("task cleaned up", 60, || {
        tasks_dir_is_empty(&tasks_dir) && worker.ledger.is_idle()
    })
    .await;

    assert!(node.inner.puts.lock().unwrap().len() < 31, "取消后不再传完");
    assert!(node.inner.fails.lock().unwrap().is_empty(), "取消不是失败");
    assert!(node.inner.completes.lock().unwrap().is_empty());
    assert!(!worker.handle.is_finished());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}
