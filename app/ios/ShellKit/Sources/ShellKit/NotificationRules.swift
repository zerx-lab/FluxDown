import Foundation

/// 一次需要通知的任务状态迁移。
public struct NotificationEvent: Equatable, Sendable {
    public enum Kind: CaseIterable, Sendable {
        case completed, failed

        /// 任务记录被删除后，要不要撤回它的通知。
        ///
        /// 完成记录可以设为自动清理，那时文件还在，通知是用户唯一看得到的痕迹。
        /// - Parameter fileExists: 成品还在不在；nil = 无从判断：在别的主机上，或不知道位置。
        public func isWithdrawnWithRecord(fileExists: Bool?) -> Bool {
            switch self {
            case .completed: fileExists == false
            case .failed: true
            }
        }
    }

    public var kind: Kind
    public var taskId: String
    public var fileName: String
    /// 完成时所在主机上的保存目录；空 = 不知道。
    public var saveDir: String
    public var errorMessage: String

    public init(kind: Kind, taskId: String, fileName: String, saveDir: String = "", errorMessage: String = "") {
        self.kind = kind
        self.taskId = taskId
        self.fileName = fileName
        self.saveDir = saveDir
        self.errorMessage = errorMessage
    }
}

/// 通知里记下的成品位置。文稿目录里的只记相对路径：更新应用后容器会换位置。
public enum NotificationFile {
    public static func stored(_ file: URL, documents: URL) -> String {
        let root = documents.path(percentEncoded: false).trimmingSuffix("/") + "/"
        let path = file.path(percentEncoded: false)
        return path.hasPrefix(root) ? String(path.dropFirst(root.count)) : path
    }

    public static func location(_ stored: String, documents: URL) -> URL {
        stored.hasPrefix("/") ? URL(filePath: stored) : documents.appending(path: stored)
    }
}

extension String {
    fileprivate func trimmingSuffix(_ suffix: String) -> String { hasSuffix(suffix) ? String(dropLast(suffix.count)) : self }
}

/// 一条核心信号带来的通知事项。
public struct NotificationDelta: Equatable, Sendable {
    public var events: [NotificationEvent] = []
    public var newSelections: [CoreSelection] = []
    /// 已被答复或过期的选择请求。
    public var resolvedSelections: [String] = []
    /// 开始传输或换了结果的任务：之前的完成与失败通知已经过时。先撤回它们，再处理 `events`。
    public var outdatedTasks: [String]
    /// 有过结果、记录已被删除的任务：通知的去留见 `Kind.isWithdrawnWithRecord`。
    public var removedTasks: [String]

    public init(outdatedTasks: [String] = [], removedTasks: [String] = []) {
        self.outdatedTasks = outdatedTasks
        self.removedTasks = removedTasks
    }

    public var isEmpty: Bool {
        events.isEmpty && newSelections.isEmpty && resolvedSelections.isEmpty && outdatedTasks.isEmpty
            && removedTasks.isEmpty
    }
}

/// 一件事怎么告诉用户。
public enum NotificationRoute: Equatable, Sendable {
    case none
    /// 应用在前台：由界面提示（事件 `notify.completed`）。
    case inApp
    case system
}

/// 一台主机此刻的通知规则。
public struct NotificationPolicy: Equatable, Sendable {
    /// 主机的 agent 偏好 `download.notify_on_complete`。
    public var notifiesCompletion: Bool
    /// 本设备偏好 `mobile.notify_on_fail`。
    public var notifiesFailure: Bool
    /// 有用户看得见的界面。
    public var isVisible: Bool
    /// 界面正在显示这台主机。
    public var isCurrentHost: Bool

    public init(notifiesCompletion: Bool, notifiesFailure: Bool, isVisible: Bool, isCurrentHost: Bool) {
        self.notifiesCompletion = notifiesCompletion
        self.notifiesFailure = notifiesFailure
        self.isVisible = isVisible
        self.isCurrentHost = isCurrentHost
    }

    public func route(_ kind: NotificationEvent.Kind) -> NotificationRoute {
        switch kind {
        case .completed: notifiesCompletion ? (isVisible ? .inApp : .system) : .none
        case .failed: notifiesFailure ? .system : .none
        }
    }

    /// 界面只弹出当前主机的选择请求；其他主机的，应用在前台也要通知。
    public func notifies(_ request: CoreSelection, includesTorrents: Bool) -> Bool {
        request.isSupported(includesTorrents: includesTorrents) && !(isVisible && isCurrentHost)
    }
}

/// 合批后的一条通知。
public enum NotificationItem: Equatable, Sendable {
    case single(NotificationEvent)
    case summary(kind: NotificationEvent.Kind, count: Int, names: [String])
}

public enum NotificationBatch {
    /// 去抖窗口，自批内第一条事件起算。
    public static let window: Duration = .seconds(2)
    /// 窗口内同类事件达到这个数就合并成一条汇总。
    static let summaryThreshold = 3
    static let summaryNames = 3

    public static func plan(_ events: [NotificationEvent]) -> [NotificationItem] {
        NotificationEvent.Kind.allCases.flatMap { kind -> [NotificationItem] in
            let group = events.filter { $0.kind == kind }
            guard group.count >= summaryThreshold else { return group.map(NotificationItem.single) }
            return [.summary(kind: kind, count: group.count, names: group.prefix(summaryNames).map(\.fileName))]
        }
    }
}

/// 通知类别、动作与 `userInfo` 键。类别与动作标识沿用旧版，升级前留在通知中心的通知点按后仍能解析。
public enum NotificationIDs {
    public static let completed = "fluxdown.completed"
    public static let completedOpen = "fluxdown.completed.open"
    public static let completedOpenShare = "fluxdown.completed.openShare"
    public static let failed = "fluxdown.failed"
    public static let selection = "fluxdown.selection"
    public static let fileConflict = "fluxdown.fileConflict"
    public static let capture = "fluxdown.capture"
    public static let test = "fluxdown.test"

    public static let actionOpen = "fluxdown.action.open"
    public static let actionShare = "fluxdown.action.share"
    public static let actionUseDefault = "fluxdown.action.useDefault"

    static let keyTask = "task"
    static let keyHost = "host"
    static let keyRequest = "request"
    public static let keyFile = "file"
}

/// 待发送的本地通知，与 `UNMutableNotificationContent` 一一对应。
public struct NotificationSpec: Equatable, Sendable {
    public var identifier: String
    public var threadId: String
    public var title: String
    public var body: String
    public var category: String
    public var userInfo: [String: String]

    public init(
        identifier: String, threadId: String, title: String, body: String, category: String, userInfo: [String: String]
    ) {
        self.identifier = identifier
        self.threadId = threadId
        self.title = title
        self.body = body
        self.category = category
        self.userInfo = userInfo
    }

    /// 完成通知记下的成品位置，见 `NotificationFile`；文件在别的主机上时为 nil。
    public var file: String? { userInfo[NotificationIDs.keyFile] }
}

/// 完成通知附带的动作。
public enum CompletionActions: Sendable { case none, open, openShare }

extension NotificationSpec {
    /// - Parameters:
    ///   - includesPlugins: 商店版不提插件，见 `TaskFailureText`。
    ///   - file: 单个完成任务的成品位置，见 `NotificationFile`。记录被删后只能靠它找到文件。
    ///   - actions: 某个已完成任务的通知带哪些动作：文件不在本机或是文件夹时不能分享。
    public static func make(
        _ item: NotificationItem, hostId: String, texts: ShellTexts, includesPlugins: Bool, file: String? = nil,
        actions: (String) -> CompletionActions
    ) -> NotificationSpec {
        switch item {
        case let .single(event):
            let thread = "fluxdown.\(hostId).\(event.taskId)"
            let info = [NotificationIDs.keyTask: event.taskId, NotificationIDs.keyHost: hostId]
            switch event.kind {
            case .completed:
                let category = switch actions(event.taskId) {
                case .none: NotificationIDs.completed
                case .open: NotificationIDs.completedOpen
                case .openShare: NotificationIDs.completedOpenShare
                }
                return NotificationSpec(
                    identifier: resultIdentifier(.completed, taskId: event.taskId, hostId: hostId), threadId: thread,
                    title: texts(.downloadCompleted), body: event.fileName, category: category,
                    userInfo: file.map { info.merging([NotificationIDs.keyFile: $0]) { $1 } } ?? info
                )
            case .failed:
                let reason = TaskFailureText.reason(event.errorMessage, includesPlugins: includesPlugins, texts: texts)
                return NotificationSpec(
                    identifier: resultIdentifier(.failed, taskId: event.taskId, hostId: hostId), threadId: thread,
                    title: texts(.subtitleError),
                    body: [event.fileName, reason].filter { !$0.isEmpty }.joined(separator: "\n"),
                    category: NotificationIDs.failed, userInfo: info
                )
            }
        case let .summary(kind, count, names):
            let (prefix, name, key, category): (String, String, TextKey, String) = switch kind {
            case .completed: ("done", "completed", .mobileNotifCompletedSummary, NotificationIDs.completed)
            case .failed: ("fail", "failed", .mobileNotifFailedSummary, NotificationIDs.failed)
            }
            let known = names.filter { !$0.isEmpty }
            return NotificationSpec(
                identifier: "\(prefix).\(hostId).summary.\(UUID().uuidString)",
                threadId: "fluxdown.\(hostId).summary.\(name)", title: texts(key, ["n": "\(count)"]),
                body: known.joined(separator: ", ") + (!known.isEmpty && count > known.count ? "…" : ""),
                category: category, userInfo: [NotificationIDs.keyHost: hostId]
            )
        }
    }

    /// 选择请求通知。文件已存在的询问，动作按钮直接写明默认答复「自动重命名」。
    public static func selection(
        _ request: CoreSelection, taskName: String?, hostId: String, texts: ShellTexts
    ) -> NotificationSpec {
        let title: String
        let body: String
        let category: String
        if case let .fileExists(fileName) = request.kind {
            title = texts(.fileConflictTitle)
            body = texts(.mobileNotifFileConflictBody, ["name": fileName])
            category = NotificationIDs.fileConflict
        } else {
            title = texts(.mobileNotifSelectionTitle)
            body = taskName.flatMap { $0.isEmpty ? nil : texts(.mobileNotifSelectionBody, ["name": $0]) }
                ?? texts(.mobileNotifSelectionBodyGeneric)
            category = NotificationIDs.selection
        }
        return NotificationSpec(
            identifier: selectionIdentifier(request.requestId, hostId: hostId),
            threadId: "fluxdown.\(hostId).\(request.taskId)", title: title, body: body, category: category,
            userInfo: [
                NotificationIDs.keyRequest: request.requestId, NotificationIDs.keyTask: request.taskId,
                NotificationIDs.keyHost: hostId,
            ]
        )
    }

    public static func selectionIdentifier(_ requestId: String, hostId: String) -> String { "sel.\(hostId).\(requestId)" }

    /// 单个任务的完成或失败通知；汇总通知不属于某个任务。
    public static func resultIdentifier(_ kind: NotificationEvent.Kind, taskId: String, hostId: String) -> String {
        switch kind {
        case .completed: "done.\(hostId).\(taskId)"
        case .failed: "fail.\(hostId).\(taskId)"
        }
    }

    /// 测试通知。每次换标识：相同标识只会原地替换，不再响铃。
    public static func test(texts: ShellTexts) -> NotificationSpec {
        NotificationSpec(
            identifier: "\(NotificationIDs.test).\(UUID().uuidString)", threadId: NotificationIDs.test,
            title: texts(.doctorTestNotificationTitle), body: texts(.doctorTestNotificationBody),
            category: NotificationIDs.test, userInfo: [:]
        )
    }
}

/// 用户对通知的响应。
public enum NotificationIntent: Equatable, Sendable {
    case openApp
    /// 某台主机的下载列表：点按汇总通知。
    case openDownloads(hostId: String)
    case openTask(taskId: String, hostId: String)
    case openSelection(requestId: String, hostId: String)
    case shareTask(taskId: String, hostId: String)
    case resolveDefault(requestId: String, hostId: String)

    /// 事件 `open` 的数据（CONTRACT §3.7）；不需要界面跳转时为 nil。
    public var openTarget: JSONValue? {
        switch self {
        case let .openDownloads(hostId):
            ["target": "downloads", "hostId": .string(hostId)]
        case let .openTask(taskId, hostId):
            ["target": "task", "hostId": .string(hostId), "taskId": .string(taskId)]
        case let .openSelection(requestId, hostId):
            ["target": "selection", "hostId": .string(hostId), "requestId": .string(requestId)]
        case .openApp, .shareTask, .resolveDefault:
            nil
        }
    }

    /// - Parameters:
    ///   - action: nil = 点按通知本身。
    ///   - userInfo: 通知里的字符串字段。
    /// - Returns: nil = 划掉通知或未知动作，不处理。
    public static func parse(action: String?, userInfo: [String: String]) -> NotificationIntent? {
        let task = userInfo[NotificationIDs.keyTask] ?? ""
        let host = userInfo[NotificationIDs.keyHost] ?? ""
        let request = userInfo[NotificationIDs.keyRequest] ?? ""
        switch action {
        case nil, NotificationIDs.actionOpen:
            if !request.isEmpty { return .openSelection(requestId: request, hostId: host) }
            if !task.isEmpty { return .openTask(taskId: task, hostId: host) }
            return host.isEmpty ? .openApp : .openDownloads(hostId: host)
        case NotificationIDs.actionShare:
            return task.isEmpty ? nil : .shareTask(taskId: task, hostId: host)
        case NotificationIDs.actionUseDefault:
            return request.isEmpty ? nil : .resolveDefault(requestId: request, hostId: host)
        default:
            return nil
        }
    }
}
