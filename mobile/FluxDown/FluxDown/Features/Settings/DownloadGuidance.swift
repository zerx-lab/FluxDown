import Foundation

extension DownloadFinding {
    /// Only these wire signatures can supply a conclusion, alert or control. Keep raw export separate.
    nonisolated var signature: (layer: String, level: String, metric: Bool)? {
        guard code.utf8.count <= 48, code.utf8.allSatisfy({ $0 < 128 }) else { return nil }
        return switch code {
        case "hostOffline", "directoryFailed", "directoryCleanup", "ioFailure": ("device", "error", false)
        case "hostConnected", "directoryOk": ("device", "ok", false)
        case "diskFree": ("device", "info", true)
        case "diskUnknown": ("device", "unknown", false)
        case "fileMissing", "writeStalled": ("device", "warning", false)
        case "tasksLoading", "unknownStatus": ("task", "unknown", false)
        case "taskMissing", "http401", "http403", "http404", "http429", "checksumMismatch", "versionChanged", "failed":
            ("task", "error", false)
        case "httpStatus": ("task", "error", true)
        case "selectionPending": ("task", "warning", false)
        case "paused", "queued", "preparing", "downloading": ("task", "info", false)
        case "completed": ("task", "ok", false)
        case "queueStopped": ("policy", "warning", false)
        case "scheduled", "queueSchedule", "nearTaskLimit", "queueLimiterRetained", "queueLimiterGlobal":
            ("policy", "info", false)
        case "queuePosition", "activeTasks", "pendingTasks", "retriesPending", "globalConcurrency", "globalLimit",
             "queueLimit", "queueConcurrency", "taskLimit", "gameLimit", "stoppedQueues", "limitedQueues", "scheduledQueues":
            ("policy", "info", true)
        case "tlsIgnored": ("network", "warning", false)
        case "proxyNone", "proxySystem", "proxyAuto", "proxyManual", "routeDirect", "routeProxy", "routeRuleDirect", "routeRuleProxy":
            ("network", "info", false)
        case "routeUnknown", "proxyUnknown": ("network", "unknown", false)
        case "netDns", "netRefused", "netConnectTimeout", "netUnreachable", "netReset", "netTls", "netTimeout",
             "netInterrupted", "netStalled", "netConnect", "http407": ("network", "error", false)
        case "runtimeMissing", "runtimeStale", "speedUnknown": ("protocol", "unknown", false)
        case "noProgress": ("protocol", "info", false)
        case "rangeFailure": ("protocol", "error", false)
        case "activeTransfers", "parallelism", "segments", "hlsRemaining", "receivedRate", "writtenRate": ("protocol", "info", true)
        #if FULL_FLAVOR
        case "seeding", "seedQueued": ("task", "ok", false)
        case "btLimit": ("policy", "info", true)
        case "connectedPeers": ("protocol", "info", true)
        case "btTrackerProxy": ("network", "info", false)
        #endif
        default: nil
        }
    }

    nonisolated var availableInBuild: Bool {
        #if FULL_FLAVOR
        true
        #else
        switch code {
        case "seeding", "seedQueued", "btLimit", "connectedPeers", "btTrackerProxy": false
        default: true
        }
        #endif
    }

    nonisolated var environmentFact: Bool {
        switch code {
        case "hostOffline", "hostConnected", "directoryCleanup", "directoryFailed", "directoryOk", "diskFree", "diskUnknown",
             "proxyNone", "proxySystem", "proxyAuto", "proxyManual", "proxyUnknown", "activeTasks", "pendingTasks", "retriesPending",
             "globalConcurrency", "globalLimit", "gameLimit", "stoppedQueues", "limitedQueues", "scheduledQueues": true
        default: false
        }
    }

    nonisolated func valid(task: Bool) -> Bool {
        guard let signature, layer == signature.layer, level == signature.level,
              task || environmentFact, !signature.metric || value != nil else { return false }
        switch code {
        case "queuePosition": return (value ?? 0) > 0
        case "httpStatus": return value.map { (400...599).contains($0) } == true
        case "http401", "http403", "http404", "http407", "http429": return value == nil || value == UInt64(code.dropFirst(4))
        default: return true
        }
    }

    nonisolated var isSample: Bool {
        switch code {
        case "noProgress", "writeStalled", "nearTaskLimit", "receivedRate", "writtenRate", "activeTransfers", "parallelism",
             "segments", "hlsRemaining", "speedUnknown": true
        #if FULL_FLAVOR
        case "connectedPeers": true
        #endif
        default: false
        }
    }

    nonisolated var guideName: String? {
        switch code {
        case "httpStatus": value.map { $0 >= 500 ? "httpServer" : "httpStatus" }
        case "netRefused", "netConnectTimeout", "netUnreachable", "netReset", "netTimeout", "netInterrupted", "netStalled": "netConnect"
        case "queuePosition": "queued"
        case "directoryCleanup", "hostOffline", "taskMissing", "tasksLoading", "directoryFailed", "selectionPending",
             "http401", "http403", "http404", "http407", "http429", "netDns", "netTls", "netConnect", "checksumMismatch",
             "ioFailure", "rangeFailure", "versionChanged", "failed", "fileMissing", "queueStopped", "paused", "scheduled",
             "queued", "completed", "preparing", "writeStalled", "noProgress", "nearTaskLimit", "downloading", "directoryOk": code
        #if FULL_FLAVOR
        case "seeding", "seedQueued": code
        #endif
        default: nil
        }
    }
}

nonisolated struct DownloadGuidance {
    nonisolated enum Action: String { case settings, queue, selection }

    let name: String
    let fact: DownloadFinding?
    let action: Action?
    let alerts: [DownloadFinding]
    let limits: [DownloadFinding]
    let expires: Bool
    #if FULL_FLAVOR
    let peers: UInt64?
    #endif

    var evidence: DownloadFinding? {
        #if FULL_FLAVOR
        if fact?.code == "connectedPeers" { return nil }
        #endif
        return fact
    }

    init(report: DownloadDiagnosticReport, stale: Bool = false) {
        let task = report.taskId != nil
        #if FULL_FLAVOR
        let findings = report.findings
        #else
        let findings = report.findings.filter(\.availableInBuild)
        #endif
        let valid = findings.filter { $0.valid(task: task) }
        let expired = valid.contains { $0.code == "runtimeStale" } || (stale && valid.contains(where: \.isSample))
        let choice: Choice
        if findings.first?.valid(task: task) != true || findings.first?.code == "unknownStatus"
            || (!task && findings.contains(where: { $0.known && !$0.environmentFact })) {
            choice = Choice("unknown")
        } else {
            choice = Self.select(valid, task: task, expired: expired)
        }
        name = choice.name
        fact = choice.fact
        switch (choice.fact?.code, choice.fact?.action) {
        case ("selectionPending", "selection"): action = .selection
        case ("queueStopped", "queue"), ("queued", "queue"), ("queuePosition", "queue"): action = .queue
        case ("http407", "settings"): action = .settings
        default: action = nil
        }
        alerts = valid.filter { finding in
            guard finding.code != choice.fact?.code, !expired || !finding.isSample else { return false }
            return finding.level == "error" || finding.level == "warning" || finding.code == "directoryOk" || finding.code == "noProgress"
        }
        expires = !expired && valid.contains { $0.code == "downloading" } && valid.contains(where: \.isSample)
        #if FULL_FLAVOR
        peers = choice.showPeers ? valid.first { $0.code == "connectedPeers" }?.value : nil
        let order = ["btLimit", "taskLimit", "queueLimit", "globalLimit", "gameLimit"]
        #else
        let order = ["taskLimit", "queueLimit", "globalLimit", "gameLimit"]
        #endif
        limits = choice.transfer ? order.compactMap { code in
            valid.first { $0.code == code && ($0.value ?? 0) > 0 }
        } : []
    }

    nonisolated private struct Choice {
        let name: String
        let fact: DownloadFinding?
        let transfer: Bool
        let showPeers: Bool

        init(_ name: String, _ fact: DownloadFinding? = nil, transfer: Bool = false, showPeers: Bool = false) {
            self.name = name
            self.fact = fact
            self.transfer = transfer
            self.showPeers = showPeers
        }
    }

    private static func select(_ findings: [DownloadFinding], task: Bool, expired: Bool) -> Choice {
        func first(_ code: String) -> DownloadFinding? { findings.first { $0.code == code } }
        func priority(_ codes: [String]) -> Choice? {
            for code in codes {
                if let fact = first(code), let name = fact.guideName { return Choice(name, fact) }
            }
            return nil
        }
        if let choice = priority(["directoryCleanup", "hostOffline", "taskMissing", "tasksLoading", "directoryFailed", "selectionPending"]) {
            return choice
        }
        if let failure = findings.first(where: { $0.level == "error" }), let name = failure.guideName { return Choice(name, failure) }
        if let choice = priority(["fileMissing", "queueStopped", "paused", "scheduled", "queuePosition", "queued"]) { return choice }
        #if FULL_FLAVOR
        if let choice = priority(["seeding", "seedQueued"]) { return choice }
        #endif
        if let choice = priority(["completed", "preparing"]) { return choice }
        if let downloading = first("downloading") {
            if expired { return Choice("stale") }
            if let stalled = first("writeStalled") { return Choice("writeStalled", stalled, transfer: true) }
            #if FULL_FLAVOR
            let peers = first("connectedPeers")
            let configured = findings.contains { $0.code == "btTrackerProxy" || ($0.code == "btLimit" && ($0.value ?? 0) > 0) }
            #endif
            if let idle = first("noProgress") {
                #if FULL_FLAVOR
                if let count = peers?.value { return Choice(count == 0 ? "peerZero" : "peerIdle", idle, transfer: true, showPeers: true) }
                if configured { return Choice("btUnknown", idle, transfer: true) }
                #endif
                return Choice("noProgress", idle, transfer: true)
            }
            if let limit = first("nearTaskLimit") { return Choice("nearTaskLimit", limit, transfer: true) }
            #if FULL_FLAVOR
            if let count = peers?.value {
                let moving = findings.contains { ($0.code == "receivedRate" || $0.code == "writtenRate") && ($0.value ?? 0) > 0 }
                return Choice(moving ? "peerMoving" : (count == 0 ? "peerZero" : "peerSeen"), peers, transfer: true, showPeers: true)
            }
            if configured { return Choice("btUnknown", transfer: true) }
            #endif
            if first("runtimeMissing") != nil || first("speedUnknown") != nil { return Choice("sampling", transfer: true) }
            return Choice("downloading", downloading, transfer: true)
        }
        if let directory = first("directoryOk") { return Choice("directoryOk", directory) }
        if !task, first("hostConnected") != nil { return Choice("environment") }
        return Choice("unknown")
    }

    static func rate(_ value: UInt64, queue: Bool) -> String {
        if !queue, value < 1024 { return "\(value) B/s" }
        let kib = queue ? Double(value) : Double(value) / 1024
        let amount = kib < 1024 ? kib : kib / 1024
        let unit = kib < 1024 ? "KiB/s" : "MiB/s"
        return amount.formatted(.number.precision(.fractionLength(0...2))) + " " + unit
    }
}
