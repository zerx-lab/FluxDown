//! 取源请求上下文的端到端场景：Cookie / UA / 自定义头 / POST 到达来源、跳转链内下发的 Cookie、
//! 一次性链接的首连接通道、可达探测。
//!
//! 同站 / 跨站重定向的凭据作用域靠主机名区分，而 worker 的 SOCKS 出口按系统 DNS 解析主机名（测试里没法把
//! 假域名指到回环），这部分在 `source_request` 的单元测试里用可注入解析的 client 覆盖。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::Ordering;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_offline_worker::worker::Exit;
use serde_json::{Value, json};

use super::fake_node::{FakeNode, SourceRequest, wait_until};
use super::harness::{MIB, Tuning, sample_bytes, start_worker, start_worker_tuned};
use super::{loopback, mib, sorted_ranges, uploaded, wait_complete};

/// 一个带请求上下文的 fetch 租约。
fn fetch_lease(task_id: &str, url: &str, request: &Value) -> Value {
    json!({
        "taskId": task_id,
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": url, "request": request},
        "files": [],
    })
}

/// 来源站收到的、某个路径上的全部请求（按到达顺序）。
fn requests_to(node: &FakeNode, path: &str) -> Vec<SourceRequest> {
    node.inner
        .source_log
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.path == path)
        .cloned()
        .collect()
}

/// 租约请求体宣告 `sourceRequest` 与 `trackPair` 能力，服务端据此才会把带请求上下文 / 分轨的任务租给本节点。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lease_request_declares_the_source_request_feature() {
    let node = FakeNode::start(sample_bytes(16)).await;
    let worker = start_worker(&node, loopback());

    wait_until("first lease request", 30, || {
        !node.inner.lease_requests.lock().unwrap().is_empty()
    })
    .await;
    let request = node.inner.lease_requests.lock().unwrap()[0].clone();
    assert_eq!(
        request["features"],
        json!(["sourceRequest", "trackPair", "contentMatch"]),
        "{request}"
    );
    assert!(request["free"].is_u64(), "{request}");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 租约里的 Cookie / User-Agent / Authorization / Referer / 自定义头从第一跳起（探测请求）到每个分片请求都原样到达来源；
/// `Accept-Encoding: identity` 保持。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_context_reaches_the_source_on_the_first_hop() {
    let source = sample_bytes(mib(3) + 5);
    let node = FakeNode::start(source.clone()).await;
    node.queue_lease(fetch_lease(
        "task-context",
        &node.source_url_of("echo.bin"),
        &json!({"headers": {
            "Cookie": "sid=1; theme=dark",
            "User-Agent": "Mozilla/5.0 FluxTest",
            "Authorization": "Bearer t0k",
            "X-Token": "abc",
            "Referer": "http://example.test/page",
        }}),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    let seen = requests_to(&node, "echo.bin");
    assert!(seen.len() >= 2, "探测之外还有分片请求: {}", seen.len());
    assert_eq!(
        seen[0].range.as_deref(),
        Some("bytes=0-"),
        "第一个请求是探测"
    );
    for request in &seen {
        assert_eq!(request.header("cookie"), Some("sid=1; theme=dark"));
        assert_eq!(request.header("user-agent"), Some("Mozilla/5.0 FluxTest"));
        assert_eq!(request.header("authorization"), Some("Bearer t0k"));
        assert_eq!(request.header("x-token"), Some("abc"));
        assert_eq!(request.header("referer"), Some("http://example.test/page"));
        assert_eq!(request.header("accept-encoding"), Some("identity"));
    }
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 302 里 `Set-Cookie` 下发的值与租约里的 Cookie 按名合并（新值优先）后带到下一跳；没有显式 `Referer` 时
/// 同站的下一跳以上一跳作 `Referer`。每个请求（探测与分片）都从租约里的原始地址重新走一遍跳转链。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_cookie_on_a_redirect_merges_into_the_next_hop() {
    let source = sample_bytes(mib(2) + 9);
    let node = FakeNode::start(source.clone()).await;
    node.queue_lease(fetch_lease(
        "task-gate",
        &node.source_url_of("gate.bin"),
        &json!({"headers": {"Cookie": "sid=1; ticket=stale"}}),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(uploaded(&node) == source);
    let gates = requests_to(&node, "gate.bin");
    let echoes = requests_to(&node, "echo.bin");
    assert!(!echoes.is_empty());
    assert_eq!(gates.len(), echoes.len(), "每个请求都先过 gate 再到 echo");
    for gate in &gates {
        assert_eq!(gate.header("cookie"), Some("sid=1; ticket=stale"));
        assert_eq!(gate.header("referer"), None);
    }
    for echo in &echoes {
        assert_eq!(echo.header("cookie"), Some("sid=1; ticket=new"));
        assert_eq!(
            echo.header("referer"),
            Some(node.source_url_of("gate.bin").as_str())
        );
        assert!(echo.range.is_some(), "分片头每一跳都带");
    }
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 表单 POST：请求体与 `Content-Type` 只提交一次，没有 `Range`，顺序读完整个应答并按片上传。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_source_is_submitted_once_and_read_sequentially() {
    let source = sample_bytes(mib(3) + 17);
    let node = FakeNode::start(source.clone()).await;
    node.queue_lease(fetch_lease(
        "task-post",
        &node.source_url_of("form.bin"),
        &json!({
            "method": "POST",
            "headers": {"Cookie": "sid=1"},
            "body": {
                "contentType": "application/x-www-form-urlencoded",
                "base64": STANDARD.encode("user=a&pass=b"),
            },
        }),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    assert_eq!(node.inner.puts.lock().unwrap().len(), 4);
    let seen = requests_to(&node, "form.bin");
    assert_eq!(seen.len(), 1, "请求体只提交一次: {seen:?}");
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].body, b"user=a&pass=b");
    assert_eq!(
        seen[0].header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(seen[0].header("cookie"), Some("sid=1"));
    assert_eq!(seen[0].range, None, "POST 不带 Range");
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 一次性链接：只有第一个请求有效，之后一律 403。探测响应作为首连接通道读完全部分片，
/// 并发请求被拒不算失败；上传的字节逐字节一致、每个分片各传一次、进度不超过总长。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_time_url_is_fully_fetched_through_the_first_connection_lane() {
    let source = sample_bytes(mib(5) + 123);
    let node = FakeNode::start(source.clone()).await;
    node.queue_fetch("task-once", &node.source_url_of("once.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        (1..=6).map(|number| (0, number)).collect::<Vec<_>>()
    );
    assert!(
        node.inner.once_requests.load(Ordering::SeqCst) >= 2,
        "并发分片请求确实试过并被拒了"
    );
    assert_eq!(
        requests_to(&node, "once.bin")[0].range.as_deref(),
        Some("bytes=0-")
    );
    let total = u64::try_from(source.len()).unwrap();
    for progress in node.inner.progress.lock().unwrap().iter() {
        let done = progress["bytesDone"].as_u64().unwrap();
        assert!(done <= total, "进度不能重复计数: {progress}");
    }
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 探测之后的请求都得不到数据的来源（`name` 是假来源站上的路径）：任务必须靠首连接通道完成，
/// 上传的字节逐字节一致、每个分片各传一次，且不报 `fail`。
async fn assert_completes_through_the_lane(name: &str, task_id: &str) {
    let source = sample_bytes(mib(5) + 123);
    let node = FakeNode::start(source.clone()).await;
    node.queue_fetch(task_id, &node.source_url_of(name));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        (1..=6).map(|number| (0, number)).collect::<Vec<_>>()
    );
    assert!(
        node.inner.once_requests.load(Ordering::SeqCst) >= 2,
        "并发分片请求确实试过并没有拿到数据"
    );
    assert_eq!(
        requests_to(&node, name)[0].range.as_deref(),
        Some("bytes=0-")
    );
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 一次性链接且带强 ETag：第二个请求起回 200 + 一页很短的「链接已失效」。带 `If-Range` 的并发请求因此被判成
/// 「来源内容已变」，但首连接通道还活着：这不是失败，通道读完全部分片。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_time_url_with_an_etag_answering_200_later_is_fetched_through_the_lane() {
    assert_completes_through_the_lane("once-etag.bin", "task-once-etag").await;
}

/// 一次性 / 限连接的链接，并发请求只得到 503：重试耗尽也不让任务失败，分片交给首连接通道。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exhausted_retries_on_a_parallel_request_leave_the_part_to_the_lane() {
    assert_completes_through_the_lane("once-busy.bin", "task-once-busy").await;
}

/// 普通支持 Range 的来源仍然并发分片：一个探测请求（`bytes=0-`），其余是互不重叠的分片请求，都带 `If-Range`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_range_source_still_fetches_parts_in_parallel() {
    let source = sample_bytes(mib(5) + 7);
    let node = FakeNode::start(source.clone()).await;
    node.queue_fetch("task-parallel", &node.source_url_of("ranged.bin"));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;
    assert!(
        uploaded(&node) == source,
        "上传的分片拼起来必须与来源逐字节一致"
    );
    let ranges = sorted_ranges(&node);
    assert_eq!(
        ranges.iter().filter(|range| *range == "bytes=0-").count(),
        1,
        "{ranges:?}"
    );
    assert!(ranges.len() >= 2, "至少有一个并发分片请求: {ranges:?}");
    let mut unique = ranges.clone();
    unique.dedup();
    assert_eq!(unique, ranges, "分片请求互不重复");
    for request in requests_to(&node, "ranged.bin").iter().skip(1) {
        assert_eq!(request.if_range.as_deref(), Some("\"v1\""), "{request:?}");
    }
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 可达探测：只 `HEAD` 源站根（没有路径 / 查询，更没有 Cookie / Authorization），任何 HTTP 应答（这里是 404）
/// 都算可达，上报 `rttMs`、不报 `mbps`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reach_probe_heads_the_origin_root_without_the_request_context() {
    let node = FakeNode::start(sample_bytes(1024)).await;
    node.queue_lease(json!({
        "taskId": "task-reach",
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "probe",
        "name": "",
        "probe": "reach",
        "source": {
            "kind": "http",
            "url": format!("{}/src/echo.bin?token=SECRET", node.inner.base),
            "request": {"headers": {"Cookie": "sid=1", "Authorization": "Bearer t0k"}},
        },
        "files": [],
    }));
    let worker = start_worker(&node, loopback());

    wait_until("probe result", 60, || {
        !node.inner.task_probe_results.lock().unwrap().is_empty()
    })
    .await;
    let seen = node.inner.source_log.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].path, "/");
    assert_eq!(seen[0].method, "HEAD");
    assert_eq!(seen[0].header("cookie"), None);
    assert_eq!(seen[0].header("authorization"), None);
    let result = node.inner.task_probe_results.lock().unwrap()[0].clone();
    assert_eq!(result["taskId"], "task-reach", "{result}");
    assert_eq!(result["ok"], true, "{result}");
    assert!(result["rttMs"].is_u64(), "{result}");
    assert!(result.get("mbps").is_none(), "{result}");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 吞吐探测（缺省 `probe`）不变：取一段 Range、上报 `mbps`、不报 `rttMs`；即使租约带了请求上下文也不发给来源。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throughput_probe_never_sends_the_request_context() {
    let node = FakeNode::start(sample_bytes(4096)).await;
    node.queue_lease(json!({
        "taskId": "task-speed",
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "probe",
        "name": "",
        "source": {
            "kind": "http",
            "url": node.source_url_of("echo.bin"),
            "request": {"headers": {"Cookie": "sid=1", "Authorization": "Bearer t0k"}},
        },
        "files": [],
    }));
    let worker = start_worker(&node, loopback());

    wait_until("probe result", 60, || {
        !node.inner.task_probe_results.lock().unwrap().is_empty()
    })
    .await;
    let seen = requests_to(&node, "echo.bin");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].range.is_some());
    assert_eq!(seen[0].header("cookie"), None);
    assert_eq!(seen[0].header("authorization"), None);
    let result = node.inner.task_probe_results.lock().unwrap()[0].clone();
    assert_eq!(result["ok"], true, "{result}");
    assert!(result["mbps"].is_f64(), "{result}");
    assert!(result.get("rttMs").is_none(), "{result}");
    assert_eq!(worker.stop().await, Exit::Shutdown);
}
