import ShellKit
import UIKit
import UserNotifications
import os

/// 系统通知（CONTRACT §3.8）：下载完成、失败、等待选择，以及用户对通知的响应。
///
/// 观察当前主机与本机；两者是同一台时只有一个连接，因此只通知一次。
/// 从不自行弹出授权框：没有授权就不发，授权由界面经 `permission.request` 申请。
final class NotifyDomain: NSObject, ShellDomain {
    private static let log = ShellLog.logger("notifications")

    private let shell: Shell
    private let center = UNUserNotificationCenter.current()
    /// 等待合批的事件，按主机分开。有键 = 该主机的去抖窗口正在计时。
    private var batches: [String: [NotificationEvent]] = [:]
    /// 通知类别的按钮文字所用的语言。
    private var categoryLanguage: String?
    /// 点了通知上的「分享」，等应用到前台再弹面板。
    private var pendingShare: (taskId: String, hostId: String, file: String?)?

    /// 应用启动完成前创建：冷启动由通知拉起时，系统随后就把响应交给代理。
    init(_ shell: Shell) {
        self.shell = shell
        super.init()
        center.delegate = self
        registerCategories()
        shell.prefs.changed.observe { [unowned self] _ in registerCategories() }
        shell.links.changed.observe { [unowned self] change in hostDidChange(change) }
        shell.lifecycle.changed.observe { [unowned self] _ in presentShare() }
    }

    func register(_ calls: CallTable) {
        calls.on(.notifyTest) { [unowned self] _ in
            ["delivered": .bool(await post(.test(texts: shell.texts)))]
        }
    }

    // MARK: - 类别

    private func registerCategories() {
        let texts = shell.texts
        guard texts.language != categoryLanguage else { return }
        categoryLanguage = texts.language

        let open = UNNotificationAction(
            identifier: NotificationIDs.actionOpen, title: texts(.mobileNotifActionOpen), options: [.foreground]
        )
        let share = UNNotificationAction(
            identifier: NotificationIDs.actionShare, title: texts(.mobileNotifActionShare), options: [.foreground]
        )
        let useDefault = UNNotificationAction(
            identifier: NotificationIDs.actionUseDefault, title: texts(.mobileNotifActionUseDefault)
        )
        // 文件已存在时默认答复恒为重命名，按钮直接写明。
        let rename = UNNotificationAction(
            identifier: NotificationIDs.actionUseDefault, title: texts(.fileExistsRename)
        )
        let categories: [(String, [UNNotificationAction])] = [
            (NotificationIDs.completed, []),
            (NotificationIDs.completedOpen, [open]),
            (NotificationIDs.completedOpenShare, [open, share]),
            (NotificationIDs.failed, []),
            (NotificationIDs.selection, [useDefault]),
            (NotificationIDs.fileConflict, [rename]),
        ]
        center.setNotificationCategories(
            Set(categories.map { UNNotificationCategory(identifier: $0, actions: $1, intentIdentifiers: []) })
        )
    }

    // MARK: - 主机状态变化

    private func hostDidChange(_ change: HostChange) {
        let delta = change.notifications
        guard !delta.isEmpty else { return }
        let link = change.link
        withdraw(delta.resolvedSelections, hostId: link.hostId)
        discardResults(of: delta.outdatedTasks, hostId: link.hostId)
        recordsWereRemoved(delta.removedTasks, hostId: link.hostId)

        let policy = NotificationPolicy(
            notifiesCompletion: link.projection.bool("download.notify_on_complete", default: true),
            notifiesFailure: shell.prefs.current.notifiesFailure,
            isVisible: shell.interfaces.isVisible,
            isCurrentHost: link.hostId == shell.hosts.roster.currentId
        )
        for event in delta.events {
            switch policy.route(event.kind) {
            case .none: break
            case .inApp: sendCompleted(event, hostId: link.hostId)
            case .system: enqueue(event, hostId: link.hostId)
            }
        }
        for request in delta.newSelections where policy.notifies(request, includesTorrents: !AppInfo.isStore) {
            Task { await postSelection(request, link) }
        }
    }

    /// 只发给看得见的窗口：后台窗口积着的提示，等它回到前台时已经过时。
    private func sendCompleted(_ event: NotificationEvent, hostId: String) {
        let data: JSONValue = [
            "hostId": .string(hostId), "taskId": .string(event.taskId), "fileName": .string(event.fileName),
        ]
        for interface in shell.interfaces.all where interface.isVisible { interface.send(.notifyCompleted, data) }
    }

    // MARK: - 完成与失败

    /// 撤回这些任务的完成与失败通知，还在合批的也不再发。
    ///
    /// 自动重试起跑时，主机会带着旧的失败状态再发一次任务，紧接着才是「准备中」：那次误报也在这里取消。
    private func discardResults(of taskIds: [String], hostId: String) {
        guard !taskIds.isEmpty else { return }
        batches[hostId]?.removeAll { taskIds.contains($0.taskId) }
        remove(taskIds.flatMap { id in
            NotificationEvent.Kind.allCases.map { NotificationSpec.resultIdentifier($0, taskId: id, hostId: hostId) }
        })
    }

    /// 任务记录被删除：用户删的，或按设置自动清理。引擎先删文件再发出删除事件，这时查文件就知道是哪一种。
    private func recordsWereRemoved(_ taskIds: [String], hostId: String) {
        guard !taskIds.isEmpty else { return }
        let ids = Set(taskIds)
        batches[hostId]?.removeAll {
            $0.kind.isWithdrawnWithRecord(fileExists: nil) && ids.contains($0.taskId)
        }
        remove(taskIds.map { NotificationSpec.resultIdentifier(.failed, taskId: $0, hostId: hostId) })
        // 别的主机上的文件无从判断，完成通知保留。
        guard hostId == HostRoster.localId else { return }
        Task { await discardCompletionsWithoutFile(ids) }
    }

    private func discardCompletionsWithoutFile(_ taskIds: Set<String>) async {
        let hostId = HostRoster.localId
        for event in batches[hostId] ?? [] where event.kind == .completed && taskIds.contains(event.taskId) {
            guard let file = Self.location(of: event), await !Self.inspect(file).exists else { continue }
            batches[hostId]?.removeAll { $0 == event }
        }
        let identifiers = Set(
            taskIds.map { NotificationSpec.resultIdentifier(.completed, taskId: $0, hostId: hostId) }
        )
        remove(await Self.deliveredWithoutFile(identifiers))
    }

    /// 这些已发出的通知里，成品已经不在的。位置取自通知本身：记录已删，应用也可能重启过。
    @concurrent
    private nonisolated static func deliveredWithoutFile(_ identifiers: Set<String>) async -> [String] {
        await UNUserNotificationCenter.current().deliveredNotifications().compactMap { notification in
            let request = notification.request
            guard identifiers.contains(request.identifier),
                let stored = request.content.userInfo[NotificationIDs.keyFile] as? String
            else { return nil }
            let file = NotificationFile.location(stored, documents: LocalPaths.documents)
            return FileManager.default.fileExists(atPath: file.path) ? nil : request.identifier
        }
    }

    private func enqueue(_ event: NotificationEvent, hostId: String) {
        guard batches[hostId] == nil else {
            batches[hostId]?.append(event)
            return
        }
        batches[hostId] = [event]
        Task {
            do {
                try await Task.sleep(for: NotificationBatch.window)
            } catch {
                // 没有人取消这个任务；真被取消时也立即发出，不丢通知。
                Self.log.notice("the batching delay was cut short")
            }
            await flush(hostId)
        }
    }

    private func flush(_ hostId: String) async {
        var events = batches.removeValue(forKey: hostId) ?? []
        if shell.interfaces.isVisible {
            // 去抖期间应用回到了前台：完成改由界面提示。
            for event in events where event.kind == .completed { sendCompleted(event, hostId: hostId) }
            events.removeAll { $0.kind == .completed }
        }
        for item in NotificationBatch.plan(events) {
            var actions = CompletionActions.none
            var file: URL?
            if case let .single(event) = item, event.kind == .completed {
                if hostId == HostRoster.localId { file = await finishedFile(event.taskId) ?? Self.location(of: event) }
                if shell.prefs.current.showsNotificationActions { actions = await Self.isShareable(file) ? .openShare : .open }
            }
            let spec = NotificationSpec.make(
                item, hostId: hostId, texts: shell.texts, includesPlugins: !AppInfo.isStore,
                file: file.map { NotificationFile.stored($0, documents: LocalPaths.documents) }
            ) { _ in actions }
            let isPosted = await post(spec)
            if isPosted, case let .single(event) = item { await discardIfOutdated(event, file: file, hostId: hostId) }
        }
    }

    /// 提交期间任务可能已重新开始或被删除：那时撤回还找不到这条通知，这里补一次。
    private func discardIfOutdated(_ event: NotificationEvent, file: URL?, hostId: String) async {
        let link = [shell.links.current, shell.links.local].compactMap(\.self).first { $0.hostId == hostId }
        guard let link, link.projection.isLive, !link.projection.isLoading else { return }
        let expected: TaskStatus = event.kind == .completed ? .completed : .failed
        let status = link.projection.status(of: event.taskId)
        guard status != expected else { return }
        if status == nil {
            var fileExists: Bool?
            if let file { fileExists = await Self.inspect(file).exists }
            guard event.kind.isWithdrawnWithRecord(fileExists: fileExists) else { return }
        }
        discardResults(of: [event.taskId], hostId: hostId)
    }

    // MARK: - 选择请求

    private func postSelection(_ request: CoreSelection, _ link: HostLink) async {
        let name = link.projection.active[request.taskId]?.fileName
        guard await post(.selection(request, taskName: name, hostId: link.hostId, texts: shell.texts)) else { return }
        // 提交期间可能已在别处答复：那时撤回还找不到这条通知，这里补一次。
        if link.projection.isLive, !link.projection.selections.contains(where: { $0.requestId == request.requestId }) {
            withdraw([request.requestId], hostId: link.hostId)
        }
    }

    private func withdraw(_ requestIds: [String], hostId: String) {
        guard !requestIds.isEmpty else { return }
        remove(requestIds.map { NotificationSpec.selectionIdentifier($0, hostId: hostId) })
    }

    private func remove(_ identifiers: [String]) {
        center.removePendingNotificationRequests(withIdentifiers: identifiers)
        center.removeDeliveredNotifications(withIdentifiers: identifiers)
    }

    // MARK: - 发送

    /// - Returns: 是否已交给系统；没有授权时为 false。
    private func post(_ spec: NotificationSpec) async -> Bool {
        switch await center.notificationSettings().authorizationStatus {
        case .authorized, .provisional, .ephemeral: break
        default: return false
        }
        let content = UNMutableNotificationContent()
        content.title = spec.title
        content.body = spec.body
        content.threadIdentifier = spec.threadId
        content.categoryIdentifier = spec.category
        content.userInfo = spec.userInfo
        content.sound = .default
        do {
            try await center.add(UNNotificationRequest(identifier: spec.identifier, content: content, trigger: nil))
            return true
        } catch {
            Self.log.failure("post a notification", error)
            return false
        }
    }

    // MARK: - 响应

    private func receive(_ intent: NotificationIntent, from notification: NotificationSpec) async {
        switch intent {
        case .openApp:
            break
        case let .openDownloads(hostId), let .openTask(_, hostId), let .openSelection(_, hostId):
            open(intent, hostId: hostId)
        case let .shareTask(taskId, hostId):
            pendingShare = (taskId, hostId, notification.file)
            presentShare()
        case let .resolveDefault(requestId, hostId):
            await resolveDefault(requestId, hostId: hostId, from: notification)
        }
    }

    private func open(_ intent: NotificationIntent, hostId: String) {
        guard let target = intent.openTarget else { return }
        guard shell.hosts.roster.contains(hostId) else {
            Self.log.notice("ignored a notification from a removed host")
            return
        }
        shell.interfaces.deliver(.open, target)
    }

    /// 在后台答复，不打开界面。没有答复成功就把原通知放回去：点按钮时系统已经收走了它。
    private func resolveDefault(_ requestId: String, hostId: String, from notification: NotificationSpec) async {
        do {
            try await shell.links.withLink(hostId) { link in
                try await Self.waitUntilLive(link)
                // 旧版发出的通知可能指向本应用不处理的选择，同样不代答。
                guard let selection = link.projection.selections.first(where: { $0.requestId == requestId }),
                    selection.isSupported(includesTorrents: !AppInfo.isStore)
                else {
                    throw BridgeFailure(.notFound, "the selection is no longer pending")
                }
                _ = try await link.invoke(
                    "daemon.selection.resolve", ["requestId": .string(requestId), "outcome": selection.defaultOutcome]
                )
            }
        } catch {
            let failure = BridgeFailure.wrap(error)
            Self.log.failure("use the default choice", failure)
            // 已在别处答复、已过期，或主机已移除：没有可重试的。
            guard failure.code != .notFound, failure.code != .conflict else { return }
            _ = await post(notification)
        }
    }

    /// 应用挂起后远端连接多半已断：立即重连，并等首个快照。
    private static func waitUntilLive(_ link: HostLink) async throws {
        guard !link.projection.isLive else { return }
        link.retryNow()
        let deadline = ContinuousClock.now + .seconds(5)
        while !link.projection.isLive {
            guard !link.isEnded, ContinuousClock.now < deadline else {
                throw BridgeFailure(.unavailable, "the host is not connected")
            }
            try await Task.sleep(for: .milliseconds(100))
        }
    }

    // MARK: - 分享

    private func presentShare() {
        guard let share = pendingShare, shell.lifecycle.phase == .active, shell.interfaces.presenter != nil else { return }
        pendingShare = nil
        Task {
            if share.hostId == HostRoster.localId {
                // 记录可能已被清理，那时用通知里记下的位置。
                let file = await finishedFile(share.taskId)
                    ?? share.file.map { NotificationFile.location($0, documents: LocalPaths.documents) }
                if let file, await Self.isShareable(file), let presenter = shell.interfaces.presenter {
                    _ = await SharePanel.share([file], from: presenter)
                    return
                }
            }
            // 文件已被移走或删除：打开任务，让用户看到它现在的状态。
            open(.openTask(taskId: share.taskId, hostId: share.hostId), hostId: share.hostId)
        }
    }

    /// 本机已完成任务的成品位置，文件不一定还在；没有完成或记录已被清理时为 nil。
    private func finishedFile(_ taskId: String) async -> URL? {
        do {
            let task = try await shell.links.withLink(HostRoster.localId) { link in
                // `persisted`：取落盘记录里的最终路径，而不是下载中的状态。
                try await link.invoke("daemon.task.get", ["taskId": .string(taskId), "persisted": true])
            }
            guard task["status"]?.intValue == Int64(TaskStatus.completed.rawValue) else { return nil }
            return Self.location(directory: task["saveDir"]?.stringValue ?? "", name: task["fileName"]?.stringValue ?? "")
        } catch {
            Self.log.failure("look up a finished file", error)
            return nil
        }
    }

    private static func location(of event: NotificationEvent) -> URL? {
        location(directory: event.saveDir, name: event.fileName)
    }

    private static func location(directory: String, name: String) -> URL? {
        guard !directory.isEmpty, !name.isEmpty else { return nil }
        return URL(filePath: directory, directoryHint: .isDirectory).appending(path: name, directoryHint: .notDirectory)
    }

    /// 只分享还在的普通文件，文件夹不行。
    private static func isShareable(_ file: URL?) async -> Bool {
        guard let file else { return false }
        let found = await inspect(file)
        return found.exists && !found.isDirectory
    }

    @concurrent
    private nonisolated static func inspect(_ file: URL) async -> (exists: Bool, isDirectory: Bool) {
        var isDirectory: ObjCBool = false
        let exists = FileManager.default.fileExists(atPath: file.path, isDirectory: &isDirectory)
        return (exists, isDirectory.boolValue)
    }
}

extension NotifyDomain: UNUserNotificationCenterDelegate {
    /// 应用在前台也照常显示：界面已经提示过的事不会再发系统通知，到这里的都还没有人告诉用户。
    nonisolated func userNotificationCenter(
        _: UNUserNotificationCenter, willPresent _: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }

    /// 用回调形式：系统要求在主线程上应答，异步形式做不到。
    nonisolated func userNotificationCenter(
        _: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping @Sendable () -> Void
    ) {
        let content = response.notification.request.content
        let action = response.actionIdentifier == UNNotificationDefaultActionIdentifier ? nil : response.actionIdentifier
        let info = content.userInfo.reduce(into: [String: String]()) { result, pair in
            if let key = pair.key as? String, let value = pair.value as? String { result[key] = value }
        }
        let intent = NotificationIntent.parse(action: action, userInfo: info)
        let notification = NotificationSpec(
            identifier: response.notification.request.identifier, threadId: content.threadIdentifier,
            title: content.title, body: content.body, category: content.categoryIdentifier, userInfo: info
        )
        Task { @MainActor in
            // 后台动作要等写入有了结果再应答，否则进程随即被挂起。
            if let intent { await receive(intent, from: notification) }
            completionHandler()
        }
    }
}
