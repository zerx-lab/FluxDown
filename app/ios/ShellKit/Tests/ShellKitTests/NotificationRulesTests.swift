import Foundation
import Testing

@testable import ShellKit

private let now: Int64 = 1_760_000_000

private func task(
    _ id: String, _ status: TaskStatus, error: String = "", createdAt: Int64 = 0, completedAt: Int64 = 0
) -> CoreTask {
    CoreTask(id: id, fileName: "\(id).bin", status: status, errorMessage: error, createdAt: createdAt, completedAt: completedAt)
}

private func selection(_ id: String, _ kind: CoreSelection.Kind = .other) -> CoreSelection {
    CoreSelection(requestId: id, taskId: "t-\(id)", kind: kind)
}

private func event(_ id: String, _ kind: NotificationEvent.Kind = .completed) -> NotificationEvent {
    NotificationEvent(kind: kind, taskId: id, fileName: "\(id).bin", errorMessage: kind == .failed ? "err" : "")
}

/// 主机状态变化里哪些要通知。
struct NotificationDetectionTests {
    private func seeded(_ tasks: CoreTask..., selections: [CoreSelection] = []) -> HostProjection {
        var projection = HostProjection()
        let delta = projection.apply(.snapshot(CoreSnapshot(tasks: tasks, selections: selections)), now: now)
        // 首个快照不通知，只撤回正在传输的任务以前的结果。
        #expect(delta == NotificationDelta(outdatedTasks: tasks.filter(\.status.isActive).map(\.id)))
        return projection
    }

    @Test func firstSnapshotIsSilent() {
        var projection = seeded(
            task("a", .completed, completedAt: now), task("b", .failed, error: "boom", createdAt: now),
            selections: [selection("old")]
        )
        #expect(projection.apply(.task(task("a", .completed, completedAt: now)), now: now).isEmpty)
        #expect(projection.apply(.selectionPending(selection("old")), now: now).isEmpty)
    }

    @Test func transitionsNotifyOnce() {
        var projection = seeded(task("a", .downloading), task("b", .downloading))
        #expect(projection.apply(.task(task("a", .completed)), now: now).events == [event("a")])
        #expect(projection.apply(.task(task("a", .completed)), now: now).isEmpty)
        #expect(projection.apply(.task(task("b", .failed, error: "err")), now: now).events == [event("b", .failed)])
    }

    @Test func progressEventKeepsTheKnownFileName() {
        var projection = seeded(task("a", .downloading))
        let progress = CoreProgress(taskId: "a", status: .completed, downloaded: 10, total: 10)
        #expect(projection.apply(.progress(progress), now: now).events == [event("a")])
        // 随后的完整事件不重复通知。
        #expect(projection.apply(.task(task("a", .completed)), now: now).isEmpty)
    }

    @Test func downloadingAgainWithdrawsTheOldResultAndNotifiesAgain() {
        var projection = seeded(task("a", .completed))
        let restarted = projection.apply(.task(task("a", .pending)), now: now)
        #expect(restarted.outdatedTasks == ["a"])
        #expect(restarted.events.isEmpty)
        #expect(projection.apply(.task(task("a", .downloading)), now: now).events.isEmpty)
        #expect(projection.apply(.task(task("a", .completed)), now: now).events == [event("a")])
    }

    /// 断线期间任务在别处重试：重连后不知道它失败过，只要在传输就撤回旧通知。
    @Test func reconnectWithdrawsOldResultsOfRunningTasks() {
        var projection = seeded(task("a", .failed, error: "err"), task("b", .completed), task("c", .failed), task("d", .failed))
        _ = projection.apply(.stale, now: now)
        // 分页载入期间任务表不完整，等完整快照。
        #expect(projection.apply(.snapshot(CoreSnapshot(isLoading: true)), now: now).isEmpty)
        let restored = CoreSnapshot(tasks: [
            task("a", .downloading), task("b", .preparing), task("c", .failed), task("d", .pending),
        ])
        #expect(projection.apply(.snapshot(restored), now: now) == NotificationDelta(outdatedTasks: ["a", "b"]))
        // 重连时还在排队的，开始传输时撤回；已在传输的不重复撤回。
        #expect(projection.apply(.task(task("d", .downloading)), now: now) == NotificationDelta(outdatedTasks: ["d"]))
        #expect(projection.apply(.task(task("a", .downloading)), now: now).isEmpty)
    }

    @Test func deletionIsNotAFailure() {
        var projection = seeded(task("a", .downloading))
        #expect(projection.apply(.task(task("a", .failed, error: "deleted")), now: now).isEmpty)
    }

    /// 记录被删与重新开始是两回事：前者的完成通知可能要留下。
    @Test func removedRecordsAreToldApartFromOutdatedResults() {
        var projection = seeded(task("a", .completed), task("b", .failed), task("c", .completed), task("d", .downloading))
        #expect(projection.apply(.taskDeleted("a"), now: now) == NotificationDelta(removedTasks: ["a"]))
        #expect(
            projection.apply(.progress(failure("b", error: "deleted")), now: now) == NotificationDelta(removedTasks: ["b"])
        )
        // 重同步后才发现少了的任务。
        #expect(projection.apply(.snapshot(CoreSnapshot(tasks: [])), now: now) == NotificationDelta(removedTasks: ["c"]))
    }

    @Test func completionRemembersWhereTheFileIs() {
        var running = task("a", .downloading)
        running.saveDir = "/downloads"
        var projection = seeded(running)
        let progress = CoreProgress(taskId: "a", status: .completed, downloaded: 10, total: 10, fileName: "a (1).bin")
        let events = projection.apply(.progress(progress), now: now).events
        #expect(events == [
            NotificationEvent(kind: .completed, taskId: "a", fileName: "a (1).bin", saveDir: "/downloads"),
        ])
    }

    private func failure(_ id: String, error: String = "err") -> CoreProgress {
        CoreProgress(taskId: id, status: .failed, downloaded: 1, total: 10, errorMessage: error)
    }

    @Test func automaticRetriesStaySilentUntilTheHostGivesUp() {
        var projection = seeded(task("a", .downloading))
        for _ in 0..<3 {
            #expect(projection.apply(.progress(failure("a")), now: now).isEmpty)
            #expect(projection.apply(.stats(CoreStats(retryPending: 1)), now: now).isEmpty)
            let resumed = CoreProgress(taskId: "a", status: .preparing, downloaded: 1, total: 10)
            #expect(projection.apply(.progress(resumed), now: now).events.isEmpty)
        }
        #expect(projection.apply(.progress(failure("a")), now: now).isEmpty)
        #expect(projection.apply(.task(task("a", .failed, error: "err")), now: now).events == [event("a", .failed)])
        #expect(projection.apply(.task(task("a", .failed, error: "err")), now: now).isEmpty)
        // 迟到的进度不会让同一次失败再通知一遍。
        #expect(projection.apply(.progress(failure("a")), now: now).isEmpty)
        #expect(projection.apply(.task(task("a", .failed, error: "err")), now: now).isEmpty)
    }

    /// 重试起跑时主机先带着旧状态重发任务，随后才是「准备中」：靠撤回取消还在合批的失败。
    @Test func restartingWithdrawsAFailureRepeatedAtTheStartOfARetry() {
        var projection = seeded(task("a", .downloading))
        _ = projection.apply(.progress(failure("a")), now: now)
        _ = projection.apply(.task(task("a", .failed, error: "err")), now: now)
        let resumed = CoreProgress(taskId: "a", status: .preparing, downloaded: 1, total: 10)
        #expect(projection.apply(.progress(resumed), now: now).outdatedTasks == ["a"])
    }

    @Test func resyncTrustsFailuresOnlyWhenNothingAwaitsARetry() {
        var projection = seeded(task("a", .downloading))
        let failed = [task("a", .failed, error: "err"), task("old", .failed, error: "err", createdAt: now - 3600)]
        let waiting = CoreSnapshot(tasks: failed, stats: CoreStats(retryPending: 1))
        #expect(projection.apply(.snapshot(waiting), now: now).isEmpty)
        #expect(projection.apply(.snapshot(CoreSnapshot(tasks: failed)), now: now).events == [event("a", .failed)])
    }

    @Test func reconnectIsSilent() {
        var projection = seeded(task("a", .downloading))
        #expect(projection.apply(.stale, now: now).isEmpty)
        let restored = CoreSnapshot(tasks: [task("a", .completed, completedAt: now)], selections: [selection("r")])
        #expect(projection.apply(.snapshot(restored), now: now).isEmpty)
    }

    @Test func pagedLoadingIsSilentUntilComplete() {
        var projection = seeded(task("a", .downloading))
        #expect(projection.apply(.snapshot(CoreSnapshot(isLoading: true)), now: now).isEmpty)
        #expect(projection.apply(.snapshot(CoreSnapshot(tasks: [task("a", .completed)])), now: now).isEmpty)
    }

    @Test func resyncSkipsTasksThatWereAlreadyFinished() {
        var projection = seeded(task("a", .completed), task("b", .downloading))
        let resync = CoreSnapshot(tasks: [
            task("a", .completed), task("b", .downloading), task("old", .completed, completedAt: now - 3600),
        ])
        #expect(projection.apply(.snapshot(resync), now: now).isEmpty)
    }

    @Test func unseenFinishedTasksNotifyOnlyWhenRecent() {
        var projection = seeded()
        #expect(projection.apply(.task(task("quick", .completed, completedAt: now - 5)), now: now).events == [event("quick")])
        #expect(projection.apply(.task(task("old", .completed, completedAt: now - 3600)), now: now).isEmpty)
        #expect(projection.apply(.task(task("undated", .completed)), now: now).isEmpty)
        #expect(projection.apply(.task(task("oldFailure", .failed, error: "err", createdAt: now - 3600)), now: now).isEmpty)
    }

    @Test func selectionsAreRaisedOnceAndResolved() {
        var projection = seeded()
        #expect(projection.apply(.selectionPending(selection("r")), now: now).newSelections == [selection("r")])
        #expect(projection.apply(.selectionPending(selection("r")), now: now).isEmpty)
        #expect(projection.apply(.selectionResolved("r"), now: now).resolvedSelections == ["r"])
        #expect(projection.apply(.selectionResolved("r"), now: now).isEmpty)
    }
}

struct NotificationRemovalTests {
    @Test func cleaningTheRecordKeepsTheNotice() {
        #expect(!NotificationEvent.Kind.completed.isWithdrawnWithRecord(fileExists: true))
    }

    @Test func deletingTheFilesWithTheTaskWithdrawsTheNotice() {
        #expect(NotificationEvent.Kind.completed.isWithdrawnWithRecord(fileExists: false))
    }

    /// 例如文件在别的主机上。
    @Test func resultsThatCannotBeCheckedKeepTheNotice() {
        #expect(!NotificationEvent.Kind.completed.isWithdrawnWithRecord(fileExists: nil))
    }

    @Test(arguments: [true, false, nil]) func failureIsWithdrawnWithItsRecord(fileExists: Bool?) {
        #expect(NotificationEvent.Kind.failed.isWithdrawnWithRecord(fileExists: fileExists))
    }

    @Test func storedFileFollowsTheContainer() {
        let old = URL(filePath: "/containers/old/Documents", directoryHint: .isDirectory)
        let new = URL(filePath: "/containers/new/Documents", directoryHint: .isDirectory)
        let stored = NotificationFile.stored(old.appending(path: "影视/100% a.mp4"), documents: old)
        #expect(stored == "影视/100% a.mp4")
        #expect(
            NotificationFile.location(stored, documents: new).path(percentEncoded: false)
                == "/containers/new/Documents/影视/100% a.mp4"
        )
        // 名字只是开头相同的目录不算在文稿目录里。
        let outside = URL(filePath: "/containers/old/Documents2/a.bin")
        let absolute = NotificationFile.stored(outside, documents: old)
        #expect(NotificationFile.location(absolute, documents: new).path == outside.path)
    }
}

struct NotificationPolicyTests {
    private func policy(
        completion: Bool = true, failure: Bool = true, visible: Bool = false, current: Bool = true
    ) -> NotificationPolicy {
        NotificationPolicy(
            notifiesCompletion: completion, notifiesFailure: failure, isVisible: visible, isCurrentHost: current
        )
    }

    @Test func completionMovesIntoTheAppWhileVisible() {
        #expect(policy().route(.completed) == .system)
        #expect(policy(visible: true).route(.completed) == .inApp)
        #expect(policy(completion: false).route(.completed) == .none)
        #expect(policy(completion: false, visible: true).route(.completed) == .none)
    }

    @Test func failureAlwaysUsesTheSystem() {
        #expect(policy(visible: true).route(.failed) == .system)
        #expect(policy(failure: false).route(.failed) == .none)
    }

    @Test func visibleInterfaceOnlyCoversTheCurrentHost() {
        let request = selection("r")
        #expect(policy().notifies(request, includesTorrents: true))
        #expect(!policy(visible: true).notifies(request, includesTorrents: true))
        #expect(policy(visible: true, current: false).notifies(request, includesTorrents: true))
    }

    @Test func storeBuildIgnoresTorrentSelections() {
        #expect(!policy().notifies(selection("r", .torrent), includesTorrents: false))
        #expect(policy().notifies(selection("r", .torrent), includesTorrents: true))
        #expect(policy().notifies(selection("r", .fileExists(fileName: "a")), includesTorrents: false))
    }

    @Test(arguments: [true, false]) func pluginSelectionsAreLeftToTheHost(includesTorrents: Bool) {
        #expect(!policy().notifies(selection("r", .plugin), includesTorrents: includesTorrents))
        #expect(!policy(visible: true, current: false).notifies(selection("r", .plugin), includesTorrents: includesTorrents))
    }
}

struct NotificationContentTests {
    private let texts = ShellTexts(
        language: "en",
        table: [
            "downloadCompleted": "Done", "subtitleError": "Failed", "mobileNotifCompletedSummary": "{n} done",
            "mobileNotifSelectionBody": "Choose for {name}", "mobileNotifSelectionBodyGeneric": "Choose",
            "mobileNotifFileConflictBody": "{name} exists", "appFailRefused": "Refused ({status})",
            "appFailUnknown": "Unknown",
        ]
    )

    @Test func fewEventsStayIndividual() {
        #expect(NotificationBatch.plan([event("a"), event("b")]) == [.single(event("a")), .single(event("b"))])
        #expect(NotificationBatch.plan([]).isEmpty)
    }

    @Test func eachKindIsSummarizedOnItsOwn() {
        let events = [event("a"), event("x", .failed), event("b"), event("c"), event("y", .failed), event("d")]
        #expect(NotificationBatch.plan(events) == [
            .summary(kind: .completed, count: 4, names: ["a.bin", "b.bin", "c.bin"]),
            .single(event("x", .failed)), .single(event("y", .failed)),
        ])
    }

    @Test(arguments: [
        (CompletionActions.none, NotificationIDs.completed), (.open, NotificationIDs.completedOpen),
        (.openShare, NotificationIDs.completedOpenShare),
    ])
    func completionCategoryFollowsActions(actions: CompletionActions, category: String) {
        let spec = NotificationSpec.make(.single(event("a")), hostId: "h", texts: texts, includesPlugins: true) { _ in
            actions
        }
        #expect(spec.category == category)
        #expect(spec.title == "Done")
        #expect(spec.body == "a.bin")
        #expect(NotificationIntent.parse(action: nil, userInfo: spec.userInfo) == .openTask(taskId: "a", hostId: "h"))
        #expect(spec.file == nil)
    }

    @Test func completionCarriesItsFile() {
        let item = NotificationItem.single(event("a"))
        let spec = NotificationSpec.make(item, hostId: "h", texts: texts, includesPlugins: true, file: "a.bin") { _ in
            .openShare
        }
        #expect(spec.file == "a.bin")
        #expect(NotificationIntent.parse(action: nil, userInfo: spec.userInfo) == .openTask(taskId: "a", hostId: "h"))
    }

    private func failed(_ message: String, includesPlugins: Bool) -> NotificationSpec {
        let event = NotificationEvent(kind: .failed, taskId: "x", fileName: "x.bin", errorMessage: message)
        return NotificationSpec.make(.single(event), hostId: "h", texts: texts, includesPlugins: includesPlugins) { _ in
            .openShare
        }
    }

    @Test func failureExplainsTheReason() {
        let spec = failed("HTTP 403 Forbidden", includesPlugins: true)
        #expect(spec.title == "Failed")
        #expect(spec.body == "x.bin\nRefused (403)")
        #expect(spec.category == NotificationIDs.failed)
    }

    @Test(arguments: [
        "[插件] 分享链接已失效", "[解析插件] no result", "BT add torrent failed: bad info dictionary", "BT session unavailable",
    ])
    func storeBuildNeverShowsTheHostsWords(message: String) {
        #expect(failed(message, includesPlugins: false).body == "x.bin\nUnknown")
    }

    /// 没连上服务器的任务还没有文件名。
    @Test func summaryWritesOnlyKnownNames() {
        let body = { (names: [String]) in
            NotificationSpec.make(.summary(kind: .failed, count: 4, names: names), hostId: "h", texts: texts, includesPlugins: true) { _ in
                .openShare
            }.body
        }
        #expect(body(["", "", ""]) == "")
        #expect(body(["", "b.bin", ""]) == "b.bin…")
    }

    @Test func summaryOpensTheDownloadsOfItsHost() {
        let item = NotificationItem.summary(kind: .completed, count: 5, names: ["a", "b", "c"])
        let spec = NotificationSpec.make(item, hostId: "h", texts: texts, includesPlugins: true) { _ in .openShare }
        #expect(spec.title == "5 done")
        #expect(spec.body == "a, b, c…")
        #expect(NotificationIntent.parse(action: nil, userInfo: spec.userInfo) == .openDownloads(hostId: "h"))
    }

    @Test func selectionNamesTheTaskWhenKnown() {
        func body(_ request: CoreSelection, _ name: String?) -> String {
            NotificationSpec.selection(request, taskName: name, hostId: "h", texts: texts).body
        }
        #expect(body(selection("r"), "a.bin") == "Choose for a.bin")
        #expect(body(selection("r"), "") == "Choose")
        #expect(body(selection("r"), nil) == "Choose")
        #expect(body(selection("r", .fileExists(fileName: "b.zip")), nil) == "b.zip exists")
    }
}

struct NotificationIntentTests {
    private let request = NotificationSpec.selection(
        selection("r"), taskName: nil, hostId: "h", texts: ShellTexts(language: "en", table: [:])
    ).userInfo

    @Test func tapAndActions() {
        let task = ["task": "t", "host": "h"]
        #expect(NotificationIntent.parse(action: NotificationIDs.actionOpen, userInfo: task) == .openTask(taskId: "t", hostId: "h"))
        #expect(NotificationIntent.parse(action: NotificationIDs.actionShare, userInfo: task) == .shareTask(taskId: "t", hostId: "h"))
        #expect(NotificationIntent.parse(action: nil, userInfo: request) == .openSelection(requestId: "r", hostId: "h"))
        #expect(
            NotificationIntent.parse(action: NotificationIDs.actionUseDefault, userInfo: request)
                == .resolveDefault(requestId: "r", hostId: "h")
        )
        #expect(NotificationIntent.parse(action: "com.apple.UNNotificationDismissActionIdentifier", userInfo: task) == nil)
        #expect(NotificationIntent.parse(action: NotificationIDs.actionShare, userInfo: [:]) == nil)
        #expect(NotificationIntent.parse(action: nil, userInfo: [:]) == .openApp)
    }

    @Test func openTargetsMatchTheContract() {
        #expect(
            NotificationIntent.openTask(taskId: "t", hostId: "h").openTarget
                == ["target": "task", "hostId": "h", "taskId": "t"]
        )
        #expect(
            NotificationIntent.openSelection(requestId: "r", hostId: "h").openTarget
                == ["target": "selection", "hostId": "h", "requestId": "r"]
        )
        #expect(NotificationIntent.openDownloads(hostId: "h").openTarget == ["target": "downloads", "hostId": "h"])
        #expect(NotificationIntent.openApp.openTarget == nil)
    }
}
