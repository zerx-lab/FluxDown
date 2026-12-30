import FluxDomain
import Foundation
import Observation

/// 只接受当前受控主机任务表中的任务；云端投影没有这个入口。
nonisolated struct DiagnosticTask: Hashable {
    let hostID: String
    let id: String
    let createdAt: Int64

    init(hostID: String, id: String, createdAt: Int64) {
        self.hostID = hostID
        self.id = id
        self.createdAt = createdAt
    }

    init(_ task: DownloadTask, hostID: String) {
        self.init(hostID: hostID, id: task.taskId, createdAt: task.createdAt)
    }

    func resolve(in state: HostState, hostID: String) -> DownloadTask? {
        guard hostID == self.hostID, !state.tasksLoading, let task = state.task(id),
              task.createdAt == createdAt, Self.allowed(task) else { return nil }
        return task
    }

    static func allowed(_ task: DownloadTask) -> Bool {
        #if FULL_FLAVOR
        true
        #else
        allowedSource(task.url) && (task.originUrl.isEmpty || allowedSource(task.originUrl))
            && !task.errorMessage.hasPrefix(PluginFailure.prefix) && !task.errorMessage.hasPrefix("[解析插件]")
        #endif
    }

    #if !FULL_FLAVOR
    private static func allowedSource(_ source: String) -> Bool {
        guard let colon = source.firstIndex(of: ":") else { return false }
        switch source[..<colon].lowercased() {
        case "http", "https", "ftp", "ftps", "sftp": return true
        default: return false
        }
    }
    #endif

    static func title(_ task: DownloadTask) -> String {
        let name = task.fileName
        guard !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              !name.contains("://"), !name.localizedCaseInsensitiveContains("magnet:"),
              !name.contains("?"), !name.contains("/"), !name.contains("\\") else { return L("searchGroupTasks") }
        return name
    }
}

/// 仅结构性状态失效，全局任务计数、速度与采样序号不参与。HostStore 重同步与替换会话分别计代。
nonisolated struct DiagnosticScope: Equatable {
    let hostID: String
    let generation: UInt64
    let snapshot: UInt64
    let live: Bool
    let supported: Bool
    let loading: Bool
    let config: UInt64
    let selected: DiagnosticTask?
    let stage: Stage?
    let queueWatch: DiagnosticQueueWatch?
    private let queueGeneration: UInt64
    let environmentDirectory: Directory
    private let gameLimitGeneration: UInt64
    private let downloadPolicyEpoch: UInt64

    // 远端文件系统可能区分规范等价但字节不同的路径。
    nonisolated struct Directory: Equatable {
        let path: String
        static func == (lhs: Self, rhs: Self) -> Bool { lhs.path.utf8.elementsEqual(rhs.path.utf8) }
    }

    nonisolated struct Stage: Equatable {
        let status: TaskStatus
        let route: String
        let queue: String
        let selection: SelectionRequest?
        let source: String
        let directory: Directory
        let missing: Bool
        let completed: Int64
        let seeding: SeedingStatus
        let failureRevision: Int64?
    }

    @MainActor init(container: AppContainer, selected: DiagnosticTask?, queueWatch: DiagnosticQueueWatch) {
        self.init(state: container.store.state, host: container.host.id, generation: container.sessionGeneration,
                  snapshot: container.store.controlGeneration, switching: container.isSwitching, selected: selected,
                  gameLimitGeneration: container.store.gameLimitGeneration, queueWatch: queueWatch)
    }

    @MainActor init(state: HostState, host: String, generation: UInt64, snapshot: UInt64, switching: Bool,
                    selected: DiagnosticTask?, gameLimitGeneration: UInt64 = 0, queueWatch: DiagnosticQueueWatch? = nil) {
        hostID = host
        self.generation = generation
        self.snapshot = snapshot
        live = !state.isReadOnly && !switching
        supported = state.has(HostCapability.agentDownloadDiagnostics)
        loading = state.tasksLoading
        config = state.configRevision
        self.selected = selected
        self.queueWatch = queueWatch
        queueGeneration = queueWatch?.generation ?? 0
        environmentDirectory = Directory(path: state.stats.saveDir)
        self.gameLimitGeneration = gameLimitGeneration
        downloadPolicyEpoch = state.stats.downloadPolicyEpoch
        stage = selected?.resolve(in: state, hostID: host).map { task in
            Stage(status: task.status, route: task.autoRoute, queue: task.queueId,
                  selection: state.selections.first { $0.taskId == task.taskId }, source: task.url,
                  directory: Directory(path: task.saveDir), missing: task.fileMissing, completed: task.completedAt,
                  seeding: task.seedingStatus, failureRevision: task.offlineFailureRevision)
        }
    }

    var canRead: Bool { live && supported && !loading && (selected == nil || stage != nil) }

    /// 环境检查与日志只认主机会话；设置、任务、断线与快照更新不影响它们。
    func sameSession(as other: DiagnosticScope) -> Bool {
        hostID == other.hostID && generation == other.generation
    }

    @MainActor func sameSession(as container: AppContainer) -> Bool {
        hostID == container.host.id && generation == container.sessionGeneration
    }

    @MainActor func matches(_ container: AppContainer) -> Bool {
        guard let queueWatch, queueWatch.store === container.store else { return false }
        return self == DiagnosticScope(container: container, selected: selected, queueWatch: queueWatch)
    }
}

nonisolated enum DiagnosticDestination: Equatable {
    case settings, queue(String), selection(SelectionRequest)

    @MainActor static func resolve(_ action: DownloadGuidance.Action, scope: DiagnosticScope, state: HostState,
                                   now: Date = Date()) -> Self? {
        guard scope.canRead, state.has(HostCapability.agentDownloadDiagnostics),
              let selected = scope.selected, let stage = scope.stage,
              let task = selected.resolve(in: state, hostID: scope.hostID), !state.isReadOnly else { return nil }
        switch action {
        case .settings:
            return .settings
        case .queue:
            let id = normalizedQueueId(stage.queue)
            // The UI connects to the agent, which forwards queue operations without advertising daemon capabilities.
            guard state.has(HostCapability.agentGateway), normalizedQueueId(task.queueId) == id,
                  state.queues.contains(where: { $0.queueId == id }) else { return nil }
            return .queue(id)
        case .selection:
            guard let request = stage.selection, request.taskId == selected.id, !request.requestId.isEmpty,
                  request.isPresentable, !request.hasDeadline || Double(request.deadlineUnixMs) > now.timeIntervalSince1970 * 1000,
                  state.selections.contains(request),
                  !state.selections.contains(where: {
                      ($0.requestId == request.requestId || $0.taskId == selected.id) && $0 != request
                  }) else { return nil }
            return .selection(request)
        }
    }
}

nonisolated enum DiagnosticCheck: String, CaseIterable, Identifiable {
    case directory, current, direct
    var id: String { rawValue }

    func planFailureKey(_ error: Error) -> String {
        guard self == .directory, let host = error as? HostError,
              host.code == .unavailable, host.reason == "saveDirUnavailable" else {
            return "mobileDownloadDiagFailed"
        }
        return "diagDirectoryUnavailable"
    }

    var title: String {
        switch self {
        case .directory: L("mobileDownloadDiagDirectory")
        case .current: L("mobileDownloadDiagCurrent")
        case .direct: L("mobileDownloadDiagDirect")
        }
    }
    var effect: String {
        switch self {
        case .directory: L("mobileDownloadDiagDirectoryEffect")
        case .current: L("mobileDownloadDiagCurrentEffect")
        case .direct: L("mobileDownloadDiagDirectEffect")
        }
    }
}

nonisolated struct DownloadDiagnosticPlan: Decodable, Identifiable {
    let ticket: String
    let target: String
    let checks: [String]
    var id: String { ticket }

    func confirms(_ check: DiagnosticCheck) -> Bool {
        !ticket.isEmpty && !target.isEmpty && checks == [check.rawValue]
    }
}

nonisolated struct DownloadFinding: Decodable {
    let code: String
    let level: String
    let layer: String
    let value: UInt64?
    let action: String?

    var known: Bool { signature != nil }

    var layerTitle: String {
        switch layer {
        case "device": L("webDiagDeviceLayer")
        case "network": L("webDiagNetworkLayer")
        case "policy": L("webDiagPolicyLayer")
        case "task": L("webDiagTaskLayer")
        case "protocol": L("webDiagProtocolLayer")
        default: L("downloadDiagUnknown")
        }
    }

    var severity: DiagnosticLevel {
        guard known else { return .unknown("") }
        return switch level {
        case "warning": .warn
        case "ok", "info", "error": DiagnosticLevel(wire: level)
        default: .unknown("")
        }
    }

    var title: String {
        guard known else { return L("downloadDiagUnknown") }
        let key = "downloadDiag_" + code
        guard L10n.shared.has(key) else { return L("downloadDiagUnknown") }
        if let value { return L(key, ["value": value]) }
        let text = L(key)
        return text.contains("{value}") ? L("downloadDiagUnknown") : text
    }
}

/// 不解码主机的自由文本 summary。预览、复制和分享只取本构建认识的码。
nonisolated struct DownloadDiagnosticReport: Decodable {
    let reportId: String
    let taskId: String?
    let findings: [DownloadFinding]
    let checks: [String]

    var summary: String {
        findings.lazy.filter(\.known).prefix(64).map(\.code).joined(separator: "\n")
    }

    func matches(taskID: String?) -> Bool { !reportId.isEmpty && taskId == taskID }

    func offers(_ check: DiagnosticCheck) -> Bool {
        checks.contains(check.rawValue) && (check == .directory || taskId != nil)
    }
}

/// 撤销 RPC 是独立的清理任务。仅用户主动取消时，回执才有权更新当代提示。
nonisolated struct DiagnosticFeedback {
    enum Stop { case user, expired, cleanup }

    private(set) var revision: UInt64 = 0
    var message: String?

    @discardableResult
    mutating func begin() -> UInt64 {
        revision &+= 1
        message = nil
        return revision
    }

    mutating func stop(_ reason: Stop) -> UInt64? {
        begin()
        switch reason {
        case .user:
            message = L("webDiagUnverified")
            return revision
        case .expired:
            message = L("webDiagExpired")
        case .cleanup:
            break
        }
        return nil
    }

    mutating func acknowledge(_ receipt: UInt64?, success: Bool) {
        guard receipt == revision else { return }
        message = L(success ? "webDiagCancelled" : "webDiagCancelFailed")
    }
}

/// A new delivery gets a new identity even when an older host reuses the report ID.
nonisolated struct DiagnosticInspection {
    let id = UUID()
    let report: DownloadDiagnosticReport
    let collectedAt = Date()
    private(set) var guide: DownloadGuidance
    private(set) var deadline: ContinuousClock.Instant?

    init(_ report: DownloadDiagnosticReport, now: ContinuousClock.Instant = .now) {
        self.report = report
        let guide = DownloadGuidance(report: report)
        self.guide = guide
        deadline = guide.expires ? now.advanced(by: .seconds(30)) : nil
    }

    var recheckFinding: DownloadFinding? {
        if let fact = guide.fact, fact.severity.isIssue || fact.code == "noProgress" { return fact }
        return guide.alerts.first { $0.severity.isIssue || $0.code == "noProgress" }
    }

    mutating func expire(at now: ContinuousClock.Instant) {
        guard let deadline, now >= deadline else { return }
        self.deadline = nil
        guide = DownloadGuidance(report: report, stale: true)
    }
}

@MainActor @Observable
final class DownloadDiagnostics {
    private(set) var scope: DiagnosticScope?
    private(set) var inspection: DiagnosticInspection?
    var report: DownloadDiagnosticReport? { inspection?.report }
    private(set) var pending: DownloadDiagnosticPlan?
    private(set) var running = false
    private var feedback = DiagnosticFeedback()
    var message: String? { feedback.message }
    @ObservationIgnored private var operation: Task<Void, Never>?
    @ObservationIgnored private var ticket: String?
    @ObservationIgnored private var owner: (any HostSession)?
    private var revision: UInt64 { feedback.revision }
    @ObservationIgnored private var recheck: DownloadFinding?
    @ObservationIgnored private var queueWatch: DiagnosticQueueWatch?

    func context(container: AppContainer, selected: DiagnosticTask?) -> DiagnosticScope {
        let store = container.store
        if let queueWatch, queueWatch.store === store, queueWatch.taskID == selected?.id {
            return DiagnosticScope(container: container, selected: selected, queueWatch: queueWatch)
        }
        let watch = store.watchDiagnosticQueue(taskID: selected?.id)
        queueWatch = watch
        return DiagnosticScope(container: container, selected: selected, queueWatch: watch)
    }

    var busy: Bool { running || pending != nil }
    var canCancel: Bool { ticket != nil && running }
    var accessDenied: Bool { scope == nil && message != nil }

    func invalidate() {
        stop(.cleanup)
        scope = nil
        owner = nil
    }

    func expireSample(at now: ContinuousClock.Instant = .now) {
        guard let deadline = inspection?.deadline, now >= deadline else { return }
        inspection?.expire(at: now)
    }

    func current(_ id: UUID, scope: DiagnosticScope, container: AppContainer) -> Bool {
        !busy && id == inspection?.id && scope == self.scope && scope.canRead && valid(revision, container)
    }

    func cancel() {
        guard ticket != nil else { return }
        stop(.user)
    }

    private func stop(_ reason: DiagnosticFeedback.Stop) {
        let receipt = feedback.stop(reason)
        inspection = nil
        recheck = nil
        operation?.cancel()
        operation = nil
        if let ticket, let owner { revoke(ticket, on: owner, receipt: receipt) }
        ticket = nil
        pending = nil
        running = false
    }

    private func revoke(_ ticket: String, on session: any HostSession, receipt: UInt64? = nil) {
        // 断线后旧会话可能已经关闭，不能把撤销请求重放到新会话。
        Task { [weak self] in
            let success: Bool
            do {
                try await session.callVoid(HostMethod.agentDownloadDiagnosticsCancel, params: ["ticket": ticket])
                success = true
            } catch {
                success = false
            }
            guard let receipt, let self, owner === session else { return }
            feedback.acknowledge(receipt, success: success)
        }
    }

    private func valid(_ version: UInt64, _ container: AppContainer) -> Bool {
        !Task.isCancelled && revision == version && scope?.matches(container) == true && owner === container.session
    }

    func refresh(_ scope: DiagnosticScope, container: AppContainer) {
        let previous = self.scope
        let previousFinding = recheck ?? inspection?.recheckFinding
        invalidate()
        if let previous, let previousFinding, Self.canRecheck(previousFinding.code, from: previous, to: scope) {
            recheck = previousFinding
        }
        self.scope = scope
        guard scope.canRead, scope.matches(container) else { return }
        scope.queueWatch?.scheduled = false
        let session = container.session
        owner = session
        let version = revision
        running = true
        operation = Task {
            guard valid(version, container) else { return }
            do {
                let params = scope.selected.map { ["taskId": $0.id] } ?? [:]
                let result: DownloadDiagnosticReport = try await session.call(HostMethod.agentDownloadDiagnosticsSnapshot, params: params)
                guard valid(version, container) else { return }
                accept(result)
            } catch {
                guard valid(version, container) else { return }
                failure(error)
            }
        }
    }

    private func accept(_ result: DownloadDiagnosticReport) {
        running = false
        guard result.matches(taskID: scope?.selected?.id) else {
            feedback.message = L("mobileDownloadDiagFailed")
            return
        }
        inspection = DiagnosticInspection(result)
        scope?.queueWatch?.scheduled = result.findings.contains { $0.code == "scheduled" }
        if let previous = recheck {
            feedback.message = Self.recheckMessage(previous, in: result)
            if !Self.needsDirectoryCheck(previous.code) || result.findings.contains(where: {
                $0.code == "directoryOk" && $0.valid(task: result.taskId != nil)
            }) {
                recheck = nil
            }
        }
    }

    static func canRecheck(_ code: String, from previous: DiagnosticScope, to scope: DiagnosticScope) -> Bool {
        previous.hostID == scope.hostID && previous.generation == scope.generation &&
            previous.snapshot == scope.snapshot && previous.selected == scope.selected && scope.canRead &&
            previous.stage?.directory == scope.stage?.directory && previous.stage?.source == scope.stage?.source &&
            (!needsDirectoryCheck(code) ||
                (previous.config == scope.config && previous.environmentDirectory == scope.environmentDirectory))
    }

    private static func needsDirectoryCheck(_ code: String) -> Bool {
        code == "directoryFailed" || code == "directoryCleanup"
    }

    static func recheckMessage(_ previous: DownloadFinding, in report: DownloadDiagnosticReport) -> String {
        let code = previous.code
        let task = report.taskId != nil
        guard previous.valid(task: task) else { return L("diagPcUnverified") }
        let observations = report.findings.filter { $0.valid(task: task) }
        if let same = observations.first(where: { $0.code == code }) {
            return L(code == "httpStatus" && same.value != previous.value ? "diagPcResolved" : "diagPcStill")
        }
        let changed: Bool
        switch code {
        case "directoryFailed":
            changed = observations.contains { $0.code == "directoryOk" }
        case "hostOffline":
            changed = observations.contains { $0.code == "hostConnected" }
        case "noProgress", "writeStalled":
            changed = observations.contains { $0.code == "completed" || ($0.code == "writtenRate" && ($0.value ?? 0) > 0) }
        case "failed", "selectionPending", "queueStopped", "queued", "paused",
             "netDns", "netRefused", "netConnectTimeout", "netUnreachable", "netReset", "netTls", "netTimeout",
             "netInterrupted", "netStalled", "netConnect", "http401", "http403", "http404", "http407", "http429",
             "checksumMismatch", "ioFailure", "rangeFailure", "versionChanged":
            changed = observations.contains { $0.code == "downloading" || $0.code == "completed" }
        default:
            // A subsequent successful probe cannot verify removal of a previous test file.
            changed = false
        }
        return L(changed ? "diagPcResolved" : "diagPcUnverified")
    }

    private func failure(_ error: Error, planning: DiagnosticCheck? = nil) {
        running = false
        if let error = error as? HostError, error.code == .unauthorized {
            invalidate()
            feedback.message = L("mobileHostRepairNeeded")
        } else {
            if let error = error as? HostError, error.code == .unavailable, !error.retryable {
                inspection = nil
                recheck = nil
            }
            feedback.message = L(planning?.planFailureKey(error) ?? "mobileDownloadDiagFailed")
        }
    }

    nonisolated private struct PlanRequest: Encodable {
        let reportId: String
        let checks: [String]
    }

    func plan(_ check: DiagnosticCheck, container: AppContainer) {
        guard !busy, let session = owner, let report, report.offers(check), valid(revision, container) else { return }
        let version = feedback.begin()
        running = true
        operation = Task {
            guard valid(version, container) else { return }
            do {
                let request = PlanRequest(reportId: report.reportId, checks: [check.rawValue])
                let plan: DownloadDiagnosticPlan = try await session.call(HostMethod.agentDownloadDiagnosticsPlan, params: request)
                guard valid(version, container), plan.confirms(check) else {
                    revoke(plan.ticket, on: session)
                    if valid(version, container) {
                        stop(.cleanup)
                        feedback.message = L("mobileDownloadDiagFailed")
                    }
                    return
                }
                running = false
                pending = plan
                ticket = plan.ticket
                do { try await Task.sleep(for: .seconds(60)) } catch { return }
                if valid(version, container), pending != nil {
                    stop(.expired)
                }
            } catch {
                guard valid(version, container) else { return }
                failure(error, planning: check)
            }
        }
    }

    func run(_ plan: DownloadDiagnosticPlan, container: AppContainer) {
        guard !running, let session = owner, pending?.ticket == plan.ticket, valid(revision, container) else { return }
        let version = feedback.begin()
        operation?.cancel()
        pending = nil
        running = true
        recheck = recheck ?? inspection?.recheckFinding
        inspection = nil
        operation = Task {
            guard valid(version, container) else { return }
            do {
                let result: DownloadDiagnosticReport = try await session.call(HostMethod.agentDownloadDiagnosticsRun, params: ["ticket": plan.ticket])
                guard valid(version, container) else { return }
                ticket = nil
                accept(result)
            } catch {
                guard valid(version, container) else { return }
                stop(.cleanup)
                failure(error)
            }
        }
    }
}
