use fluxdown_protocol::daemon::{SelectionKind, SelectionOutcome, SelectionRequestDto};
use fluxdown_protocol::task_activity::{HlsFragmentProgress, TaskSegmentDto};
use serde_json::json;

use super::*;

const TASK: &str = "private-task";
const NOW: i64 = 100_000;

fn snapshot(status: i32) -> AgentSnapshot {
    let mut snapshot = AgentSnapshot {
        daemon_connected: true,
        ..AgentSnapshot::default()
    };
    snapshot.daemon.tasks.push(
        serde_json::from_value(json!({
            "taskId": TASK, "url": "https://private-host/path?token=private-token",
            "fileName": "private-file", "saveDir": "/private-path", "createdAt": "1",
            "status": status, "downloadedBytes": 0, "totalBytes": -1,
            "queueId": "private-queue", "autoRoute": "private-route",
            "proxyUrl": "http://private-proxy", "errorMessage": "private-error"
        }))
        .expect("task fixture"),
    );
    snapshot
}

fn report(snapshot: &AgentSnapshot) -> Vec<Finding> {
    collect(snapshot, Some(TASK), Some(NOW))
}

fn has(items: &[Finding], code: &str) -> bool {
    items.iter().any(|item| item.code == code)
}

#[test]
fn new_volume_stays_unknown_until_the_host_has_matching_free_space() {
    let mut s = snapshot(1);
    s.daemon.runtime_stats.save_dir = "/old".into();
    s.daemon.runtime_stats.disk_free_bytes = Some(100 * 1024 * 1024);
    assert!(has(&report(&s), "diskUnknown"));
    s.daemon.runtime_stats.save_dir = "/private-path".into();
    s.daemon.runtime_stats.disk_free_bytes = None;
    for task in [None, Some(TASK)] {
        let findings = collect(&s, task, Some(NOW));
        assert!(has(&findings, "diskUnknown"));
        assert!(!has(&findings, "diskFree"));
    }
    s.daemon.runtime_stats.disk_free_bytes = Some(9 * 1024 * 1024);
    assert!(
        report(&s)
            .iter()
            .any(|f| f.code == "diskFree" && f.value == Some(9))
    );
}

#[test]
fn incomplete_or_disconnected_tables_do_not_diagnose_cached_tasks() {
    let mut s = snapshot(4);
    s.daemon.task_total = Some(1);
    assert_eq!(report(&s)[0].code, "tasksLoading");
    s.daemon_connected = false;
    let offline = report(&s);
    assert_eq!(offline[0].code, "hostOffline");
    assert!(!has(&offline, "failed"));
    s.daemon_connected = true;
    s.daemon.task_total = None;
    s.daemon.tasks.clear();
    assert_eq!(report(&s)[0].code, "taskMissing");
}

fn queue(id: &str, limit: i64) -> QueueDto {
    serde_json::from_value(json!({
        "queueId": id, "name": "private-name", "speedLimitKbps": limit,
        "maxConcurrent": 3, "defaultSaveDir": "", "position": 0, "defaultSegments": 2,
        "defaultUserAgent": "", "isRunning": true
    }))
    .expect("queue fixture")
}

#[test]
fn moving_a_download_keeps_its_limiter_but_uses_destination_scheduling() {
    let mut s = snapshot(1);
    let mut destination = queue("private-queue", 10);
    destination.schedule_enabled = true;
    destination.max_concurrent = 7;
    s.daemon.queues.extend([queue("source", 20), destination]);
    s.daemon.task_runtime.insert(
        TASK.into(),
        TaskRuntimeDto {
            task_id: TASK.into(),
            sampled_at_ms: NOW,
            diagnostic_limiter_queue_id: Some("source".into()),
            ..TaskRuntimeDto::default()
        },
    );
    let items = report(&s);
    assert!(has(&items, "queueSchedule"));
    for (code, value) in [("queueLimit", 20), ("queueConcurrency", 7)] {
        let mut matches = items.iter().filter(|f| f.code == code);
        assert_eq!(matches.next().and_then(|f| f.value), Some(value));
        assert!(matches.next().is_none());
    }
    s.daemon.tasks[0].queue_id.clear();
    let items = report(&s);
    assert!(!has(&items, "queueSchedule"));
    assert!(!has(&items, "queueConcurrency"));
    assert!(
        items
            .iter()
            .any(|f| f.code == "queueLimit" && f.value == Some(20))
    );
    s.daemon.tasks[0].queue_id = "private-queue".into();
    s.daemon.queues[0].speed_limit_kbps = 0;
    let zeroed = report(&s);
    assert!(has(&zeroed, "queueLimiterGlobal"));
    assert!(!has(&zeroed, "queueLimit"));
    assert!(!has(&zeroed, "queueLimiterRetained"));
    s.daemon.tasks[0].properties.download_limit_bps = 300;
    let overridden = report(&s);
    assert!(has(&overridden, "taskLimit"));
    assert!(!has(&overridden, "queueLimiterGlobal"));
    s.daemon.tasks[0].properties.download_limit_bps = 0;

    s.daemon.queues.remove(0);
    let deleted = report(&s);
    assert!(has(&deleted, "queueLimiterRetained"));
    assert!(!has(&deleted, "queueLimiterGlobal"));
    assert!(!has(&deleted, "queueLimit"));
    assert!(has(&deleted, "queueSchedule"));
    s.daemon.tasks[0].properties.download_limit_bps = 300;
    assert!(!has(&report(&s), "queueLimiterRetained"));
    s.daemon.tasks[0].properties.download_limit_bps = 0;
    s.daemon.task_runtime.clear();
    let restarted = report(&s);
    assert!(!has(&restarted, "queueLimiterRetained"));
    assert!(
        restarted
            .iter()
            .any(|f| f.code == "queueLimit" && f.value == Some(10))
    );
}

#[test]
fn global_binding_survives_a_move_until_the_next_start() {
    let mut s = snapshot(1);
    s.daemon.queues.push(queue("private-queue", 10));
    for (status, binding, expected) in [(1, Some(""), false), (1, None, true), (0, Some(""), true)]
    {
        s.daemon.tasks[0].status = status;
        s.daemon.task_runtime.insert(
            TASK.into(),
            TaskRuntimeDto {
                task_id: TASK.into(),
                sampled_at_ms: NOW,
                diagnostic_limiter_queue_id: binding.map(String::from),
                ..TaskRuntimeDto::default()
            },
        );
        assert_eq!(has(&report(&s), "queueLimit"), expected);
    }
}

#[test]
fn bt_uses_its_own_limit_and_keeps_queue_scheduling() {
    let mut s = snapshot(1);
    let mut destination = queue("private-queue", 10);
    destination.schedule_enabled = true;
    s.daemon.queues.push(destination);
    s.daemon.tasks[0].properties.download_limit_bps = 100;
    s.daemon.tasks[0].bt_download_limit_bps = 200;
    s.daemon
        .config
        .values
        .insert("speed_limit_bytes".into(), "1024".into());
    for url in [
        "magnet:?xt=urn:btih:abcd",
        "MAGNET:?xt=urn:btih:abcd",
        "MaGnEt:?xt=urn:btih:abcd",
        "torrent-file://local",
    ] {
        s.daemon.tasks[0].url = url.into();
        let items = report(&s);
        assert!(has(&items, "queueSchedule"));
        assert!(has(&items, "globalLimit"));
        assert!(
            items
                .iter()
                .any(|f| f.code == "btLimit" && f.value == Some(200))
        );
        assert!(!has(&items, "queueLimit"));
        assert!(!has(&items, "taskLimit"));
    }
}

#[test]
fn selection_precedes_waiting_and_limits_keep_their_scope() {
    let mut s = snapshot(0);
    s.daemon.pending_selections.push(SelectionRequestDto {
        request_id: "private-choice".into(),
        task_id: TASK.into(),
        kind: SelectionKind::Hls { options: vec![] },
        default_choice: SelectionOutcome::Cancelled,
        deadline_unix_ms: i64::MAX,
    });
    s.daemon.queues.push(queue("private-queue", 10));
    s.daemon.tasks[0].properties.download_limit_bps = 100;
    s.daemon
        .config
        .values
        .insert("speed_limit_bytes".into(), "1024".into());
    let items = report(&s);
    assert_eq!(items[0].action.as_deref(), Some("selection"));
    assert!(!has(&items, "queued"));
    for (code, value) in [
        ("taskLimit", 100),
        ("queueLimit", 10),
        ("globalLimit", 1024),
    ] {
        assert!(
            items
                .iter()
                .any(|item| item.code == code && item.value == Some(value))
        );
    }
    s.daemon.pending_selections.clear();
    s.daemon.queues[0].is_running = false;
    assert_eq!(report(&s)[0].code, "queueStopped");
    s.daemon.tasks[0].properties.scheduled_at = NOW / 1000 + 1;
    assert_eq!(report(&s)[0].code, "scheduled");
}

#[test]
fn remote_task_failures_require_exact_codes_and_distinguish_cancel_from_timeout() {
    let mut s = snapshot(4);
    for (message, code, layer) in [
        (" remoteTimeout\n", "netTimeout", "network"),
        ("remoteConnection", "netConnect", "network"),
        ("remoteTls", "netTls", "network"),
        ("remoteChanged", "versionChanged", "task"),
        ("remoteRestartRequired", "restartRequired", "task"),
        ("remoteCancelled", "transferCancelled", "task"),
        ("remoteChanged: extra", "failed", "task"),
        ("https://example.org/remoteTimeout", "failed", "task"),
    ] {
        s.daemon.tasks[0].error_message = message.into();
        let items = report(&s);
        let primary = &items[0];
        assert_eq!(
            (primary.code.as_str(), primary.layer.as_str()),
            (code, layer)
        );
        assert_eq!(
            primary.action.as_deref(),
            (layer == "network").then_some("settings")
        );
    }
}

#[test]
fn probe_failures_use_the_final_download_response_not_earlier_probes_or_error_text() {
    let mut s = snapshot(4);
    for (message, code, status) in [
        ("plain GET=403", "http403", Some(403)),
        ("plain GET=407", "http407", Some(407)),
        ("POST=429", "http429", Some(429)),
        ("plain GET=403 bot-challenge", "failed", None),
        ("plain GET=404 bot-challenge", "failed", None),
        ("plain GET=404", "http404", Some(404)),
        (
            "HEAD=404 bot-challenge, ranged GET=404 bot-challenge, plain GET=404 bot-challenge",
            "failed",
            None,
        ),
        (
            "HEAD=403, ranged GET=403 bot-challenge, plain GET=404",
            "failed",
            None,
        ),
        (
            "HEAD=405, ranged GET=404, plain GET=404",
            "http404",
            Some(404),
        ),
        (
            "HEAD=405, ranged GET=403, plain GET=429",
            "http429",
            Some(429),
        ),
        (
            "HEAD=403, ranged GET=429, plain GET=503",
            "httpStatus",
            Some(503),
        ),
        (
            "HEAD=403, ranged GET=429, plain GET=network-error",
            "failed",
            None,
        ),
        (
            "HEAD=network-error: private, ranged GET=403, plain GET=429",
            "failed",
            None,
        ),
        ("plain GET=network-error: private:4030", "failed", None),
        ("plain GET=4030", "failed", None),
        ("plain GET=403 private", "failed", None),
        ("plain GET=206", "failed", None),
        ("private=403", "failed", None),
        ("plain GET=403 [net:timeout]", "netTimeout", None),
    ] {
        s.daemon.tasks[0].error_message = format!("probes failed: {message}");
        let items = report(&s);
        let primary = &items[0];
        assert_eq!(
            (primary.code.as_str(), primary.value),
            (code, status),
            "{message}"
        );
        assert_eq!(
            primary.action.as_deref() == Some("settings"),
            matches!(code, "http407" | "netTimeout")
        );
    }
}

#[test]
fn terminal_evidence_is_bounded_and_never_follows_a_recovered_attempt() {
    let mut s = snapshot(4);
    for (error, code) in [
        ("private-url [net:connect-timeout]", "netConnectTimeout"),
        ("private-url [net:private-key]", "failed"),
        (
            "request failed: HTTP status client error (403 Forbidden) for url (private-url)",
            "http403",
        ),
        ("HTTP status 407: private-realm", "http407"),
        ("HTTP status 4030 private-key", "failed"),
        ("private-url/HTTP status 403", "failed"),
        ("merge failed after 403 seconds", "failed"),
    ] {
        s.daemon.tasks[0].error_message = error.into();
        let items = report(&s);
        assert_eq!(items[0].code, code);
        assert!(
            !serde_json::to_string(&items)
                .expect("serialize")
                .contains("private")
        );
        assert!(
            items
                .iter()
                .all(|item| item.action.as_deref() != Some("retry"))
        );
    }
    s.daemon.tasks[0].error_message = "HTTP status 403".into();
    s.daemon.tasks[0].status = 1;
    assert!(!has(&report(&s), "http403"));
    s.daemon.tasks[0].status = 3;
    s.daemon.tasks[0].seeding_status = 1;
    let completed = report(&s);
    assert_eq!(completed[0].code, "seeding");
    assert!(!has(&completed, "speedUnknown"));
}

#[test]
fn only_fresh_receive_windows_can_approach_an_individual_limit() {
    let mut s = snapshot(1);
    s.daemon.tasks[0].properties.download_limit_bps = 100;
    let mut sample = TaskRuntimeDto {
        task_id: TASK.into(),
        sampled_at_ms: NOW,
        diagnostic_rates: Some([90, 99, 91]),
        diagnostic_near_limit_bps: 100,
        ..TaskRuntimeDto::default()
    };
    let mut run = |sample: &TaskRuntimeDto| {
        s.daemon.task_runtime.insert(TASK.into(), sample.clone());
        report(&s)
    };
    let written = run(&sample);
    assert!(has(&written, "writtenRate"));
    assert!(!has(&written, "nearTaskLimit"));
    sample.diagnostic_received = true;
    assert!(has(&run(&sample), "nearTaskLimit"));
    sample.diagnostic_near_limit_bps = 99;
    assert!(!has(&run(&sample), "nearTaskLimit"));
    sample.diagnostic_rates = Some([u64::MAX; 3]);
    sample.diagnostic_write_stalled = true;
    let buffering = run(&sample);
    assert!(has(&buffering, "writeStalled"));
    assert!(
        buffering
            .iter()
            .any(|f| f.code == "receivedRate" && f.value == Some(u64::MAX))
    );
    sample.diagnostic_write_stalled = false;
    sample.diagnostic_rates = Some([0; 3]);
    sample.diagnostic_near_limit_bps = 0;
    // A few bytes spread over a whole window can round down to 0 B/s.
    assert!(!has(&run(&sample), "noProgress"));
    sample.diagnostic_no_progress = true;
    assert!(has(&run(&sample), "noProgress"));
    sample.sampled_at_ms -= 30_001;
    let stale = run(&sample);
    assert!(!has(&stale, "noProgress"));
    assert!(!has(&stale, "receivedRate"));
}

#[test]
fn samples_expire_without_inventing_transfers_or_stalls() {
    let mut s = snapshot(1);
    s.daemon.runtime_stats.disk_free_bytes = Some(0);
    s.daemon.runtime_stats.save_dir = "/different-volume".into();
    s.daemon.task_runtime.insert(
        TASK.into(),
        TaskRuntimeDto {
            task_id: TASK.into(),
            sampled_at_ms: NOW - 30_000,
            connected_peers: Some(0),
            segments: vec![TaskSegmentDto::default()],
            hls_fragments: Some(HlsFragmentProgress {
                written: 4,
                total: 3,
            }),
            ..TaskRuntimeDto::default()
        },
    );
    let items = report(&s);
    assert!(has(&items, "diskUnknown"));
    assert!(has(&items, "segments"));
    assert!(has(&items, "connectedPeers"));
    assert!(!has(&items, "activeTransfers"));
    assert!(!has(&items, "hlsRemaining"));
    assert!(!has(&items, "netStalled"));
    for timestamp in [NOW - 30_001, NOW + 1, i64::MIN] {
        s.daemon
            .task_runtime
            .get_mut(TASK)
            .expect("sample")
            .sampled_at_ms = timestamp;
        let items = report(&s);
        assert!(has(&items, "runtimeStale"));
        assert!(!has(&items, "segments"));
    }
}
