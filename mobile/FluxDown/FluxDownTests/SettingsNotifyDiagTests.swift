import FluxDomain
import Foundation
import Testing
import UIKit
import UserNotifications
@testable import FluxDown

// MARK: - 完成 / 失败检测

@MainActor
struct NotificationTrackerTests {
    private static func task(
        _ id: String, _ status: TaskStatus, error: String = "", createdAt: Int64 = 0, completedAt: Int64 = 0
    ) -> DownloadTask {
        DownloadTask(
            taskId: id, url: "https://example.com/\(id)", fileName: "\(id).bin", status: status,
            errorMessage: error, createdAt: createdAt, completedAt: completedAt
        )
    }

    private static func selection(_ id: String) -> SelectionRequest {
        SelectionRequest(requestId: id, taskId: "t-\(id)", kind: .bt([], saveDir: ""), defaultChoice: .cancelled, deadlineUnixMs: 0)
    }

    private static let now: Int64 = 1_760_000_000

    private func ingest(
        _ tracker: inout NotificationTracker, host: String = "h", live: Bool = true,
        _ tasks: [DownloadTask], selections: [SelectionRequest] = []
    ) -> NotificationDelta {
        tracker.ingest(hostID: host, isLive: live, tasks: tasks, selections: selections, now: Self.now)
    }

    @Test func firstLiveSnapshotSeedsSilently() {
        var tracker = NotificationTracker()
        let delta = ingest(&tracker, [Self.task("a", .completed), Self.task("b", .failed, error: "boom"), Self.task("c", .downloading)])
        #expect(delta.isEmpty)
        // 播种后同一状态不会再触发。
        #expect(ingest(&tracker, [Self.task("a", .completed), Self.task("b", .failed, error: "boom"), Self.task("c", .downloading)]).isEmpty)
    }

    @Test func notConnectedSnapshotDoesNotSeed() {
        var tracker = NotificationTracker()
        // 连接中的空表不能当作基线，否则首个真实快照里的已完成任务会被当成新完成。
        #expect(ingest(&tracker, live: false, []).isEmpty)
        #expect(ingest(&tracker, [Self.task("a", .completed)]).isEmpty)
    }

    @Test func completionAndFailureTransitionsNotifyOnce() {
        var tracker = NotificationTracker()
        _ = ingest(&tracker, [Self.task("a", .downloading), Self.task("b", .downloading)])
        let delta = ingest(&tracker, [Self.task("a", .completed), Self.task("b", .failed, error: "timeout")])
        #expect(delta.events == [
            NotificationEvent(kind: .completed, taskId: "a", fileName: "a.bin"),
            NotificationEvent(kind: .failed, taskId: "b", fileName: "b.bin", diagnosticCreatedAt: 0),
        ])
        #expect(ingest(&tracker, [Self.task("a", .completed), Self.task("b", .failed, error: "timeout")]).isEmpty)
    }

    @Test func redownloadNotifiesAgain() {
        var tracker = NotificationTracker()
        _ = ingest(&tracker, [Self.task("a", .completed)])
        #expect(ingest(&tracker, [Self.task("a", .pending)]).isEmpty)
        #expect(ingest(&tracker, [Self.task("a", .completed)]).events.map(\.taskId) == ["a"])
    }

    @Test func deletedMarkerIsIgnored() {
        var tracker = NotificationTracker()
        _ = ingest(&tracker, [Self.task("a", .downloading)])
        #expect(ingest(&tracker, [Self.task("a", .failed, error: "deleted")]).isEmpty)
    }

    @Test func hostChangeAndReconnectReseedSilently() {
        var tracker = NotificationTracker()
        _ = ingest(&tracker, host: "one", [Self.task("a", .downloading)])
        // 换主机：新主机里已完成的任务不通知。
        #expect(ingest(&tracker, host: "two", [Self.task("a", .completed)]).isEmpty)
        #expect(ingest(&tracker, host: "two", [Self.task("a", .completed)]).isEmpty)
        // 断线重连后整表重新同步：断线期间完成的任务不通知。
        _ = ingest(&tracker, host: "two", [Self.task("b", .downloading)])
        #expect(ingest(&tracker, host: "two", live: false, []).isEmpty)
        #expect(ingest(&tracker, host: "two", [Self.task("b", .completed)]).isEmpty)
    }

    @Test func unseenTerminalTasksNotifyOnlyWhenFresh() {
        var tracker = NotificationTracker()
        _ = ingest(&tracker, [Self.task("seed", .downloading)])
        let fresh = Self.task("quick", .completed, completedAt: Self.now - 5)
        let old = Self.task("old", .completed, completedAt: Self.now - 3600)
        let unknownTime = Self.task("none", .completed)
        let failedFresh = Self.task("bad", .failed, error: "x", createdAt: Self.now - 2)
        let failedOld = Self.task("badOld", .failed, error: "x", createdAt: Self.now - 9999)
        let delta = ingest(&tracker, [Self.task("seed", .downloading), fresh, old, unknownTime, failedFresh, failedOld])
        #expect(delta.events.map(\.taskId) == ["quick", "bad"])
    }

    @Test func removedTasksAreForgotten() {
        var tracker = NotificationTracker()
        _ = ingest(&tracker, [Self.task("a", .completed), Self.task("b", .downloading)])
        _ = ingest(&tracker, [Self.task("b", .downloading)])
        // `a` 被删除后同 id 回来（status 已是 completed）按新任务处理：不新鲜 → 不通知。
        #expect(ingest(&tracker, [Self.task("a", .completed), Self.task("b", .downloading)]).isEmpty)
    }

    @Test func selectionRequestsAreTrackedAndResolved() {
        var tracker = NotificationTracker()
        // 播种时已挂起的请求不通知。
        #expect(ingest(&tracker, [], selections: [Self.selection("old")]).isEmpty)
        let gained = ingest(&tracker, [], selections: [Self.selection("old"), Self.selection("new")])
        #expect(gained.newSelections == ["new"])
        #expect(gained.resolvedSelections.isEmpty)
        let resolved = ingest(&tracker, [], selections: [Self.selection("new")])
        #expect(resolved.newSelections.isEmpty)
        #expect(resolved.resolvedSelections == ["old"])
    }
}

// MARK: - 合批 / 内容 / 点击意图

@MainActor
struct NotificationPlanTests {
    private func event(_ id: String, _ kind: NotificationEvent.Kind = .completed) -> NotificationEvent {
        NotificationEvent(kind: kind, taskId: id, fileName: "\(id).bin", diagnosticCreatedAt: kind == .failed ? 123 : nil)
    }

    @Test func fewEventsStayIndividual() {
        let items = NotificationBatch.plan([event("a"), event("b")])
        #expect(items == [.single(event("a")), .single(event("b"))])
    }

    @Test func threeCompletionsBecomeOneSummary() {
        let items = NotificationBatch.plan([event("a"), event("b"), event("c"), event("d")])
        #expect(items == [.summary(kind: .completed, count: 4, names: ["a.bin", "b.bin", "c.bin"])])
    }

    @Test func completionsAndFailuresSummarizeIndependently() {
        let events = [event("a"), event("b"), event("c"), event("x", .failed), event("y", .failed)]
        let items = NotificationBatch.plan(events)
        #expect(items == [
            .summary(kind: .completed, count: 3, names: ["a.bin", "b.bin", "c.bin"]),
            .single(event("x", .failed)),
            .single(event("y", .failed)),
        ])
    }

    @Test func completedSpecCategoryFollowsActionsAndShareability() {
        let single = NotificationItem.single(event("a"))
        let none = NotificationSpec.make(single, hostID: "local", actions: false) { _ in true }
        #expect(none.category == NotificationIDs.completed)
        let open = NotificationSpec.make(single, hostID: "local", actions: true) { _ in false }
        #expect(open.category == NotificationIDs.completedOpen)
        let share = NotificationSpec.make(single, hostID: "local", actions: true) { _ in true }
        #expect(share.category == NotificationIDs.completedOpenShare)
        #expect(share.threadID == "fluxdown.local.a")
        #expect(share.userInfo == [NotificationIDs.keyTask: "a", NotificationIDs.keyHost: "local"])
        #expect(share.body == "a.bin")
    }

    @Test func diagnosisNotificationKeepsTheOriginalHostAndTaskGeneration() {
        let item = NotificationItem.single(event("x", .failed))
        let spec = NotificationSpec.make(item, hostID: "h1", actions: true) { _ in true }
        #expect(spec.category == NotificationIDs.failedDiagnose)
        #expect(spec.body == "x.bin")
        #expect(spec.identifier == "fail.h1.x")
        #expect(NotificationIntent.parse(actionIdentifier: NotificationIDs.actionDiagnose, userInfo: spec.userInfo)
                == .diagnose(taskId: "x", hostID: "h1", createdAt: 123))
        let plain = NotificationSpec.make(item, hostID: "h1", actions: false) { _ in true }
        #expect(plain.category == NotificationIDs.failed)
        #expect(NotificationIntent.parse(actionIdentifier: NotificationIDs.actionDiagnose, userInfo: plain.userInfo) == nil)
        let hidden = NotificationEvent(kind: .failed, taskId: "y", fileName: "y.bin")
        let gated = NotificationSpec.make(.single(hidden), hostID: "h1", actions: true) { _ in true }
        #expect(gated.category == NotificationIDs.failed)
    }

    @Test func summarySpecHasNoTaskTarget() {
        let spec = NotificationSpec.make(
            .summary(kind: .completed, count: 5, names: ["a", "b", "c"]), hostID: "h", actions: true
        ) { _ in true }
        #expect(spec.userInfo == [NotificationIDs.keyHost: "h"])
        #expect(spec.category == NotificationIDs.completed)
        #expect(spec.body == "a, b, c…")
    }

    @Test func selectionSpecCarriesRequest() {
        let spec = NotificationSpec.selection(requestId: "r1", taskId: "t1", fileName: "", hostID: "h")
        #expect(spec.category == NotificationIDs.selection)
        #expect(spec.userInfo[NotificationIDs.keyRequest] == "r1")
        #expect(spec.identifier == "sel.h.r1")
    }

    @Test func fileConflictSpecNamesTheFileAndOffersRenameAsDefault() {
        let spec = NotificationSpec.fileConflict(requestId: "r1", taskId: "t1", fileName: "a.zip", hostID: "h")
        #expect(spec.category == NotificationIDs.fileConflict)
        #expect(spec.title == L("fileConflictTitle"))
        #expect(spec.body == L("mobileNotifFileConflictBody", ["name": "a.zip"]))
        #expect(spec.identifier == "sel.h.r1")
        #expect(spec.userInfo[NotificationIDs.keyRequest] == "r1")
        #expect(NotificationIntent.foregroundPresentation(category: NotificationIDs.fileConflict) == [.banner, .list, .sound])
    }

    @Test func intentParsing() {
        let task = [NotificationIDs.keyTask: "t", NotificationIDs.keyHost: "h"]
        let request = [NotificationIDs.keyRequest: "r", NotificationIDs.keyTask: "t", NotificationIDs.keyHost: "h"]
        let tap = UNNotificationDefaultActionIdentifier
        #expect(NotificationIntent.parse(actionIdentifier: tap, userInfo: task) == .openTask(taskId: "t", hostID: "h"))
        #expect(NotificationIntent.parse(actionIdentifier: NotificationIDs.actionOpen, userInfo: task) == .openTask(taskId: "t", hostID: "h"))
        #expect(NotificationIntent.parse(actionIdentifier: NotificationIDs.actionShare, userInfo: task) == .shareTask(taskId: "t", hostID: "h"))
        #expect(NotificationIntent.parse(actionIdentifier: tap, userInfo: request) == .openSelection(requestId: "r", hostID: "h"))
        #expect(NotificationIntent.parse(actionIdentifier: NotificationIDs.actionUseDefault, userInfo: request) == .resolveDefault(requestId: "r", hostID: "h"))
        #expect(NotificationIntent.parse(actionIdentifier: tap, userInfo: [NotificationIDs.keyHost: "h"]) == .openDownloads(hostID: "h"))
        #expect(NotificationIntent.parse(actionIdentifier: tap, userInfo: [:]) == .openDownloads(hostID: ""))
        #expect(NotificationIntent.parse(actionIdentifier: NotificationIDs.actionShare, userInfo: [:]) == nil)
        #expect(NotificationIntent.parse(actionIdentifier: UNNotificationDismissActionIdentifier, userInfo: task) == nil)
    }

    @Test func foregroundOnlyBannersFailuresAndSelections() {
        #expect(NotificationIntent.foregroundPresentation(category: NotificationIDs.completedOpen).isEmpty)
        #expect(NotificationIntent.foregroundPresentation(category: NotificationIDs.completed).isEmpty)
        #expect(NotificationIntent.foregroundPresentation(category: NotificationIDs.failed).contains(.banner))
        #expect(NotificationIntent.foregroundPresentation(category: NotificationIDs.selection).contains(.banner))
    }

    @Test func authorizationDelivery() {
        #expect(UNAuthorizationStatus.authorized.deliversNotifications)
        #expect(UNAuthorizationStatus.provisional.deliversNotifications)
        #expect(!UNAuthorizationStatus.denied.deliversNotifications)
        #expect(!UNAuthorizationStatus.notDetermined.deliversNotifications)
    }

    @Test func readoutReflectsPermissionAndSwitches() {
        func readout(_ status: UNAuthorizationStatus, _ complete: Bool, _ failure: Bool) -> String {
            NotifyPage.readout(authorization: status, notifyOnComplete: complete, notifyOnFailure: failure)
        }
        #expect(readout(.denied, true, true) == L("mobileNotifReadoutBlocked"))
        #expect(readout(.authorized, false, false) == L("mobileNotifReadoutOff"))
        #expect(readout(.authorized, true, false) == L("mobileNotifReadoutOn"))
        #expect(readout(.authorized, false, true) == L("mobileNotifReadoutFailuresOnly"))
        #expect(readout(.notDetermined, true, true) == L("mobileNotifReadoutNeedsPermission"))
        #expect(readout(.notDetermined, false, false) == L("mobileNotifReadoutOff"))
    }
}

// MARK: - 诊断

@MainActor
struct DiagnosticsLogicTests {
    @Test func camelMatchesWeb() {
        #expect(DiagnosticsLogic.camel("check_disk") == "CheckDisk")
        #expect(DiagnosticsLogic.camel("save_dir") == "SaveDir")
        #expect(DiagnosticsLogic.camel("refreshTrackers") == "RefreshTrackers")
        #expect(DiagnosticsLogic.checkKey("log_dir") == "doctorCheckLogDir")
        #expect(DiagnosticsLogic.hintKey("low_disk_space") == "doctorHintLowDiskSpace")
        #expect(DiagnosticsLogic.actionKey("fix_component") == "doctorActionFixComponent")
    }

    @Test func desktopOnlyChecksAreHidden() {
        let checks = ["nmh_binary", "url_protocol", "autostart", "notifications", "elevated_run", "save_dir", "daemon", "log_dir"]
            .map { DiagnosticCheckDto(id: $0) }
        #expect(DiagnosticsLogic.visibleChecks(checks).map(\.id) == ["save_dir", "daemon", "log_dir"])
    }

    @Test func repairHidesDesktopActionsAndUnlabelledOnes() {
        func check(_ action: String?) -> DiagnosticCheckDto {
            DiagnosticCheckDto(id: "x", repair: action.map { DiagnosticRepairParams(action: $0, target: "t") })
        }
        let labelled: (String) -> Bool = { _ in true }
        #if FULL_FLAVOR
        #expect(DiagnosticsLogic.repair(for: check("fix_component"), hasLabel: labelled)?.target == "t")
        #else
        for action in ["fix_component", "refreshTrackers", "refreshEd2kServers", "future_action"] {
            #expect(DiagnosticsLogic.repair(for: check(action), hasLabel: { _ in true }) == nil)
        }
        let remote = ["component", "plugin", "tracker", "disk_sleep", "save_dir"].map { DiagnosticCheckDto(id: $0) }
        #expect(DiagnosticsLogic.visibleChecks(remote).map(\.id) == ["save_dir"])
        #endif
        #expect(DiagnosticsLogic.repair(for: check("enable_service"), hasLabel: labelled) != nil)
        for hidden in ["open_log_dir", "openLogDir", "fix_dir_access", "open_settings", "reregister", "register", "test_notification"] {
            #expect(DiagnosticsLogic.repair(for: check(hidden), hasLabel: labelled) == nil)
        }
        #expect(DiagnosticsLogic.repair(for: check(nil), hasLabel: labelled) == nil)
        #expect(DiagnosticsLogic.repair(for: check("fix_component"), hasLabel: { _ in false }) == nil)
    }

    @Test func repairErrorReasons() {
        #expect(DiagnosticsLogic.repairErrorKey(reason: "elevationCancelled") == "doctorRepairCancelled")
        #expect(DiagnosticsLogic.repairErrorKey(reason: "elevationUnavailable") == "doctorRepairUnavailable")
        #expect(DiagnosticsLogic.repairErrorKey(reason: "runningElevated") == "doctorRepairRunningElevated")
        #expect(DiagnosticsLogic.repairErrorKey(reason: "repairIncomplete") == "doctorRepairIncomplete")
        #expect(DiagnosticsLogic.repairErrorKey(reason: "repairNotApplicable") == "doctorRepairNotApplicable")
        #expect(DiagnosticsLogic.repairErrorKey(reason: "other") == nil)
        #expect(DiagnosticsLogic.repairErrorKey(reason: nil) == nil)
    }

    @Test func issueCountIsWarnPlusError() {
        let checks = [
            DiagnosticCheckDto(id: "a", level: .ok), DiagnosticCheckDto(id: "b", level: .warn),
            DiagnosticCheckDto(id: "c", level: .error), DiagnosticCheckDto(id: "d", level: .info),
        ]
        #expect(DiagnosticsLogic.issueCount(checks) == 2)
    }

    @Test func exportIgnoresRawSummaryUnknownCodesAndIdentifiers() throws {
        let data = Data(#"""
        {"reportId":"user@host","taskId":"secret-id","checks":["directory"],"summary":"Bearer TOKEN https://private/",
         "findings":[
           {"layer":"network","code":"http403","level":"error","value":403,"detail":"Cookie: secret"},
           {"layer":"task","code":"failed\nToken","level":"ok","action":"retry"},
           {"layer":"task","code":"https://private/secret?token","level":"ok"},
           {"layer":"task","code":"queued","level":"warning","value":18446744073709551615}]}
        """#.utf8)
        let report = try JSONDecoder().decode(DownloadDiagnosticReport.self, from: data)
        #expect(report.summary == "http403\nqueued")
        #expect(report.findings[1].title == L("downloadDiagUnknown"))
        #expect(report.findings[2].severity != .ok)
        #expect(report.findings.last?.severity == .warn)
        #expect(!report.matches(taskID: nil))
        #expect(!report.matches(taskID: "other"))
        #expect(report.matches(taskID: "secret-id"))
    }

    @Test func exportCapsLinesAndFiltersByBuild() {
        let sample = DownloadFinding(code: "connectedPeers", level: "info", layer: "protocol", value: 3, action: nil)
        let ok = DownloadFinding(code: "hostConnected", level: "ok", layer: "device", value: nil, action: nil)
        let report = DownloadDiagnosticReport(reportId: "a", taskId: nil,
                                              findings: [sample] + Array(repeating: ok, count: 65), checks: [])
        #expect(report.summary.split(separator: "\n").count == 64)
        #expect(!report.summary.hasSuffix("\n"))
        #if FULL_FLAVOR
        #expect(report.summary.hasPrefix("connectedPeers\n"))
        #else
        #expect(!report.summary.contains("connectedPeers"))
        #expect(!sample.known)
        #endif
    }

    @Test func onlyDirectoryPlanningReportsAnInaccessibleFolder() {
        let inaccessible = HostError(.unavailable, reason: "saveDirUnavailable")
        #expect(DiagnosticCheck.directory.planFailureKey(inaccessible) == "diagDirectoryUnavailable")
        #expect(DiagnosticCheck.current.planFailureKey(inaccessible) == "mobileDownloadDiagFailed")
        #expect(DiagnosticCheck.directory.planFailureKey(HostError(.unavailable)) == "mobileDownloadDiagFailed")
        #expect(DiagnosticCheck.directory.planFailureKey(HostError(.conflict)) == "mobileDownloadDiagFailed")
    }

    @Test func plannedCheckMustBeExactlyTheRequestedRoute() {
        let target = #"\\nas\下载  目录\new"#
        let plan = DownloadDiagnosticPlan(ticket: "a", target: target, checks: ["current"])
        #expect(plan.confirms(.current))
        #expect(!plan.confirms(.direct))
        #expect(!DownloadDiagnosticPlan(ticket: "t", target: target, checks: ["current", "direct"]).confirms(.current))
        #expect(!DownloadDiagnosticPlan(ticket: "", target: target, checks: ["directory"]).confirms(.directory))
        #expect(!DownloadDiagnosticPlan(ticket: "t", target: "", checks: ["directory"]).confirms(.directory))
    }

    @Test func cleanupCannotReplaceFailureOrExpiryWithCancellation() {
        for success in [true, false] {
            var feedback = DiagnosticFeedback()
            let cleanup = feedback.stop(.cleanup)
            feedback.message = L("mobileDownloadDiagFailed")
            feedback.acknowledge(cleanup, success: success)
            #expect(feedback.message == L("mobileDownloadDiagFailed"))

            let expired = feedback.stop(.expired)
            feedback.acknowledge(expired, success: success)
            #expect(feedback.message == L("webDiagExpired"))
        }
    }

    @Test func cancellationReceiptBelongsOnlyToTheCancelledOperation() {
        for success in [true, false] {
            var feedback = DiagnosticFeedback()
            let first = feedback.stop(.user)
            #expect(feedback.message == L("webDiagUnverified"))
            feedback.acknowledge(first, success: success)
            #expect(feedback.message == L(success ? "webDiagCancelled" : "webDiagCancelFailed"))

            let delayed = feedback.stop(.user)
            feedback.begin()
            feedback.message = L("mobileDownloadDiagResolved")
            feedback.acknowledge(delayed, success: success)
            #expect(feedback.message == L("mobileDownloadDiagResolved"))
        }
    }

    @Test func remoteThrottleRoundTripRetiresScopesBeforeSamplePublication() {
        let store = HostStore(publishInterval: .seconds(3600))
        defer { store.flush() }
        let task = DownloadTask(taskId: "a", url: "https://host/file", fileName: "file", status: .downloading)
        store.apply(.event(.taskChanged(task)))
        let selected = DiagnosticTask(task, hostID: "NAS")
        func scope(_ task: DiagnosticTask?) -> DiagnosticScope {
            DiagnosticScope(state: store.state, host: "NAS", generation: 1, snapshot: store.controlGeneration,
                            switching: false, selected: task)
        }
        func stats(_ epoch: UInt64) {
            store.apply(.event(.runtimeStatsChanged(RuntimeStats(totalDownloadBps: 512, downloadPolicyEpoch: epoch))))
        }
        let initial = scope(selected)
        let environment = scope(nil)
        stats(0)
        #expect(initial == scope(selected))
        stats(1)
        let limited = scope(selected)
        #expect(environment != scope(nil))
        stats(2)
        #expect(initial != scope(selected))
        #expect(limited != scope(selected))
    }

    @Test func effectiveGameLimitInvalidatesScopeEvenAfterFastRevert() {
        let store = HostStore()
        func scope() -> DiagnosticScope {
            DiagnosticScope(state: store.state, host: "NAS", generation: 1, snapshot: store.controlGeneration,
                            switching: false, selected: nil, gameLimitGeneration: store.gameLimitGeneration)
        }
        func limit(_ value: String) {
            store.apply(.event(.sectionChanged(name: HostSection.agentGameMode, json: Data(value.utf8))))
        }
        let initial = scope()
        limit("0")
        #expect(initial == scope())
        limit("18446744073709551615")
        let limited = scope()
        #expect(initial != limited)
        limit("18446744073709551615")
        #expect(limited == scope())
        limit("18446744073709551614")
        limit("18446744073709551615")
        #expect(limited != scope())
        #expect(store.controlGeneration == 0)
    }

    @Test func coalescedQueueChangesInvalidateOnlyAffectedDiagnosticScopes() {
        let store = HostStore()
        let task = DownloadTask(taskId: "a", url: "https://host/file", fileName: "file", status: .pending, queueId: "q")
        store.apply(.event(.taskChanged(task)))
        let selected = DiagnosticTask(task, hostID: "NAS")
        let watch = store.watchDiagnosticQueue(taskID: task.taskId)
        func scope() -> DiagnosticScope {
            DiagnosticScope(state: store.state, host: "NAS", generation: 1, snapshot: store.controlGeneration,
                            switching: false, selected: selected, queueWatch: watch)
        }
        let original = scope()
        store.apply(.event(.queuesChanged([TaskQueue(queueId: "other", name: "Other", isRunning: false)])))
        #expect(original == scope())
        store.apply(.event(.queuesChanged([TaskQueue(queueId: "q", name: "Q")])))
        store.apply(.event(.queuesChanged([])))
        #expect(original != scope())
    }

    @Test func limiterRebindingRevokesConfirmationBeforeSamplesArePublished() {
        let store = HostStore(publishInterval: .seconds(3600))
        defer { store.flush() }
        let task = DownloadTask(taskId: "a", url: "https://host/file", fileName: "file", status: .downloading, queueId: "q")
        store.apply(.event(.taskChanged(task)))
        let selected = DiagnosticTask(task, hostID: "NAS")
        let watch = store.watchDiagnosticQueue(taskID: task.taskId)
        func scope() -> DiagnosticScope {
            DiagnosticScope(state: store.state, host: "NAS", generation: 1, snapshot: store.controlGeneration,
                            switching: false, selected: selected, queueWatch: watch)
        }
        func bind(_ id: String, sequence: UInt64) {
            store.apply(.event(.taskRuntimeChanged(TaskRuntime(
                taskId: task.taskId, sampleSequence: sequence, activeTransfers: 1, connectedPeers: nil,
                totalBytes: 100, segments: [], diagnosticLimiterQueueId: id
            ))))
        }
        let confirmation = scope()
        bind("q", sequence: 1)
        #expect(scope() == confirmation)
        bind("other", sequence: 2)
        bind("q", sequence: 3)
        #expect(scope() != confirmation)
    }

    @Test func unrelatedTaskCountsPreserveTaskAndEnvironmentConfirmations() {
        var state = HostState()
        state.connection = .live
        state.info = HostInfo(serviceName: "host", serviceVersion: "1", protocolVersion: 1,
                              capabilities: [HostCapability.agentDownloadDiagnostics])
        let task = DownloadTask(taskId: "a", url: "https://host/file", fileName: "file", status: .downloading)
        state.tasks = [task]
        let selected = DiagnosticTask(task, hostID: "NAS")
        func scope(_ selection: DiagnosticTask?) -> DiagnosticScope {
            DiagnosticScope(state: state, host: "NAS", generation: 1, snapshot: 1, switching: false, selected: selection)
        }
        state.stats.activeTasks = 2
        state.stats.pendingTasks = 1
        state.stats.retryPendingTasks = 1
        let original = scope(selected)
        let environment = scope(nil)
        state.stats.activeTasks = 1
        state.stats.pendingTasks = 0
        state.stats.retryPendingTasks = 0
        #expect(original == scope(selected))
        #expect(environment == scope(nil))
    }

    @Test func proxyEditorOutlivesConfigSavesButNotItsSessionOrTask() {
        var state = HostState()
        state.connection = .live
        state.info = HostInfo(serviceName: "host", serviceVersion: "1", protocolVersion: 1,
                              capabilities: [HostCapability.agentDownloadDiagnostics])
        let task = DownloadTask(taskId: "a", url: "https://host/file", fileName: "file", status: .failed, createdAt: 7)
        state.tasks = [task]
        let selected = DiagnosticTask(task, hostID: "NAS")
        func scope(generation: UInt64 = 1, snapshot: UInt64 = 1) -> DiagnosticScope {
            DiagnosticScope(state: state, host: "NAS", generation: generation, snapshot: snapshot,
                            switching: false, selected: selected)
        }
        let original = scope()
        let editor = DiagnosticsPage.GuideRoute(id: UUID(), scope: original, destination: .settings)
        let queue = DiagnosticsPage.GuideRoute(id: UUID(), scope: original, destination: .queue("q"))
        state.configRevision += 1
        #expect(original != scope())
        #expect(editor.keepsNetworkEditor(in: scope()))
        #expect(!queue.keepsNetworkEditor(in: scope()))
        state.configRevision += 1
        #expect(editor.keepsNetworkEditor(in: scope()))
        #expect(!editor.keepsNetworkEditor(in: scope(generation: 2)))
        #expect(!editor.keepsNetworkEditor(in: scope(snapshot: 2)))
        state.connection = .stale
        #expect(!editor.keepsNetworkEditor(in: scope()))
        state.connection = .live
        state.tasks[0].createdAt += 1
        #expect(!editor.keepsNetworkEditor(in: scope()))
    }

    @Test func directoryRecheckCannotCrossTaskOrEnvironmentPaths() {
        var state = HostState()
        state.connection = .live
        state.info = HostInfo(serviceName: "host", serviceVersion: "1", protocolVersion: 1,
                              capabilities: [HostCapability.agentDownloadDiagnostics])
        let task = DownloadTask(taskId: "a", url: "https://host/file", fileName: "file",
                                saveDir: "/NAS/文  é", status: .downloading)
        state.tasks = [task]
        let selected = DiagnosticTask(task, hostID: "NAS")
        func scope(_ selection: DiagnosticTask?) -> DiagnosticScope {
            DiagnosticScope(state: state, host: "NAS", generation: 1, snapshot: 1, switching: false, selected: selection)
        }
        let original = scope(selected)
        state.tasks[0].downloadedBytes = 1024
        #expect(DownloadDiagnostics.canRecheck("directoryFailed", from: original, to: scope(selected)))
        for path in ["/NAS/文  e\u{301}", "/NAS/文 é", #"\\nas\下载  目录"#] {
            state.tasks[0].saveDir = path
            #expect(original != scope(selected))
            #expect(!DownloadDiagnostics.canRecheck("directoryFailed", from: original, to: scope(selected)))
        }
        state.stats.saveDir = "/disk/a"
        let environment = scope(nil)
        state.stats.saveDir = "/disk/b"
        #expect(!DownloadDiagnostics.canRecheck("directoryFailed", from: environment, to: scope(nil)))
        #expect(!DownloadDiagnostics.canRecheck("directoryCleanup", from: environment, to: scope(nil)))
    }

    @Test func scopeRejectsResyncAndRecreationButNotSpeedSamples() {
        let task = DownloadTask(taskId: "a", url: "https://host/signed", fileName: "same", status: .pending, createdAt: 12)
        let selected = DiagnosticTask(task, hostID: "NAS")
        var state = HostState()
        state.connection = .live
        state.tasks = [task]
        func context(_ generation: UInt64 = 1, snapshot: UInt64 = 1, host: String = "NAS") -> DiagnosticScope {
            DiagnosticScope(state: state, host: host, generation: generation, snapshot: snapshot, switching: false, selected: selected)
        }
        #expect(!context().canRead)
        state.info = HostInfo(serviceName: "host", serviceVersion: "1", protocolVersion: 1,
                              capabilities: [HostCapability.agentDownloadDiagnostics])
        let initial = context()
        #expect(initial.canRead)
        #expect(initial != context(2))
        #expect(initial != context(snapshot: 2))
        #expect(!context(host: "phone").canRead)
        state.tasks[0].downloadedBytes = 1
        state.speeds["a"] = LiveSpeed(down: 1000, up: 0)
        #expect(initial == context())
        state.tasks[0].autoRoute = "direct"
        #expect(initial != context())
        state.tasks[0] = task
        state.tasks[0].status = .downloading
        #expect(initial != context())
        state.tasks[0] = task
        state.configRevision += 1
        #expect(initial != context())
        state.configRevision = 0
        state.selections = [SelectionRequest(requestId: "pending", taskId: "a", kind: .hls([]),
                                             defaultChoice: .cancelled, deadlineUnixMs: 0)]
        #expect(initial != context())
        state.tasksLoading = true
        #expect(!context().canRead)
        state.tasksLoading = false
        state.tasks[0].createdAt += 1
        #expect(!context().canRead)
        state.tasks = [task]
        state.connection = .stale
        #expect(!context().canRead)
        state.connection = .live
        state.tasks = []
        #expect(!context().canRead)
    }

    @Test func titleNeverUsesSourceAndKeepsLongUnicodeNamesIntact() {
        let long = String(repeating: "文  A\u{301} ", count: 120) + ".tar.gz"
        var task = DownloadTask(taskId: "a", url: "https://host?signed", fileName: long, status: .failed)
        #expect(DiagnosticTask.title(task) == long)
        for name in ["", "https://host/?token=secret", #"D:\下载  目录\file.bin"#, "MAGNET:?xt=secret"] {
            task.fileName = name
            #expect(DiagnosticTask.title(task) == L("searchGroupTasks"))
        }
        #if !FULL_FLAVOR
        for source in ["MAGNET:?xt=secret", "ED2K://file", "torrent-file://x", "plugin://private", "component://x"] {
            task.url = source
            #expect(!DiagnosticTask.allowed(task))
        }
        task.url = "https://public"
        task.originUrl = "magnet:?secret"
        #expect(!DiagnosticTask.allowed(task))
        #endif
    }

    @Test func taskConflictNeverFallsBackToAnotherPendingFile() {
        func conflict(_ request: String, task: String) -> SelectionRequest {
            SelectionRequest(requestId: request, taskId: task,
                             kind: .fileExists(FileConflict(fileName: "same.bin", saveDir: "/d",
                                                            renamePreview: "same (1).bin", actions: [.rename, .overwrite])),
                             defaultChoice: .fileExists(action: .rename), deadlineUnixMs: 1000)
        }
        let selected = conflict("r1", task: "a")
        let other = conflict("r2", task: "b")
        let replacement = conflict("r3", task: "a")
        let reused = conflict("r1", task: "b")
        let all = [other, selected, replacement]
        #expect(FileConflictSheet.requests(in: all, focused: nil) == all)
        #expect(FileConflictSheet.requests(in: all, focused: selected) == [selected])
        #expect(FileConflictSheet.requests(in: [other, replacement, reused], focused: selected).isEmpty)
        #expect(FileConflictSheet.requests(in: [], focused: selected).isEmpty)
    }

    @Test func httpRecheckRequiresMatchingConcreteStatusAndUsesTheNewBaseline() throws {
        func report(_ status: UInt64?, code: String = "httpStatus", level: String = "error") -> DownloadDiagnosticReport {
            let finding = DownloadFinding(code: code, level: level, layer: "task", value: status, action: nil)
            return DownloadDiagnosticReport(reportId: "a", taskId: "t", findings: [finding], checks: [])
        }
        let first = try #require(DiagnosticInspection(report(500)).recheckFinding)
        let second = report(503)
        #expect(DownloadDiagnostics.recheckMessage(first, in: report(500)) == L("diagPcStill"))
        #expect(DownloadDiagnostics.recheckMessage(first, in: second) == L("diagPcResolved"))
        let next = try #require(DiagnosticInspection(second).recheckFinding)
        #expect(DownloadDiagnostics.recheckMessage(next, in: report(503)) == L("diagPcStill"))
        #expect(DownloadDiagnostics.recheckMessage(first, in: report(nil)) == L("diagPcUnverified"))
        #expect(DownloadDiagnostics.recheckMessage(first, in: report(503, level: "ok")) == L("diagPcUnverified"))
        #expect(DownloadDiagnostics.recheckMessage(first, in: report(nil, code: "completed", level: "ok")) == L("diagPcUnverified"))
        for value in [nil, 399, 600, UInt64.max] {
            let invalid = try #require(report(value).findings.first)
            #expect(DownloadDiagnostics.recheckMessage(invalid, in: report(value)) == L("diagPcUnverified"))
        }
        let position = try #require(report(3, code: "queuePosition").findings.first)
        #expect(DownloadDiagnostics.recheckMessage(position, in: report(2, code: "queuePosition")) == L("diagPcUnverified"))
    }

    @Test func directoryRecoveryRequiresAConfirmedSuccessfulWrite() {
        func check(_ code: String, level: String = "ok") -> String {
            let finding = DownloadFinding(code: code, level: level, layer: "device", value: nil, action: nil)
            let report = DownloadDiagnosticReport(reportId: "a", taskId: "t", findings: [finding], checks: ["directory"])
            let previous = DownloadFinding(code: "directoryFailed", level: "error", layer: "device", value: nil, action: nil)
            return DownloadDiagnostics.recheckMessage(previous, in: report)
        }
        #expect(check("hostConnected") == L("diagPcUnverified"))
        #expect(check("diskFree") == L("diagPcUnverified"))
        #expect(check("completed") == L("diagPcUnverified"))
        #expect(check("directoryOk", level: "unknown") == L("diagPcUnverified"))
        #expect(check("directoryFailed", level: "error") == L("diagPcStill"))
        #expect(check("directoryOk") == L("diagPcResolved"))
    }

    @Test func aSuccessfulRetryAloneIsNotProofOfProgress() {
        func outcome(_ code: String) -> String {
            let level = code == "failed" || code == "taskMissing" ? "error" : "info"
            let finding = DownloadFinding(code: code, level: level, layer: "task", value: nil, action: nil)
            let report = DownloadDiagnosticReport(reportId: "a", taskId: "t", findings: [finding], checks: [])
            let previous = DownloadFinding(code: "failed", level: "error", layer: "task", value: nil, action: nil)
            return DownloadDiagnostics.recheckMessage(previous, in: report)
        }
        #expect(outcome("failed") == L("diagPcStill"))
        #expect(outcome("taskMissing") == L("diagPcUnverified"))
        #expect(outcome("queued") == L("diagPcUnverified"))
        #expect(outcome("downloading") == L("diagPcResolved"))
    }
}

// MARK: - 设备检查级别

@MainActor
struct MobileChecksTests {
    @Test func notificationLevels() {
        #expect(MobileChecks.notifications(.authorized).level == .ok)
        #expect(MobileChecks.notifications(.provisional).level == .info)
        #expect(MobileChecks.notifications(.notDetermined).level == .info)
        #expect(!MobileChecks.notifications(.notDetermined).canOpenSettings)
        let denied = MobileChecks.notifications(.denied)
        #expect(denied.level == .warn)
        #expect(denied.canOpenSettings)
        #expect(!denied.hint.isEmpty)
    }

    @Test func backgroundLevels() {
        #expect(MobileChecks.background(refresh: .available, lowPower: false, continueInBackground: true).level == .ok)
        #expect(MobileChecks.background(refresh: .available, lowPower: true, continueInBackground: true).level == .warn)
        #expect(MobileChecks.background(refresh: .denied, lowPower: false, continueInBackground: true).level == .warn)
        // 关闭「离开 App 时继续下载」时，后台刷新状态无关紧要，只提示 info。
        #expect(MobileChecks.background(refresh: .denied, lowPower: false, continueInBackground: false).level == .info)
        #expect(MobileChecks.background(refresh: .restricted, lowPower: false, continueInBackground: true).level == .warn)
    }

    @Test func storageLevels() {
        #expect(MobileChecks.storage(writable: false, freeBytes: 10 << 30).level == .error)
        #expect(MobileChecks.storage(writable: true, freeBytes: nil).level == .info)
        #expect(MobileChecks.storage(writable: true, freeBytes: 50 << 20).level == .error)
        #expect(MobileChecks.storage(writable: true, freeBytes: 500 << 20).level == .warn)
        #expect(MobileChecks.storage(writable: true, freeBytes: 5 << 30).level == .ok)
    }

    #if FULL_FLAVOR
    @Test func linkLevelsFollowInfoPlistDeclarations() {
        let all: Set<String> = ["magnet", "ed2k", "fluxdown"]
        #expect(MobileChecks.links(declaredSchemes: all, torrentDeclared: true, handlers: [:]).level == .ok)
        #expect(MobileChecks.links(declaredSchemes: all, torrentDeclared: false, handlers: [:]).level == .info)
        #expect(MobileChecks.links(declaredSchemes: ["magnet"], torrentDeclared: true, handlers: [:]).level == .warn)
        // 可查询的 scheme：声明了但没有任何 App 能打开 → 警告。
        #expect(MobileChecks.links(declaredSchemes: all, torrentDeclared: true, handlers: ["magnet": false]).level == .warn)
        #expect(MobileChecks.links(declaredSchemes: all, torrentDeclared: true, handlers: ["magnet": true, "ed2k": true]).level == .ok)
    }

    @Test func infoPlistParsing() {
        let info: [String: Any] = [
            "CFBundleURLTypes": [["CFBundleURLSchemes": ["Magnet", "ed2k"]], ["CFBundleURLSchemes": ["fluxdown"]]],
            "CFBundleDocumentTypes": [["CFBundleTypeExtensions": ["TORRENT"]]],
            "LSApplicationQueriesSchemes": ["magnet"],
        ]
        #expect(MobileChecks.declaredURLSchemes(in: info) == ["magnet", "ed2k", "fluxdown"])
        #expect(MobileChecks.declaresTorrentDocument(in: info))
        #expect(MobileChecks.queryableSchemes(in: info) == ["magnet"])
        let byType: [String: Any] = ["CFBundleDocumentTypes": [["LSItemContentTypes": ["org.bittorrent.torrent"]]]]
        #expect(MobileChecks.declaresTorrentDocument(in: byType))
        #expect(!MobileChecks.declaresTorrentDocument(in: [:]))
        #expect(MobileChecks.declaredURLSchemes(in: [:]).isEmpty)
    }
    #endif

    @Test func networkLevels() {
        func snapshot(
            _ reachability: MobileNetworkSnapshot.Reachability = .satisfied, _ interface: MobileNetworkSnapshot.Interface = .wifi,
            expensive: Bool = false, constrained: Bool = false
        ) -> MobileNetworkSnapshot {
            MobileNetworkSnapshot(
                reachability: reachability, interface: interface, isExpensive: expensive, isConstrained: constrained,
                supportsIPv4: true, supportsIPv6: true
            )
        }
        #expect(MobileChecks.network(nil).level == .info)
        #expect(MobileChecks.network(snapshot(.unsatisfied, .none)).level == .error)
        #expect(MobileChecks.network(snapshot()).level == .ok)
        #expect(MobileChecks.network(snapshot(.satisfied, .cellular, expensive: true)).level == .info)
        let lowData = MobileChecks.network(snapshot(.satisfied, .wifi, expensive: true, constrained: true))
        #expect(lowData.level == .warn)
        #expect(lowData.canOpenSettings)
        #expect(MobileChecks.network(snapshot()).detail.contains("IPv4 + IPv6"))
    }

    @Test func engineLevels() {
        let info = HostInfo(serviceName: "n", serviceVersion: "1.4.0", protocolVersion: 7, capabilities: [])
        #expect(MobileChecks.engine(connection: .live, info: info, failureText: nil).level == .ok)
        #expect(MobileChecks.engine(connection: .connecting, info: nil, failureText: nil).level == .info)
        #expect(MobileChecks.engine(connection: .stale, info: info, failureText: nil).level == .warn)
        let failed = MobileChecks.engine(connection: .failed(HostError(.unavailable)), info: nil, failureText: "no route")
        #expect(failed.level == .error)
        #expect(failed.detail == "no route")
    }

    @Test func worstLevelOrdering() {
        #expect(MobileChecks.worst([.ok, .info, .warn]) == .warn)
        #expect(MobileChecks.worst([.ok, .error, .warn]) == .error)
        #expect(MobileChecks.worst([.ok, .info]) == .info)
        #expect(MobileChecks.worst([]) == .ok)
        let checks = [
            MobileCheck(id: .storage, level: .warn, detail: ""), MobileCheck(id: .network, level: .error, detail: ""),
            MobileCheck(id: .engine, level: .ok, detail: ""),
        ]
        #expect(MobileChecks.issueCount(checks) == 2)
    }
}

// MARK: - 日志导出地址

@MainActor
struct LogExportURLTests {
    @Test func exportURLNormalizesEndpoint() {
        func url(_ endpoint: String) -> String? { LogExportHTTP.exportURL(endpoint: endpoint)?.absoluteString }
        #expect(url("http://nas.local:17800") == "http://nas.local:17800/api/web/logs/export")
        #expect(url("ws://nas.local:17800/rpc") == "http://nas.local:17800/api/web/logs/export")
        #expect(url("wss://dl.example.com/") == "https://dl.example.com/api/web/logs/export")
        #expect(url("https://example.com/fluxdown/rpc/") == "https://example.com/fluxdown/api/web/logs/export")
        #expect(url("192.168.1.5:17800") == "http://192.168.1.5:17800/api/web/logs/export")
        #expect(url("  https://h.example?x=1#frag ") == "https://h.example/api/web/logs/export")
        #expect(url("ftp://x") == nil)
        #expect(url("") == nil)
    }
}
