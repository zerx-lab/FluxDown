//! 来源失败的分类：来源在节点所在网络不可达 -> 可重试的 `source_unreachable` + `net` 类别；被 SSRF 策略拦下 ->
//! 不可重试的 `source_blocked`（不带 `net`）；HLS / DASH 分段清单 -> 不可重试的 `source_unsupported`。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use fluxdown_offline_worker::worker::Exit;
use serde_json::{Value, json};

use super::fake_node::FakeNode;
use super::harness::{Tuning, sample_bytes, start_worker, start_worker_tuned};
use super::{loopback, mib, wait_fail};

/// 一个已经没有监听者的回环端口上的地址：连接立刻被拒绝（出口回 SOCKS `0x05`）。
fn refused_url(name: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}/{name}")
}

fn lease(task_id: &str, url: &str, audio: Option<&str>) -> Value {
    let mut source = json!({"kind": "http", "url": url});
    if let Some(audio) = audio {
        source["audioUrl"] = json!(audio);
    }
    json!({
        "taskId": task_id,
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": source,
        "files": [],
    })
}

fn registered_anything(node: &FakeNode) -> bool {
    node.inner
        .progress
        .lock()
        .unwrap()
        .iter()
        .any(|request| request.get("files").is_some())
}

/// 探测的全部尝试都是传输层失败（出口回「连接被拒绝」）：`source_unreachable`，可重试，带 `net = refused`，
/// 失败说明写明原因；没有登记、没有上传。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_source_fails_as_unreachable_with_its_net_class() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.queue_lease(lease("task-refused", &refused_url("x.bin"), None));
    let worker = start_worker_tuned(&node, loopback(), Tuning::default());

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_unreachable", "{fail}");
    assert_eq!(fail["retryable"], true, "{fail}");
    assert_eq!(fail["net"], "refused", "{fail}");
    let message = fail["message"].as_str().unwrap();
    assert!(message.contains("连接被拒绝"), "{message}");
    assert!(
        !message.contains("127.0.0.1"),
        "失败说明不带来源地址（可能含令牌）: {message}"
    );
    assert!(!registered_anything(&node));
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 分轨任务的音频来源连不上（视频正常）：同样是 `source_unreachable`；两个文件一起登记，所以什么都没登记。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_audio_fails_the_track_pair_before_anything_is_registered() {
    let node = FakeNode::start(sample_bytes(mib(1))).await;
    node.queue_lease(lease(
        "task-audio-refused",
        &node.source_url_of("ranged.bin"),
        Some(&refused_url("a.bin")),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::default());

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_unreachable", "{fail}");
    assert_eq!(fail["retryable"], true);
    assert_eq!(fail["net"], "refused");
    assert!(!registered_anything(&node));
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 被 SSRF 策略拦下（来源在回环 / 私网）仍是不可重试的 `source_blocked`，不带 `net`，分轨任务同样。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ssrf_blocked_source_stays_source_blocked_without_a_net_class() {
    let node = FakeNode::start(sample_bytes(1024)).await;
    node.queue_lease(lease("task-blocked", &node.source_url(), None));
    let worker = start_worker(&node, Vec::new());

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_blocked", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(fail.get("net").is_none(), "{fail}");
    assert_eq!(worker.stop().await, Exit::Shutdown);

    let node = FakeNode::start(sample_bytes(1024)).await;
    node.queue_lease(lease(
        "task-blocked-pair",
        &node.source_url(),
        Some(&node.source_url_of("audio.bin")),
    ));
    let worker = start_worker(&node, Vec::new());
    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_blocked", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(fail.get("net").is_none(), "{fail}");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 来源地址以 `.m3u8` 结尾：提交前就能识别，不联网探测，不可重试的 `source_unsupported`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manifest_url_is_rejected_without_touching_the_source() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.queue_lease(lease(
        "task-hls-url",
        &node.source_url_of("Live.M3U8?token=1"),
        None,
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::default());

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_unsupported", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(fail.get("net").is_none(), "{fail}");
    assert!(node.inner.source_log.lock().unwrap().is_empty());
    assert!(!registered_anything(&node));
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 音频地址是 DASH 清单（`.mpd`）：同样早拒，视频来源也不会被碰。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manifest_audio_url_is_rejected_without_touching_any_source() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.queue_lease(lease(
        "task-dash-audio",
        &node.source_url_of("ranged.bin"),
        Some(&node.source_url_of("stream.mpd")),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::default());

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_unsupported", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(node.inner.source_log.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 地址没有清单后缀、应答 `Content-Type` 是 HLS 清单：探测时识别，不可重试的 `source_unsupported`，
/// 不会把清单文本当文件上传。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manifest_content_type_is_rejected_at_the_probe() {
    let node = FakeNode::start(sample_bytes(16)).await;
    node.queue_lease(lease(
        "task-hls-type",
        &node.source_url_of("manifest.bin"),
        None,
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::default());

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_unsupported", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(
        !node.inner.source_log.lock().unwrap().is_empty(),
        "探测过一次"
    );
    assert!(!registered_anything(&node));
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}
