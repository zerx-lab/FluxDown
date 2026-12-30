//! Passive observations only. Never copy strings from a snapshot into a finding.

use std::time::{SystemTime, UNIX_EPOCH};

use fluxdown_protocol::daemon::{QueueDto, TaskDto};
use fluxdown_protocol::download_diagnostics::Finding;
use fluxdown_protocol::event::{AgentSnapshot, DaemonSnapshot};
use fluxdown_protocol::task_activity::TaskRuntimeDto;

mod failure;
#[cfg(test)]
mod tests;

fn fact(
    code: &'static str,
    layer: &'static str,
    level: &'static str,
    action: Option<&'static str>,
) -> Finding {
    Finding {
        code: code.into(),
        layer: layer.into(),
        level: level.into(),
        action: action.map(String::from),
        value: None,
    }
}

fn metric(code: &'static str, layer: &'static str, value: u64) -> Finding {
    Finding {
        value: Some(value),
        ..fact(code, layer, "info", None)
    }
}

pub(super) fn findings(snapshot: &AgentSnapshot, task_id: Option<&str>) -> Vec<Finding> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| i64::try_from(now.as_millis()).ok());
    collect(snapshot, task_id, now_ms)
}

fn collect(snapshot: &AgentSnapshot, task_id: Option<&str>, now_ms: Option<i64>) -> Vec<Finding> {
    if !snapshot.daemon_connected {
        return vec![fact("hostOffline", "device", "error", Some("environment"))];
    }
    let daemon = &snapshot.daemon;
    let mut out = Vec::new();
    let task = if let Some(id) = task_id {
        if daemon.task_total.is_some() {
            return vec![fact("tasksLoading", "task", "unknown", None)];
        }
        let Some(task) = daemon.task(id) else {
            return vec![fact("taskMissing", "task", "error", None)];
        };
        task_facts(&mut out, daemon, task, now_ms);
        Some(task)
    } else {
        queue_overview(&mut out, daemon);
        None
    };
    environment(&mut out, snapshot, task);
    out
}

pub(super) fn queue_counts(queues: &[QueueDto]) -> [u64; 3] {
    let mut stopped = 0;
    let mut limited = 0;
    let mut scheduled = 0;
    for queue in queues {
        stopped += u64::from(!queue.is_running);
        limited += u64::from(queue.speed_limit_kbps > 0);
        scheduled += u64::from(queue.schedule_enabled);
    }
    [stopped, limited, scheduled]
}

fn queue_overview(out: &mut Vec<Finding>, daemon: &DaemonSnapshot) {
    let [stopped, limited, scheduled] = queue_counts(&daemon.queues);
    for (code, count) in [
        ("stoppedQueues", stopped),
        ("limitedQueues", limited),
        ("scheduledQueues", scheduled),
    ] {
        if count > 0 {
            out.push(Finding {
                action: Some("queue".into()),
                ..metric(code, "policy", count)
            });
        }
    }
}

pub(super) fn sample<'a>(daemon: &'a DaemonSnapshot, task: &str) -> Option<&'a TaskRuntimeDto> {
    daemon.task_runtime.get(task).filter(|s| s.task_id == task)
}

fn environment(out: &mut Vec<Finding>, snapshot: &AgentSnapshot, task: Option<&TaskDto>) {
    let daemon = &snapshot.daemon;
    let config = &daemon.config.values;
    let stats = &daemon.runtime_stats;
    let limit = super::game_limit(&snapshot.game_mode);
    if limit > 0 {
        out.push(metric("gameLimit", "policy", limit));
    }
    for (key, code) in [
        ("speed_limit_bytes", "globalLimit"),
        ("max_concurrent_tasks", "globalConcurrency"),
    ] {
        if let Some(value) = config.get(key).and_then(|v| v.parse::<i64>().ok())
            && value > 0
        {
            out.push(metric(code, "policy", value.unsigned_abs()));
        }
    }
    out.push(metric("activeTasks", "policy", stats.active_tasks.into()));
    out.push(metric("pendingTasks", "policy", stats.pending_tasks.into()));
    if stats.retry_pending_tasks > 0 {
        out.push(metric(
            "retriesPending",
            "policy",
            stats.retry_pending_tasks.into(),
        ));
    }
    let proxy = match config.get("proxy_mode").map(String::as_str) {
        Some("none") => "proxyNone",
        Some("system") => "proxySystem",
        Some("manual") => "proxyManual",
        Some("auto") => "proxyAuto",
        _ => "proxyUnknown",
    };
    let level = if proxy == "proxyUnknown" {
        "unknown"
    } else {
        "info"
    };
    out.push(fact(proxy, "network", level, Some("settings")));
    // The cache covers only the default save directory. Don't resolve paths or
    // compare free space with remaining bytes: the file may be preallocated.
    if let Some(bytes) = stats.disk_free_bytes
        && task.is_none_or(|t| !t.save_dir.is_empty() && t.save_dir == stats.save_dir)
    {
        out.push(metric("diskFree", "device", bytes / (1024 * 1024)));
    } else {
        out.push(fact("diskUnknown", "device", "unknown", None));
    }
    out.push(fact("hostConnected", "device", "ok", None));
}

fn task_facts(
    out: &mut Vec<Finding>,
    daemon: &DaemonSnapshot,
    task: &TaskDto,
    now_ms: Option<i64>,
) {
    let queue = super::queues::queue(&daemon.queues, &task.queue_id);
    let sample = if task.status == 1 {
        sample(daemon, &task.task_id)
    } else {
        None
    };
    let selecting = matches!(task.status, 0 | 1 | 2 | 5)
        && daemon
            .pending_selections
            .iter()
            .any(|r| r.task_id == task.task_id);
    let scheduled = matches!(task.status, 0 | 2)
        && now_ms.is_some_and(|ms| task.properties.scheduled_at > ms / 1000);
    if selecting {
        out.push(fact(
            "selectionPending",
            "task",
            "warning",
            Some("selection"),
        ));
    } else if scheduled {
        out.push(fact("scheduled", "policy", "info", Some("queue")));
    } else {
        match task.status {
            0 => waiting(out, daemon, task, queue),
            1 => out.push(fact("downloading", "task", "info", None)),
            2 => out.push(fact("paused", "task", "info", Some("queue"))),
            3 => {
                if task.file_missing {
                    out.push(fact("fileMissing", "device", "warning", None));
                }
                let code = match task.seeding_status {
                    1 => "seeding",
                    8 => "seedQueued",
                    _ => "completed",
                };
                out.push(fact(code, "task", "ok", None));
            }
            4 => out.push(failure::classify(&task.error_message)),
            5 => out.push(fact("preparing", "task", "info", None)),
            _ => out.push(fact("unknownStatus", "task", "unknown", None)),
        }
    }
    if task.ignore_tls_errors {
        out.push(fact("tlsIgnored", "network", "warning", Some("settings")));
    }
    if task.status != 3 {
        if let Some(q) = queue {
            if q.schedule_enabled {
                out.push(fact("queueSchedule", "policy", "info", Some("queue")));
            }
            if q.max_concurrent > 0 {
                out.push(metric(
                    "queueConcurrency",
                    "policy",
                    q.max_concurrent.unsigned_abs().into(),
                ));
            }
        }
        let bt = task
            .url
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("magnet:?"))
            || task.url.starts_with("torrent-file://");
        if bt {
            if task.bt_download_limit_bps > 0 {
                out.push(metric(
                    "btLimit",
                    "policy",
                    task.bt_download_limit_bps.unsigned_abs(),
                ));
            }
        } else {
            // Moving a download changes scheduling immediately, but not its live limiter.
            let binding = super::queues::limiter_override(sample, &task.queue_id);
            let limiter_queue = match binding {
                Some(id) => super::queues::queue(&daemon.queues, id),
                None => queue,
            };
            match limiter_queue {
                Some(q) if q.speed_limit_kbps > 0 => out.push(metric(
                    "queueLimit",
                    "policy",
                    q.speed_limit_kbps.unsigned_abs(),
                )),
                _ if task.properties.download_limit_bps <= 0
                    && binding.is_some_and(|id| !id.is_empty()) =>
                {
                    // Removing a queue drops the manager's handle, not the worker's.
                    // A zeroed queue still exists and its limiter follows the global policy.
                    let code = if limiter_queue.is_some() {
                        "queueLimiterGlobal"
                    } else {
                        "queueLimiterRetained"
                    };
                    out.push(fact(code, "policy", "info", None));
                }
                _ => {}
            }
            let limit = task.properties.download_limit_bps;
            if limit > 0 {
                out.push(metric("taskLimit", "policy", limit.unsigned_abs()));
            }
        }
    }
    if matches!(task.status, 1 | 4 | 5) || !task.auto_route.is_empty() {
        out.push(route(&task.auto_route));
    }
    if task.status == 1 && !selecting {
        runtime(out, sample, task, now_ms);
    }
}

fn waiting(
    out: &mut Vec<Finding>,
    daemon: &DaemonSnapshot,
    task: &TaskDto,
    queue: Option<&QueueDto>,
) {
    if queue.is_some_and(|q| !q.is_running) {
        out.push(fact("queueStopped", "policy", "warning", Some("queue")));
    } else if daemon.queue_total.is_none()
        && let Some(entry) = daemon
            .queue_positions
            .iter()
            .find(|e| e.task_id == task.task_id)
        && entry.position > 0
    {
        out.push(Finding {
            value: Some(entry.position.unsigned_abs().into()),
            ..fact("queuePosition", "policy", "info", Some("queue"))
        });
    } else {
        // Status 0 alone does not prove that any concurrency limit was reached.
        out.push(fact("queued", "task", "info", Some("queue")));
    }
}

fn route(label: &str) -> Finding {
    let code = match label {
        "rule:direct" => "routeRuleDirect",
        "rule:system" | "rule:manual" | "rule:custom" => "routeRuleProxy",
        "direct" | "direct:sampled" | "direct:pinned" | "direct:failover" | "global:direct"
        | "global:bypass" | "task:direct" | "protocol:direct" | "bt:direct" => "routeDirect",
        "bt:trackers:manual" | "bt:trackers:system" => "btTrackerProxy",
        "proxy:cached"
        | "proxy:sampled"
        | "proxy:failover"
        | "proxy:cached:manual"
        | "proxy:cached:system"
        | "proxy:sampled:manual"
        | "proxy:sampled:system"
        | "proxy:failover:manual"
        | "proxy:failover:system"
        | "global:manual"
        | "global:system"
        | "global:pac"
        | "task:proxy"
        | "protocol:proxy"
        | "bt:all:manual"
        | "bt:all:system" => "routeProxy",
        _ => return fact("routeUnknown", "network", "unknown", None),
    };
    fact(code, "network", "info", None)
}

fn runtime(
    out: &mut Vec<Finding>,
    sample: Option<&TaskRuntimeDto>,
    task: &TaskDto,
    now_ms: Option<i64>,
) {
    let Some(sample) = sample else {
        out.push(fact("runtimeMissing", "protocol", "unknown", None));
        return;
    };
    if !matches!(
        now_ms.and_then(|now| now.checked_sub(sample.sampled_at_ms)),
        Some(0..=30_000)
    ) {
        out.push(fact("runtimeStale", "protocol", "unknown", None));
        return;
    }
    let before = out.len();
    if let Some(rates) = sample.diagnostic_rates {
        let received = sample.diagnostic_received;
        let limit = task.properties.download_limit_bps;
        if sample.diagnostic_write_stalled && received {
            out.push(fact("writeStalled", "device", "warning", None));
        } else if sample.diagnostic_no_progress {
            out.push(fact("noProgress", "protocol", "info", None));
        }
        // Display rates are rounded. Use the daemon's exact byte/time window evidence.
        if received && limit > 0 && limit.unsigned_abs() <= sample.diagnostic_near_limit_bps {
            out.push(fact("nearTaskLimit", "policy", "info", Some("settings")));
        }
        let average = rates.into_iter().map(u128::from).sum::<u128>() / 3;
        let code = if received {
            "receivedRate"
        } else {
            "writtenRate"
        };
        out.push(metric(code, "protocol", average as u64));
    }
    for (code, value) in [
        ("activeTransfers", sample.active_transfers),
        ("parallelism", sample.parallelism_limit),
        ("connectedPeers", sample.connected_peers),
    ] {
        if let Some(value) = value {
            out.push(metric(code, "protocol", value.into()));
        }
    }
    if !sample.segments.is_empty() {
        out.push(metric("segments", "protocol", sample.segments.len() as u64));
    }
    if let Some(fragments) = sample.hls_fragments
        && fragments.total > 0
        && let Some(remaining) = fragments.total.checked_sub(fragments.written)
    {
        out.push(metric("hlsRemaining", "protocol", remaining));
    }
    if out.len() == before {
        out.push(fact("runtimeMissing", "protocol", "unknown", None));
    }
    if sample.diagnostic_rates.is_none() {
        out.push(fact("speedUnknown", "protocol", "unknown", None));
    }
}
