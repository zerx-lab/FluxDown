//! 分轨任务（视频 + 音频，租约 `source.audioUrl`）的端到端场景：一次登记两个文件、依次取两轨并分片上传、
//! 一并 `complete`，以及续租时两轨各按自己的 `doneParts` / `done` 续取。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use fluxdown_offline_worker::worker::Exit;
use serde_json::{Value, json};

use super::fake_node::{FakeNode, wait_until};
use super::harness::{MIB, Tuning, sample_bytes, start_worker_tuned};
use super::{loopback, mib, wait_complete, wait_fail};

/// 与视频字节不同的确定性音频字节。
fn audio_bytes(len: usize) -> Vec<u8> {
    sample_bytes(len)
        .into_iter()
        .map(|byte| byte ^ 0x5A)
        .collect()
}

/// 一个分轨 fetch 租约（`files` 为空 = 首次租约）。
fn track_lease(task_id: &str, video: &str, audio: &str, files: Value) -> Value {
    json!({
        "taskId": task_id,
        "leaseEpoch": 1,
        "leaseSecs": 90,
        "mode": "fetch",
        "name": "file.bin",
        "source": {"kind": "http", "url": video, "audioUrl": audio},
        "files": files,
    })
}

/// 已登记文件在续租租约里的样子（1 MiB 分片）。
fn leased_file(idx: u32, path: &str, size: usize, done_parts: &[u32], done: bool) -> Value {
    json!({
        "idx": idx,
        "path": path,
        "size": size,
        "partBytes": MIB,
        "doneParts": done_parts,
        "done": done,
    })
}

/// 对象存储里某一轨（文件序号）收到的分片按片号拼起来。
fn track_bytes(node: &FakeNode, idx: u32) -> Vec<u8> {
    node.inner
        .puts
        .lock()
        .unwrap()
        .iter()
        .filter(|((owner, _), _)| *owner == idx)
        .flat_map(|(_, body)| body.iter().copied())
        .collect()
}

/// 带 `files` 的 `progress`（文件清单登记）。
fn registrations(node: &FakeNode) -> Vec<Value> {
    node.inner
        .progress
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.get("files").is_some())
        .cloned()
        .collect()
}

/// 经 `progress` 回报过的分片 `(文件序号, 片号)`。
fn reported_parts(node: &FakeNode) -> BTreeSet<(u64, u64)> {
    node.inner
        .progress
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| request["parts"].as_array())
        .flatten()
        .filter_map(|part| Some((part["idx"].as_u64()?, part["number"].as_u64()?)))
        .collect()
}

/// 来源站收到的某个路径上的请求数。
fn source_requests_to(node: &FakeNode, path: &str) -> usize {
    node.inner
        .source_log
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.path == path)
        .count()
}

/// 首次租约：探测两条来源后一次登记两个文件（idx 0 视频、idx 1 音频，`bytesTotal` 是两轨之和），
/// 依次取视频、音频并分片上传，`complete` 一并列出两个文件。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn track_pair_is_registered_once_then_fetched_and_uploaded_track_by_track() {
    let video = sample_bytes(mib(3) + 5);
    let audio = audio_bytes(mib(2) + 7);
    let node = FakeNode::start_with_audio(video.clone(), audio.clone()).await;
    node.queue_lease(track_lease(
        "task-tracks",
        &node.source_url_of("ranged.bin"),
        &node.source_url_of("audio.bin"),
        json!([]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;

    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        vec![(0, 1), (0, 2), (0, 3), (0, 4), (1, 1), (1, 2), (1, 3)]
    );
    assert!(track_bytes(&node, 0) == video, "视频轨逐字节一致");
    assert!(track_bytes(&node, 1) == audio, "音频轨逐字节一致");

    let registered = registrations(&node);
    assert_eq!(registered.len(), 1, "两个文件在同一次 progress 里登记");
    let files = registered[0]["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["idx"], 0);
    assert_eq!(files[0]["path"], "ranged.bin");
    assert_eq!(files[0]["size"], video.len());
    assert_eq!(files[0]["validator"], "etag:\"v1\"");
    assert_eq!(files[1]["idx"], 1);
    assert_eq!(files[1]["path"], "audio.bin");
    assert_eq!(files[1]["size"], audio.len());
    assert_eq!(files[1]["validator"], "etag:\"a1\"");
    assert_eq!(registered[0]["bytesTotal"], video.len() + audio.len());

    // 依次：视频的最后一个请求发生在音频的第一个分片请求（非探测）之前。
    let log = node.inner.source_log.lock().unwrap().clone();
    let last_video = log
        .iter()
        .rposition(|request| request.path == "ranged.bin")
        .unwrap();
    let first_audio_part = log
        .iter()
        .position(|request| {
            request.path == "audio.bin" && request.range.as_deref() != Some("bytes=0-")
        })
        .unwrap();
    assert!(first_audio_part > last_video, "先取视频再取音频");

    let expected: BTreeSet<(u64, u64)> = [(0, 1), (0, 2), (0, 3), (0, 4), (1, 1), (1, 2), (1, 3)]
        .into_iter()
        .collect();
    assert_eq!(reported_parts(&node), expected, "两轨的分片都登记了");
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(
        complete["files"],
        json!([
            {"idx": 0, "size": video.len()},
            {"idx": 1, "size": audio.len()},
        ])
    );
    assert!(node.inner.fails.lock().unwrap().is_empty());

    wait_until("ledger returned", 20, || worker.ledger.is_idle()).await;
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 视频、音频推导出同一个文件名：音频登记为 `<主名>.audio.<扩展名>`，两个文件不会互相覆盖。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn track_pair_with_the_same_derived_name_renames_the_audio() {
    let video = sample_bytes(mib(1) + 3);
    let audio = audio_bytes(mib(1) + 9);
    let node = FakeNode::start_with_audio(video.clone(), audio.clone()).await;
    node.queue_lease(track_lease(
        "task-same-name",
        &node.source_url(),
        &format!("{}/audio/file.bin", node.inner.base),
        json!([]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::default());

    wait_complete(&node).await;

    let registered = registrations(&node);
    assert_eq!(registered.len(), 1);
    assert_eq!(registered[0]["files"][0]["path"], "file.bin");
    assert_eq!(registered[0]["files"][1]["path"], "file.audio.bin");
    assert!(track_bytes(&node, 0) == video);
    assert!(track_bytes(&node, 1) == audio);
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 服务端在登记应答里对音频轨下 `skip`（内容匹配命中）：音频不取正文、不签分片、不上传、不进 `complete`，
/// 视频轨照常取完并上传，`complete` 只列视频。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skipped_audio_track_leaves_the_video_track_running() {
    let video = sample_bytes(mib(3) + 5);
    let audio = audio_bytes(mib(2) + 7);
    let node = FakeNode::start_with_audio(video.clone(), audio.clone()).await;
    *node.inner.directives.lock().unwrap() = json!({"files": [{"idx": 1, "action": "skip"}]});
    node.queue_lease(track_lease(
        "task-audio-skip",
        &node.source_url_of("ranged.bin"),
        &node.source_url_of("audio.bin"),
        json!([]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    wait_complete(&node).await;

    let registered = registrations(&node);
    assert_eq!(registered.len(), 1, "两条轨仍在同一次 progress 里登记");
    assert_eq!(registered[0]["files"].as_array().unwrap().len(), 2);
    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        vec![(0, 1), (0, 2), (0, 3), (0, 4)],
        "只有视频轨的分片被上传"
    );
    assert!(track_bytes(&node, 0) == video, "视频轨逐字节一致");
    for request in node.inner.sign_requests.lock().unwrap().iter() {
        assert_eq!(request["idx"], 0, "skip 的音频轨不签分片: {request}");
    }
    let audio_bodies = node
        .inner
        .source_log
        .lock()
        .unwrap()
        .iter()
        .filter(|request| {
            request.path == "audio.bin" && request.range.as_deref() != Some("bytes=0-")
        })
        .count();
    assert_eq!(audio_bodies, 0, "音频轨只有登记前的探测，不取正文");
    let reported: BTreeSet<(u64, u64)> = [(0, 1), (0, 2), (0, 3), (0, 4)].into_iter().collect();
    assert_eq!(reported_parts(&node), reported);
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(
        complete["files"],
        json!([{"idx": 0, "size": video.len()}]),
        "skip 的音频轨不进 complete"
    );
    assert!(node.inner.fails.lock().unwrap().is_empty());

    wait_until("ledger returned", 20, || worker.ledger.is_idle()).await;
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 续租：视频还差第 2 片、音频的分片服务端都已有：只补视频第 2 片，音频不碰来源，`complete` 仍列两个文件。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumed_track_pair_fetches_only_the_missing_parts_of_each_track() {
    let video = sample_bytes(mib(2));
    let audio = audio_bytes(mib(2));
    let node = FakeNode::start_with_audio(video.clone(), audio.clone()).await;
    node.queue_lease(track_lease(
        "task-tracks-resume",
        &node.source_url_of("ranged.bin"),
        &node.source_url_of("audio.bin"),
        json!([
            leased_file(0, "ranged.bin", video.len(), &[1], false),
            leased_file(1, "audio.bin", audio.len(), &[1, 2], false),
        ]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(4 * MIB));

    wait_complete(&node).await;

    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(puts.keys().copied().collect::<Vec<_>>(), vec![(0, 2)]);
    assert!(
        track_bytes(&node, 0) == video[mib(1)..],
        "只上传视频缺的那一片"
    );
    assert_eq!(source_requests_to(&node, "audio.bin"), 0, "音频无需碰来源");
    assert!(registrations(&node).is_empty(), "续租不重复登记");
    for request in node.inner.sign_requests.lock().unwrap().iter() {
        assert_eq!(request["idx"], 0, "{request}");
    }
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(
        complete["files"],
        json!([
            {"idx": 0, "size": video.len()},
            {"idx": 1, "size": audio.len()},
        ])
    );
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 续租：视频文件已在服务端落定（`done`）：不取、不上传、不进 `complete`；只取音频。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumed_track_pair_skips_a_settled_video_and_completes_only_the_audio() {
    let video = sample_bytes(mib(2));
    let audio = audio_bytes(mib(2));
    let node = FakeNode::start_with_audio(video.clone(), audio.clone()).await;
    node.queue_lease(track_lease(
        "task-tracks-video-done",
        &node.source_url_of("ranged.bin"),
        &node.source_url_of("audio.bin"),
        json!([
            leased_file(0, "ranged.bin", video.len(), &[1, 2], true),
            leased_file(1, "audio.bin", audio.len(), &[], false),
        ]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(4 * MIB));

    wait_complete(&node).await;

    let puts = node.inner.puts.lock().unwrap().clone();
    assert_eq!(
        puts.keys().copied().collect::<Vec<_>>(),
        vec![(1, 1), (1, 2)]
    );
    assert!(track_bytes(&node, 1) == audio);
    assert_eq!(source_requests_to(&node, "ranged.bin"), 0, "视频无需碰来源");
    let complete = node.inner.completes.lock().unwrap()[0].clone();
    assert_eq!(complete["files"], json!([{"idx": 1, "size": audio.len()}]));
    assert!(node.inner.fails.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 续租时音频来源的大小与已登记的不一致：不可重试的 `source_changed`，不上传任何分片。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumed_track_pair_with_a_resized_audio_fails_as_source_changed() {
    let video = sample_bytes(mib(2));
    let audio = audio_bytes(mib(2));
    let node = FakeNode::start_with_audio(video.clone(), audio).await;
    node.queue_lease(track_lease(
        "task-tracks-resize",
        &node.source_url_of("ranged.bin"),
        &node.source_url_of("audio.bin"),
        json!([
            leased_file(0, "ranged.bin", video.len(), &[1, 2], false),
            leased_file(1, "audio.bin", mib(3), &[1], false),
        ]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(4 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_changed", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 音频来源没有声明长度（无法一次登记两个文件）：不可重试的 `source_unsupported`，什么都不登记、不上传。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn track_pair_with_an_audio_of_unknown_length_is_unsupported() {
    let node = FakeNode::start(sample_bytes(mib(2))).await;
    node.queue_lease(track_lease(
        "task-tracks-chunked",
        &node.source_url_of("ranged.bin"),
        &node.source_url_of("chunked.bin"),
        json!([]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_unsupported", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(registrations(&node).is_empty());
    assert!(node.inner.puts.lock().unwrap().is_empty());
    assert_eq!(worker.stop().await, Exit::Shutdown);
}

/// 视频已经传完、取音频时来源失败：失败退出前把视频已上传的分片登记一次（下一个节点续租时不必重传），
/// 且不改变原来的失败（`source_unavailable`，来源 403）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failure_flushes_the_uploaded_parts_before_it_is_reported() {
    let source = sample_bytes(mib(2));
    let node = FakeNode::start(source.clone()).await;
    // `once.bin` 只有第一个请求（登记前的探测）有效，取音频时的第二次探测得到 403。
    node.queue_lease(track_lease(
        "task-flush",
        &node.source_url_of("ranged.bin"),
        &node.source_url_of("once.bin"),
        json!([]),
    ));
    let worker = start_worker_tuned(&node, loopback(), Tuning::small_window(8 * MIB));

    let fail = wait_fail(&node).await;
    assert_eq!(fail["code"], "source_unavailable", "{fail}");
    assert_eq!(fail["retryable"], false);
    assert!(track_bytes(&node, 0) == source, "视频整条传完了");
    let expected: BTreeSet<(u64, u64)> = [(0, 1), (0, 2)].into_iter().collect();
    assert_eq!(
        reported_parts(&node),
        expected,
        "失败前已把视频的分片登记给服务端"
    );
    assert!(node.inner.completes.lock().unwrap().is_empty());
    wait_until("ledger returned", 20, || worker.ledger.is_idle()).await;
    assert_eq!(worker.stop().await, Exit::Shutdown);
}
