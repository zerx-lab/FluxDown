import FluxDomain
import Foundation
import Testing

@testable import FluxDown

private final class GuidanceFixtureBundle: NSObject {}

private struct GuidanceCase: Decodable {
    let name: String
    let task: Bool
    let stale: Bool
    let findings: [DownloadFinding]
    let guide: String
    let action: String
    let alerts: [String]
    let limits: [String]
}

@MainActor
struct DownloadGuidanceTests {
    private func report(_ findings: [DownloadFinding], task: Bool = true) -> DownloadDiagnosticReport {
        DownloadDiagnosticReport(reportId: "same", taskId: task ? "a" : nil, findings: findings, checks: [])
    }

    @Test func sharedGuidanceCases() throws {
        let url = try #require(Bundle(for: GuidanceFixtureBundle.self).url(forResource: "download_guidance", withExtension: "json"))
        let cases = try JSONDecoder().decode([GuidanceCase].self, from: Data(contentsOf: url))
        for item in cases {
            let input = report(item.findings, task: item.task)
            let result = DownloadGuidance(report: input, stale: item.stale)
            #if !FULL_FLAVOR
            let restricted = ["connectedPeers", "btTrackerProxy", "btLimit", "seeding", "seedQueued"]
            if item.findings.contains(where: { restricted.contains($0.code) }) {
                #expect(!["peerZero", "peerIdle", "peerSeen", "peerMoving", "btUnknown", "seeding", "seedQueued"].contains(result.name), "\(item.name)")
                #expect(result.action == nil, "\(item.name)")
                #expect(result.limits.map(\.code) == item.limits.filter { $0 != "btLimit" }, "\(item.name)")
                #expect(result.alerts.map(\.code) == item.alerts, "\(item.name)")
                #expect(!restricted.contains { input.summary.contains($0) }, "\(item.name)")
                #expect(!restricted.contains { result.fact?.code == $0 }, "\(item.name)")
                continue
            }
            #endif
            #expect(result.name == item.guide, "\(item.name)")
            #expect((result.action?.rawValue ?? "") == item.action, "\(item.name)")
            #expect(result.alerts.map(\.code) == item.alerts, "\(item.name)")
            #expect(result.limits.map(\.code) == item.limits, "\(item.name)")
        }
    }

    @Test func expiredSampleDoesNotReplaceNewDeliveryOrSuppressWarnings() {
        let now = ContinuousClock.now
        let downloading = DownloadFinding(code: "downloading", level: "info", layer: "task", value: nil, action: nil)
        let idle = DownloadFinding(code: "noProgress", level: "info", layer: "protocol", value: nil, action: nil)
        let warning = DownloadFinding(code: "tlsIgnored", level: "warning", layer: "network", value: nil, action: "settings")
        let input = report([downloading, idle, warning])
        var original = DiagnosticInspection(input, now: now)
        var replacement = DiagnosticInspection(input, now: now.advanced(by: .seconds(10)))
        original.expire(at: now.advanced(by: .milliseconds(29_999)))
        #expect(original.guide.name == "noProgress")
        #expect(original.recheckFinding?.code == "noProgress")
        original.expire(at: now.advanced(by: .seconds(30)))
        #expect(original.guide.name == "stale")
        #expect(original.guide.alerts.map(\.code) == ["tlsIgnored"])
        #expect(original.recheckFinding?.code == "tlsIgnored")
        #expect(original.deadline == nil)
        #expect(original.id != replacement.id)
        replacement.expire(at: now.advanced(by: .seconds(30)))
        #expect(replacement.guide.name == "noProgress")
        replacement.expire(at: now.advanced(by: .seconds(600)))
        #expect(replacement.guide.name == "stale")
        #expect(DiagnosticInspection(report([downloading])).deadline == nil)
    }

    @Test func malformedOrUnrelatedControlsNeverBecomeActions() {
        let proxy = DownloadFinding(code: "http407", level: "error", layer: "network", value: 403, action: "settings")
        let queue = DownloadFinding(code: "queueStopped", level: "warning", layer: "policy", value: nil, action: "queue")
        let result = DownloadGuidance(report: report([proxy, queue]))
        #expect(result.name == "unknown")
        #expect(result.action == nil)
        #expect(result.alerts.map(\.code) == ["queueStopped"])
        let info = DownloadFinding(code: "selectionPending", level: "info", layer: "task", value: nil, action: "selection")
        #expect(DownloadGuidance(report: report([info])).action == nil)
        let host = DownloadFinding(code: "hostConnected", level: "ok", layer: "device", value: nil, action: nil)
        let mismatch = DownloadGuidance(report: report([host, queue], task: false))
        #expect(mismatch.name == "unknown")
        #expect(mismatch.alerts.isEmpty)
        #expect(mismatch.action == nil)
    }

    @Test func environmentToolsOutliveSettingsAndTaskChangesButNotAnotherSession() {
        var state = HostState()
        state.connection = .live
        let task = DownloadTask(taskId: "a", url: "https://host/a", fileName: "a", status: .downloading, createdAt: 7, queueId: "q")
        state.tasks = [task]
        func scope(host: String = "host", generation: UInt64 = 1, snapshot: UInt64 = 1) -> DiagnosticScope {
            DiagnosticScope(state: state, host: host, generation: generation, snapshot: snapshot, switching: false,
                            selected: DiagnosticTask(task, hostID: "host"))
        }
        let started = scope()
        state.tasks[0].status = .completed
        #expect(scope() != started)
        #expect(scope().sameSession(as: started))
        #expect(scope(snapshot: 2).sameSession(as: started))
        state.connection = .connecting
        #expect(scope().sameSession(as: started))
        #expect(!scope(generation: 2).sameSession(as: started))
        #expect(!scope(host: "other").sameSession(as: started))
    }

    @Test func selectionAndQueueMustStillBelongToTheOriginalTask() {
        var state = HostState()
        state.connection = .live
        state.info = HostInfo(serviceName: "host", serviceVersion: "1", protocolVersion: 1,
                              capabilities: [HostCapability.agentDownloadDiagnostics, HostCapability.agentGateway])
        let task = DownloadTask(taskId: "a", url: "https://host/a", fileName: "a", status: .pending, createdAt: 7, queueId: "q")
        state.tasks = [task]
        let first = SelectionRequest(requestId: "one", taskId: "a", kind: .hls([]), defaultChoice: .cancelled, deadlineUnixMs: 10_000)
        let second = SelectionRequest(requestId: "two", taskId: "b", kind: .hls([]), defaultChoice: .cancelled, deadlineUnixMs: 10_000)
        state.selections = [second, first]
        state.queues = [TaskQueue(queueId: "other", name: "same"), TaskQueue(queueId: "q", name: "same")]
        let scope = DiagnosticScope(state: state, host: "host", generation: 1, snapshot: 1, switching: false,
                                    selected: DiagnosticTask(task, hostID: "host"))
        func resolve(_ action: DownloadGuidance.Action, at time: TimeInterval = 9) -> DiagnosticDestination? {
            DiagnosticDestination.resolve(action, scope: scope, state: state, now: Date(timeIntervalSince1970: time))
        }
        #expect(resolve(.selection) == .selection(first))
        #expect(resolve(.selection, at: 10) == nil)
        state.selections = [second]
        #expect(resolve(.selection) == nil)
        #expect(resolve(.queue) == .queue("q"))
        let gateway = state.info
        state.info = HostInfo(serviceName: "host", serviceVersion: "1", protocolVersion: 1,
                              capabilities: [HostCapability.agentDownloadDiagnostics])
        #expect(resolve(.queue) == nil)
        state.info = gateway
        state.queues.removeLast()
        #expect(resolve(.queue) == nil)
        state.selections = [first]
        state.tasks[0].createdAt = 8
        #expect(resolve(.selection) == nil)
        #expect(resolve(.settings) == nil)
    }

    @Test func newDirectoryCheckDoesNotVerifyAnOldCleanup() {
        let cleanup = DownloadFinding(code: "directoryCleanup", level: "error", layer: "device", value: nil, action: nil)
        let ok = DownloadFinding(code: "directoryOk", level: "ok", layer: "device", value: nil, action: nil)
        #expect(DownloadDiagnostics.recheckMessage(cleanup, in: report([ok])) == L("diagPcUnverified"))
    }

    @Test func rateUnitsDoNotMultiplyQueueValuesInIntegerArithmetic() {
        #expect(DownloadGuidance.rate(999, queue: false) == "999 B/s")
        #expect(DownloadGuidance.rate(1024, queue: false) == "1 KiB/s")
        #expect(DownloadGuidance.rate(1024, queue: true) == "1 MiB/s")
        #expect(DownloadGuidance.rate(.max, queue: true).hasSuffix(" MiB/s"))
    }

    #if FULL_FLAVOR
    @Test func protocolConfigurationDoesNotProveZeroPeers() {
        let downloading = DownloadFinding(code: "downloading", level: "info", layer: "task", value: nil, action: nil)
        let idle = DownloadFinding(code: "noProgress", level: "info", layer: "protocol", value: nil, action: nil)
        let tracker = DownloadFinding(code: "btTrackerProxy", level: "info", layer: "network", value: nil, action: nil)
        let guide = DownloadGuidance(report: report([downloading, idle, tracker]))
        #expect(guide.name == "btUnknown")
        #expect(guide.fact?.code == "noProgress")
        #expect(guide.peers == nil)
    }
    #endif
}
