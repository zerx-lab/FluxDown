//! 内容匹配（跨来源秒传）的端到端场景：登记带证据、服务端 `hold` / `sample` / `skip` 指令、
//! 被 `skip` 的文件不取不传不进 `complete`。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::fake_node::FakeNode;
use super::harness::{Tuning, sample_bytes, start_worker, start_worker_tuned};
use super::{loopback, wait_complete};

/// 带 `files` 的 `progress`（文件清单登记）。
fn registration(node: &FakeNode) -> Value {
    node.inner
        .progress
        .lock()
        .unwrap()
        .iter()
        .find(|request| request.get("files").is_some())
        .cloned()
        .unwrap()
}

/// 带 `samples` 的 `progress`。
fn sample_reports(node: &FakeNode) -> Vec<Value> {
    node.inner
        .progress
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| request.get("samples").cloned())
        .collect()
}

fn hex_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn complete_files(node: &FakeNode) -> Value {
    node.inner.completes.lock().unwrap()[0]["files"].clone()
}

fn assert_no_fail(node: &FakeNode) {
    let fails = node.inner.fails.lock().unwrap().clone();
    assert!(fails.is_empty(), "{fails:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn registration_carries_range_evidence_for_a_ranged_source() {
    let source = sample_bytes(1024 * 1024 + 17);
    let node = FakeNode::start(source).await;
    node.queue_fetch("task-1", &node.source_url());
    let worker = start_worker(&node, loopback());
    wait_complete(&node).await;

    let registration = registration(&node);
    assert_eq!(
        registration["files"][0]["evidence"],
        json!({"ranges": true}),
        "{registration}"
    );
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skip_on_the_registration_reply_stops_the_file_before_any_body_is_fetched() {
    let source = sample_bytes(1024 * 1024 + 17);
    let node = FakeNode::start(source).await;
    // 服务端内容匹配命中：登记应答就带 `skip`，文件已在服务端落定。
    *node.inner.directives.lock().unwrap() = json!({"files": [{"idx": 0, "action": "skip"}]});
    node.queue_fetch("task-1", &node.source_url());
    let worker = start_worker(&node, loopback());

    wait_complete(&node).await;
    assert!(
        node.inner.puts.lock().unwrap().is_empty(),
        "skip 的文件不上传"
    );
    assert!(node.inner.sign_requests.lock().unwrap().is_empty());
    assert_eq!(complete_files(&node), json!([]), "skip 的文件不进 complete");
    assert_no_fail(&node);
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn digest_header_then_sample_then_skip_neither_uploads_nor_completes_the_file() {
    let source = sample_bytes(1024 * 1024 + 17);
    let node = FakeNode::start(source.clone()).await;
    // 登记 -> 服务端要取样 -> 取样回报之后命中：skip。
    node.inner.directive_script.lock().unwrap().extend([
        json!({"files": [{"idx": 0, "action": "sample",
            "challenge": {"nonce": "n1", "ranges": [[0, 16], [1000, 32]]}}], "pollMs": 200}),
        json!({"files": [{"idx": 0, "action": "skip"}]}),
    ]);
    node.queue_fetch("task-1", &format!("{}/src/digest.bin", node.inner.base));
    let worker = start_worker(&node, loopback());

    wait_complete(&node).await;
    let registration = registration(&node);
    assert_eq!(
        registration["files"][0]["evidence"],
        json!({
            "ranges": true,
            "digests": [{"alg": "sha-256", "value": hex_sha256(&source)}],
        }),
        "{registration}"
    );
    // 取样挑战的每个区间都读了来源，回报带逐区间的 sha256。
    assert_eq!(
        sample_reports(&node),
        vec![json!([{
            "idx": 0,
            "nonce": "n1",
            "ok": true,
            "sha256": [hex_sha256(&source[0..16]), hex_sha256(&source[1000..1032])],
        }])]
    );
    let sample_requests: Vec<_> = node
        .inner
        .source_log
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.range.as_deref() == Some("bytes=0-15"))
        .cloned()
        .collect();
    assert_eq!(sample_requests.len(), 1);
    assert_eq!(
        sample_requests[0].if_range.as_deref(),
        Some("\"d1\""),
        "有强 ETag 时取样带 If-Range"
    );
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert!(node.inner.sign_requests.lock().unwrap().is_empty());
    assert_eq!(complete_files(&node), json!([]));
    assert_no_fail(&node);
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hold_that_outlasts_the_budget_lets_the_file_through() {
    let source = sample_bytes(1024 * 1024 + 17);
    let node = FakeNode::start(source.clone()).await;
    *node.inner.directives.lock().unwrap() =
        json!({"files": [{"idx": 0, "action": "hold"}], "pollMs": 200});
    node.queue_fetch("task-1", &node.source_url());
    let tuning = Tuning {
        hold_budget: Duration::from_millis(600),
        ..Tuning::default()
    };
    let worker = start_worker_tuned(&node, loopback(), tuning);

    wait_complete(&node).await;
    assert_eq!(
        complete_files(&node),
        json!([{"idx": 0, "size": source.len()}])
    );
    let uploaded: Vec<u8> = node
        .inner
        .puts
        .lock()
        .unwrap()
        .values()
        .flatten()
        .copied()
        .collect();
    assert!(uploaded == source, "预算用尽后照常取、照常上传");
    assert_no_fail(&node);
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sample_answered_with_200_instead_of_206_reports_ok_false_and_the_file_proceeds() {
    let source = sample_bytes(1024 * 1024 + 17);
    let node = FakeNode::start(source.clone()).await;
    // 取样不被来源认可，服务端按未命中处理：下一个应答放行（不列出 = go）。
    node.inner.directive_script.lock().unwrap().extend([
        json!({"files": [{"idx": 0, "action": "sample",
            "challenge": {"nonce": "n9", "ranges": [[0, 16]]}}], "pollMs": 200}),
        json!({}),
    ]);
    node.queue_fetch(
        "task-1",
        &format!("{}/src/digest-no206.bin", node.inner.base),
    );
    let worker = start_worker(&node, loopback());

    wait_complete(&node).await;
    assert_eq!(
        sample_reports(&node),
        vec![json!([{"idx": 0, "nonce": "n9", "ok": false, "sha256": []}])]
    );
    assert_eq!(
        complete_files(&node),
        json!([{"idx": 0, "size": source.len()}])
    );
    assert_no_fail(&node);
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_server_settles_while_signing_is_dropped_without_failing_the_task() {
    let source = sample_bytes(1024 * 1024 + 17);
    let node = FakeNode::start(source).await;
    // 另一个任务先落定了同内容：签分片时服务端回 409 `file_done`。
    node.inner.done_on_sign.lock().unwrap().insert(0);
    node.queue_fetch("task-1", &node.source_url());
    let worker = start_worker(&node, loopback());

    wait_complete(&node).await;
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(
        complete_files(&node),
        json!([]),
        "file_done 的文件不进 complete"
    );
    assert_no_fail(&node);
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_file_settled_by_a_match_is_not_fetched() {
    let source = sample_bytes(1024 * 1024 + 17);
    let node = FakeNode::start(source.clone()).await;
    // 内容匹配落定的文件没有分片：`done` 且不带 `doneParts`。
    node.queue_lease(json!({
        "taskId": "task-1",
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": node.source_url()},
        "files": [{"idx": 0, "path": "file.bin", "size": source.len(), "done": true, "matched": true}],
    }));
    let worker = start_worker(&node, loopback());

    wait_complete(&node).await;
    assert_eq!(complete_files(&node), json!([]));
    assert_eq!(
        node.inner
            .source_gets
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "已落定的文件不再取来源"
    );
    assert_no_fail(&node);
    worker.stop().await;
}
