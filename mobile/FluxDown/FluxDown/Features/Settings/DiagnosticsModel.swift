import FluxDomain
import Foundation
import Observation

/// 手动环境工具与只读快照分开。每次运行与修复都必须由用户确认，不自动复测写入或网络。
/// 开始前核对完整的确认上下文；开始后只随主机会话切换或授权撤销失效。
@MainActor @Observable
final class DiagnosticsModel {
    private(set) var device: [MobileCheck] = []
    private(set) var checks: [DiagnosticCheckDto] = []
    private(set) var hostVersion: String?
    private(set) var platform: String?
    private(set) var environment: DaemonDiagnosticsDescribe?
    private(set) var isRunning = false
    private(set) var repairingTag: String?
    private(set) var lastRunAt: Date?
    private(set) var message: String?
    @ObservationIgnored private var revision: UInt64 = 0
    @ObservationIgnored private var operation: Task<Void, Never>?

    var isBusy: Bool { isRunning || repairingTag != nil }
    var issueCount: Int { MobileChecks.issueCount(device) + DiagnosticsLogic.issueCount(checks) }

    func clear() {
        revision &+= 1
        operation?.cancel()
        operation = nil
        device = []
        checks = []
        hostVersion = nil
        platform = nil
        environment = nil
        lastRunAt = nil
        repairingTag = nil
        message = nil
        isRunning = false
    }

    func run(container: AppContainer, scope: DiagnosticScope) {
        guard !isBusy, scope.matches(container), !container.isSwitching else { return }
        clear()
        let session = container.session
        let version = revision
        isRunning = true
        operation = Task {
            defer { if version == revision { isRunning = false } }
            guard !Task.isCancelled, scope.matches(container) else { return }
            let local = await MobileCheckRunner.run(container: container)
            guard !Task.isCancelled, version == revision, scope.sameSession(as: container) else { return }
            device = local
            lastRunAt = Date()
            guard scope.live else { return }
            do {
                let report: DiagnosticsReportDto = try await session.call(HostMethod.agentDiagnosticsRun)
                guard !Task.isCancelled, version == revision, scope.sameSession(as: container) else { return }
                checks = DiagnosticsLogic.visibleChecks(report.checks)
                if checks.isEmpty || !report.daemonConnected { message = L("downloadDiagUnknown") }
                hostVersion = report.appVersion
                platform = report.platform
                if report.daemonConnected {
                    let info: DaemonDiagnosticsDescribe? = try? await session.call(HostMethod.daemonDiagnosticsDescribe)
                    guard !Task.isCancelled, version == revision, scope.sameSession(as: container) else { return }
                    environment = info
                }
            } catch {
                guard !Task.isCancelled, version == revision, scope.sameSession(as: container) else { return }
                message = L("mobileDownloadDiagFailed")
            }
        }
    }

    func repair(_ check: DiagnosticCheckDto, tag: String, container: AppContainer, scope: DiagnosticScope) {
        guard !isBusy, scope.live, scope.matches(container), checks.contains(check),
              let repair = DiagnosticsLogic.repair(for: check, hasLabel: { L10n.shared.has($0) }) else { return }
        let session = container.session
        let version = revision
        repairingTag = tag
        operation = Task {
            defer { if version == revision { repairingTag = nil } }
            guard !Task.isCancelled, scope.matches(container) else { return }
            do {
                try await session.callVoid(HostMethod.agentDiagnosticsRepair, params: repair)
                guard !Task.isCancelled, version == revision, scope.sameSession(as: container) else { return }
                checks = []
                environment = nil
                message = L("mobileDownloadDiagRecheck")
            } catch {
                guard !Task.isCancelled, version == revision, scope.sameSession(as: container) else { return }
                let key = DiagnosticsLogic.repairErrorKey(reason: (error as? HostError)?.reason)
                message = key.map { L($0) } ?? L("mobileDownloadDiagFailed")
            }
        }
    }

    static func label(_ check: DiagnosticCheckDto) -> String {
        let key = DiagnosticsLogic.checkKey(check.id)
        return L10n.shared.has(key) ? L(key) : L("downloadDiagUnknown")
    }

    static func hintText(_ check: DiagnosticCheckDto) -> String? {
        guard !check.hint.isEmpty else { return nil }
        #if !FULL_FLAVOR
        switch check.hint {
        case "low_disk_space": return L("doctorHintCheckDisk")
        case "check_disk", "daemon_startup_failed", "dir_permission", "dir_permission_macos", "dir_read_only",
             "dir_missing", "dir_timeout", "restart_app", "enable_local_server", "check_firewall": break
        default: return nil
        }
        #endif
        let key = DiagnosticsLogic.hintKey(check.hint)
        return L10n.shared.has(key) ? L(key) : nil
    }
}
