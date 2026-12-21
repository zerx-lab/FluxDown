//! Local, read-only interpretation of a host snapshot. Neither error text nor task metadata
//! participates in classification. Unknown fields remain available as inconclusive evidence.
use fluxdown_protocol::download_diagnostics::Finding;

const LIMITS: [&str; 5] = [
    "btLimit",
    "taskLimit",
    "queueLimit",
    "globalLimit",
    "gameLimit",
];

/// Match the producer's whole tuple, not a translatable code alone. Finding.value is a u64.
pub(crate) fn valid(f: &Finding) -> bool {
    let code = f.code.as_str();
    match (f.layer.as_str(), f.level.as_str(), code) {
        ("task", "error", "http401" | "http403" | "http404" | "http429")
        | ("network", "error", "http407") => f.value.is_none_or(|status| {
            code.strip_prefix("http").and_then(|s| s.parse().ok()) == Some(status)
        }),
        ("task", "error", "httpStatus") => matches!(f.value, Some(400..=599)),
        ("policy", "info", "queuePosition") => f.value.is_some_and(|n| n > 0),
        (
            "policy",
            "info",
            "gameLimit" | "globalLimit" | "globalConcurrency" | "activeTasks" | "pendingTasks"
            | "retriesPending" | "stoppedQueues" | "limitedQueues" | "scheduledQueues"
            | "queueConcurrency" | "queueLimit" | "taskLimit" | "btLimit",
        )
        | ("device", "info", "diskFree")
        | (
            "protocol",
            "info",
            "receivedRate" | "writtenRate" | "connectedPeers" | "parallelism" | "activeTransfers"
            | "segments" | "hlsRemaining",
        ) => f.value.is_some(),
        (
            "device",
            "error",
            "hostOffline" | "directoryCleanup" | "directoryFailed" | "ioFailure",
        )
        | ("device", "ok", "hostConnected" | "directoryOk")
        | ("device", "warning", "writeStalled" | "fileMissing")
        | ("device", "unknown", "diskUnknown")
        | ("task", "unknown", "tasksLoading" | "unknownStatus")
        | ("task", "warning", "selectionPending")
        | (
            "task",
            "error",
            "taskMissing" | "checksumMismatch" | "versionChanged" | "restartRequired"
            | "transferCancelled" | "failed",
        )
        | ("task", "info", "downloading" | "preparing" | "queued" | "paused")
        | ("task", "ok", "completed" | "seeding" | "seedQueued")
        | (
            "policy",
            "info",
            "scheduled"
            | "nearTaskLimit"
            | "queueSchedule"
            | "queueLimiterRetained"
            | "queueLimiterGlobal",
        )
        | ("policy", "warning", "queueStopped")
        | ("network", "warning", "tlsIgnored")
        | ("network", "unknown", "proxyUnknown" | "routeUnknown")
        | (
            "network",
            "info",
            "proxyNone" | "proxySystem" | "proxyManual" | "proxyAuto" | "routeRuleDirect"
            | "routeRuleProxy" | "routeDirect" | "routeProxy" | "btTrackerProxy",
        )
        | (
            "network",
            "error",
            "netDns" | "netTls" | "netRefused" | "netConnectTimeout" | "netUnreachable"
            | "netReset" | "netTimeout" | "netInterrupted" | "netStalled" | "netConnect",
        )
        | ("protocol", "error", "rangeFailure")
        | ("protocol", "info", "noProgress")
        | ("protocol", "unknown", "runtimeMissing" | "runtimeStale" | "speedUnknown") => true,
        _ => false,
    }
}

fn environment(code: &str) -> bool {
    matches!(
        code,
        "hostOffline"
            | "hostConnected"
            | "directoryCleanup"
            | "directoryFailed"
            | "directoryOk"
            | "stoppedQueues"
            | "scheduledQueues"
            | "limitedQueues"
            | "gameLimit"
            | "globalLimit"
            | "globalConcurrency"
            | "activeTasks"
            | "pendingTasks"
            | "retriesPending"
            | "proxyNone"
            | "proxySystem"
            | "proxyManual"
            | "proxyAuto"
            | "proxyUnknown"
            | "diskFree"
            | "diskUnknown"
    )
}

fn sampled(code: &str) -> bool {
    matches!(
        code,
        "receivedRate"
            | "writtenRate"
            | "connectedPeers"
            | "activeTransfers"
            | "parallelism"
            | "segments"
            | "hlsRemaining"
            | "noProgress"
            | "nearTaskLimit"
            | "writeStalled"
    )
}

fn priority(f: &Finding) -> u8 {
    match f.code.as_str() {
        "directoryCleanup" => 0,
        "hostOffline" => 1,
        "taskMissing" => 2,
        "tasksLoading" => 3,
        "directoryFailed" => 4,
        "selectionPending" => 5,
        _ if f.level == "error" => 6,
        "fileMissing" => 7,
        "queueStopped" => 8,
        "paused" => 9,
        "scheduled" => 10,
        "queuePosition" => 11,
        "queued" => 12,
        "seeding" => 13,
        "seedQueued" => 14,
        "completed" => 15,
        "preparing" => 16,
        "downloading" => 17,
        "directoryOk" => 18,
        "hostConnected" => 19,
        _ => u8::MAX,
    }
}

pub(crate) struct Guide<'a> {
    pub key: &'a str,
    pub primary: Option<&'a Finding>,
    pub peers: Option<u64>,
    pub expires: bool,
    findings: &'a [Finding],
    task: bool,
    stale: bool,
    show_limits: bool,
}

impl<'a> Guide<'a> {
    pub fn new(findings: &'a [Finding], task: bool, expired: bool) -> Self {
        let mut guide = Self {
            key: "unknown",
            primary: None,
            peers: None,
            expires: false,
            findings,
            task,
            stale: false,
            show_limits: false,
        };
        let facts = findings.iter().filter(|f| valid(f));
        let find = |code: &str| findings.iter().find(|f| f.code == code && valid(f));
        let has_sample = facts.clone().any(|f| sampled(&f.code));
        guide.stale = find("runtimeStale").is_some() || (expired && has_sample);
        guide.expires = task && has_sample && !guide.stale && find("downloading").is_some();
        if !findings
            .first()
            .is_some_and(|f| valid(f) && f.code != "unknownStatus")
            || (!task && facts.clone().any(|f| !environment(&f.code)))
        {
            return guide;
        }
        let Some(main) = facts.clone().min_by_key(|f| priority(f)) else {
            return guide;
        };
        guide.primary = Some(main);
        guide.key = match main.code.as_str() {
            "hostConnected" if !task => "environment",
            "hostConnected" => {
                guide.primary = None;
                "unknown"
            }
            "queuePosition" => "queued",
            "httpStatus" if main.value >= Some(500) => "httpServer",
            "netDns" | "netTls" => &main.code,
            code if code.starts_with("net") => "netConnect",
            "downloading" if guide.stale => {
                guide.primary = find("runtimeStale");
                "stale"
            }
            "downloading" => {
                guide.show_limits = true;
                let peers = find("connectedPeers");
                let count = peers.and_then(|f| f.value);
                let bt = find("btLimit")
                    .filter(|f| f.value > Some(0))
                    .or_else(|| find("btTrackerProxy"));
                if let Some(stall) = find("writeStalled") {
                    guide.primary = Some(stall);
                    "writeStalled"
                } else if let Some(idle) = find("noProgress") {
                    guide.primary = Some(idle);
                    guide.peers = count;
                    match count {
                        Some(0) => "peerZero",
                        Some(_) => "peerIdle",
                        None if bt.is_some() => "btUnknown",
                        None => "noProgress",
                    }
                } else if let Some(limit) = find("nearTaskLimit") {
                    guide.primary = Some(limit);
                    "nearTaskLimit"
                } else if let Some(n) = count {
                    guide.primary = peers;
                    guide.peers = count;
                    if ["receivedRate", "writtenRate"]
                        .iter()
                        .any(|code| find(code).is_some_and(|f| f.value > Some(0)))
                    {
                        "peerMoving"
                    } else if n == 0 {
                        "peerZero"
                    } else {
                        "peerSeen"
                    }
                } else if bt.is_some() {
                    guide.primary = bt;
                    "btUnknown"
                } else if let Some(missing) =
                    find("runtimeMissing").or_else(|| find("speedUnknown"))
                {
                    guide.primary = Some(missing);
                    "sampling"
                } else {
                    "downloading"
                }
            }
            _ if priority(main) == u8::MAX => {
                guide.primary = None;
                "unknown"
            }
            code => code,
        };
        guide
    }

    pub fn action(&self) -> &'static str {
        let Some(f) = self.primary.filter(|_| self.task) else {
            return "";
        };
        match (f.code.as_str(), f.action.as_deref()) {
            ("http407", Some("settings")) => "settings",
            ("selectionPending", Some("selection")) => "selection",
            ("queueStopped" | "queuePosition" | "queued", Some("queue")) => "queue",
            _ => "",
        }
    }

    pub fn alerts(&self) -> impl Iterator<Item = &'a Finding> + '_ {
        self.findings.iter().filter(move |f| {
            (matches!(f.level.as_str(), "error" | "warning")
                || matches!(f.code.as_str(), "directoryOk" | "noProgress"))
                && valid(f)
                && (self.task || environment(&f.code))
                && !(self.stale && sampled(&f.code))
                && self.primary.is_none_or(|main| !std::ptr::eq(main, *f))
        })
    }

    pub fn limits(&self) -> impl Iterator<Item = (&'static str, u64)> + '_ {
        LIMITS.into_iter().filter_map(|code| {
            if !self.show_limits {
                return None;
            }
            self.findings
                .iter()
                .find(|f| f.code == code && valid(f))
                .and_then(|f| f.value)
                .filter(|&value| value > 0)
                .map(|value| (code, value))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        task: bool,
        stale: bool,
        findings: Vec<Finding>,
        guide: String,
        action: String,
        alerts: Vec<String>,
        limits: Vec<String>,
    }

    #[test]
    fn guidance_matches_cross_client_cases() {
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../../../../native/protocol/tests/fixtures/download_guidance.json"
        ))
        .expect("guidance cases");
        for case in cases {
            let guide = Guide::new(&case.findings, case.task, case.stale);
            assert_eq!(guide.key, case.guide, "{}", case.name);
            assert_eq!(guide.action(), case.action, "{}", case.name);
            let alerts: Vec<_> = guide.alerts().map(|f| f.code.as_str()).collect();
            assert_eq!(alerts, case.alerts, "{}", case.name);
            let limits: Vec<_> = guide.limits().map(|(code, _)| code).collect();
            assert_eq!(limits, case.limits, "{}", case.name);
        }
    }

    #[test]
    fn remote_transfer_guides_are_task_only_and_do_not_suggest_network_settings() {
        for code in ["restartRequired", "transferCancelled"] {
            let facts = [Finding {
                code: code.into(),
                layer: "task".into(),
                level: "error".into(),
                action: None,
                value: None,
            }];
            let guide = Guide::new(&facts, true, false);
            assert_eq!((guide.key, guide.action()), (code, ""));
            assert_eq!(Guide::new(&facts, false, false).key, "unknown");
        }
    }

    #[test]
    fn contradictory_proxy_status_and_environment_cannot_open_settings() {
        let mut facts = [Finding {
            code: "http407".into(),
            layer: "network".into(),
            level: "error".into(),
            action: Some("settings".into()),
            value: Some(403),
        }];
        let guide = Guide::new(&facts, true, false);
        assert_eq!((guide.key, guide.action()), ("unknown", ""));
        facts[0].value = None;
        assert_eq!(Guide::new(&facts, true, false).action(), "settings");
        assert_eq!(Guide::new(&facts, false, false).action(), "");
    }
}
