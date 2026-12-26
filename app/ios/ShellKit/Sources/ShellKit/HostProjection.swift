import Foundation

/// 一台主机在外壳里的投影：只留通知、续跑、常亮与外部唤起需要的状态。
///
/// 完整任务表由 wire 送给 TSX，这里不留第二份：未活跃的任务只记状态码，10 万条任务下单个事件仍是常数时间。
public struct HostProjection: Sendable {
    /// 新出现即终态的任务，落在这个时间窗内才算「刚发生」（秒）。
    static let freshWindow: Int64 = 30

    public private(set) var isLive = false
    /// 任务表仍在分页载入。
    public private(set) var isLoading = false
    public private(set) var stats = CoreStats()
    /// 下载中与准备中的任务。
    public private(set) var active: [String: CoreTask] = [:]
    public private(set) var selections: [CoreSelection] = []
    public private(set) var config: [String: String] = [:]
    public private(set) var queueIds: [String] = []
    public private(set) var cloudDevices: [CoreDevice] = []
    public private(set) var linkDevices: [CoreDevice] = []
    /// `agent.preferences` 的偏好值。
    public private(set) var preferences: [String: JSONValue] = [:]

    private var statuses: [String: TaskStatus] = [:]
    /// 进度里报了失败、主机还没说放弃的任务：可能正等着自动重试。
    private var unconfirmedFailures: Set<String> = []
    private var hasBaseline = false
    private var batch = TransferBatch()

    public init() {}

    /// 应用一条信号，返回由此产生的通知事项。
    ///
    /// - 首个完整快照只建立基线、不通知：附着时已完成 / 已失败的任务不是新事件；
    /// - 断线与分页载入期间丢弃基线，恢复后重新静默建立；
    /// - 没有断线的重同步快照与基线比较，期间发生的迁移照常通知。
    /// - 自动重试期间的失败不通知：进度里的失败只记下，等主机放弃重试后发来的完整任务确认。
    /// - 任务每次变为活跃都撤回它以前的结果，包括首个快照里正在传输的：断线或应用没有运行时，
    ///   不知道它是从哪个结果重新开始的。
    public mutating func apply(_ signal: CoreSignal, now: Int64) -> NotificationDelta {
        var delta = NotificationDelta()
        switch signal {
        case let .snapshot(snapshot):
            apply(snapshot, now: now, into: &delta)
        case let .task(task):
            update(task, now: now, into: &delta)
        case let .taskDeleted(id):
            remove(id, into: &delta)
        case let .progress(progress):
            apply(progress, now: now, into: &delta)
        case let .fragments(taskId, fragments):
            guard var task = active[taskId] else { break }
            task.fragments = fragments
            track(task)
        case let .stats(value):
            stats = value
        case let .selectionPending(request):
            let known = selections.contains { $0.requestId == request.requestId }
            selections.removeAll { $0.requestId == request.requestId }
            selections.append(request)
            if hasBaseline, !known { delta.newSelections.append(request) }
        case let .selectionResolved(id):
            guard selections.contains(where: { $0.requestId == id }) else { break }
            selections.removeAll { $0.requestId == id }
            if hasBaseline { delta.resolvedSelections.append(id) }
        case let .config(values):
            config = values
        case let .queues(ids):
            queueIds = ids
        case let .cloudDevices(devices):
            cloudDevices = devices
        case let .linkDevices(devices):
            linkDevices = devices
        case let .section(name, json):
            applySection(name, json)
        case .stale, .fatal:
            disconnect()
        }
        if !isBusy { batch.reset() }
        return delta
    }

    private var isBusy: Bool {
        (isLoading ? stats.active > 0 : !active.isEmpty) || stats.pending + stats.retryPending > 0
    }

    public var activity: TransferActivity {
        guard isLive else { return .idle }
        return TransferActivity(stats: stats, tasks: isLoading ? nil : Array(active.values), progress: batch.progress)
    }

    // MARK: - 任务

    private mutating func apply(_ snapshot: CoreSnapshot, now: Int64, into delta: inout NotificationDelta) {
        isLive = true
        isLoading = snapshot.isLoading
        stats = snapshot.stats
        config = snapshot.config
        queueIds = snapshot.queueIds
        cloudDevices = snapshot.cloudDevices
        linkDevices = snapshot.linkDevices
        preferences = [:]
        for (name, json) in snapshot.sections { applySection(name, json) }

        guard !snapshot.isLoading else {
            dropBaseline()
            selections = snapshot.selections
            return
        }
        let compare = hasBaseline
        let previousSelections = selections
        var next: [String: TaskStatus] = [:]
        next.reserveCapacity(snapshot.tasks.count)
        active.removeAll(keepingCapacity: true)
        for task in snapshot.tasks {
            // 有任务在等重试时，快照分不出哪个失败是最终的。
            if compare {
                note(task, isFinal: stats.retryPending == 0, now: now, into: &delta)
            } else if task.status.isActive {
                delta.outdatedTasks.append(task.id)
            }
            next[task.id] = task.status
            track(task)
        }
        if compare {
            for (id, status) in statuses where status.isSettled && next[id] == nil { delta.removedTasks.append(id) }
            unconfirmedFailures = unconfirmedFailures.filter { next[$0] != nil }
        }
        statuses = next
        batch.retain { next[$0] != nil }
        selections = snapshot.selections
        if compare {
            let before = Set(previousSelections.map(\.requestId))
            let after = Set(selections.map(\.requestId))
            delta.newSelections = selections.filter { !before.contains($0.requestId) }
            delta.resolvedSelections = before.subtracting(after).sorted()
        }
        hasBaseline = true
    }

    private mutating func update(_ task: CoreTask, now: Int64, into delta: inout NotificationDelta) {
        guard hasBaseline else { return }
        if task.status == .failed, task.errorMessage == Self.deletedMarker {
            remove(task.id, into: &delta)
            return
        }
        note(task, isFinal: true, now: now, into: &delta)
        statuses[task.id] = task.status
        // 完整任务不带分片计数，沿用已有的。
        var task = task
        task.fragments = active[task.id]?.fragments
        track(task)
    }

    private mutating func apply(_ progress: CoreProgress, now: Int64, into delta: inout NotificationDelta) {
        guard hasBaseline else { return }
        if progress.status == .failed, progress.errorMessage == Self.deletedMarker {
            remove(progress.taskId, into: &delta)
            return
        }
        // 只更新已知任务：新任务必有 `task` 事件或快照先到。
        guard let previous = statuses[progress.taskId] else { return }
        var task = active[progress.taskId] ?? CoreTask(id: progress.taskId, fileName: "", status: previous)
        task.status = progress.status
        task.downloaded = progress.downloaded
        task.total = progress.total
        task.errorMessage = progress.errorMessage
        if !progress.fileName.isEmpty { task.fileName = progress.fileName }
        note(task, isFinal: false, now: now, into: &delta)
        statuses[progress.taskId] = progress.status
        track(task)
        if progress.status == .downloading { batch.receive(progress, now: now) }
    }

    /// 比较任务的新旧状态，记下要通知与要撤回的。在更新 `statuses` 之前调用。
    /// - Parameter isFinal: 其中的失败是不是最终结果。
    private mutating func note(_ task: CoreTask, isFinal: Bool, now: Int64, into delta: inout NotificationDelta) {
        let previous = statuses[task.id]
        let isReopened = previous?.isSettled == true && previous != task.status
        let isStarting = task.status.isActive && previous?.isActive != true
        if isReopened || isStarting { delta.outdatedTasks.append(task.id) }

        let isUnconfirmed = unconfirmedFailures.contains(task.id)
        let event = Self.transition(from: isUnconfirmed ? .downloading : previous, to: task, now: now)
        if task.status == .failed, !isFinal {
            if event != nil { unconfirmedFailures.insert(task.id) }
            return
        }
        if isUnconfirmed { unconfirmedFailures.remove(task.id) }
        if let event { delta.events.append(event) }
    }

    /// 任务此刻的状态；不认识或任务表还没载入时为 nil。
    public func status(of taskId: String) -> TaskStatus? { statuses[taskId] }

    private mutating func track(_ task: CoreTask) {
        active[task.id] = task.status.isActive ? task : nil
        batch.observe(task)
    }

    private mutating func remove(_ id: String, into delta: inout NotificationDelta) {
        if statuses[id]?.isSettled == true { delta.removedTasks.append(id) }
        unconfirmedFailures.remove(id)
        statuses[id] = nil
        active[id] = nil
        batch.remove(id)
    }

    private mutating func disconnect() {
        isLive = false
        isLoading = false
        stats = CoreStats()
        selections = []
        dropBaseline()
    }

    private mutating func dropBaseline() {
        hasBaseline = false
        unconfirmedFailures = []
        statuses = [:]
        active = [:]
        batch.reset()
    }

    /// `errorMessage` 为该值的失败是任务被删除的标记，不是失败。
    private static let deletedMarker = "deleted"

    private static func transition(from previous: TaskStatus?, to task: CoreTask, now: Int64) -> NotificationEvent? {
        guard previous != task.status else { return nil }
        switch task.status {
        case .completed:
            guard previous != nil || isFresh(task.completedAt, now: now) else { return nil }
            return NotificationEvent(kind: .completed, taskId: task.id, fileName: task.fileName, saveDir: task.saveDir)
        case .failed:
            guard task.errorMessage != deletedMarker, previous != nil || isFresh(task.createdAt, now: now) else { return nil }
            return NotificationEvent(kind: .failed, taskId: task.id, fileName: task.fileName, errorMessage: task.errorMessage)
        default:
            return nil
        }
    }

    private static func isFresh(_ unixSeconds: Int64, now: Int64) -> Bool {
        unixSeconds > 0 && abs(now - unixSeconds) <= freshWindow
    }

    // MARK: - 分区

    private mutating func applySection(_ name: String, _ json: String) {
        guard name == CoreSection.preferences else { return }
        // 解析失败视为没有偏好：各项按默认值处理。
        preferences = (try? JSONValue(json: Data(json.utf8)))?["values"]?.objectValue ?? [:]
    }

    public func bool(_ key: String, default fallback: Bool) -> Bool {
        preferences[key]?.boolValue ?? fallback
    }

    public func string(_ key: String) -> String {
        preferences[key]?.stringValue ?? ""
    }

    /// 新任务的默认队列：配置值（仍存在时）→ 主队列 → 首个队列 → 空串（由 daemon 决定）。
    public var defaultQueueId: String {
        if let id = config["default_queue_id"], queueIds.contains(id) { return id }
        return queueIds.contains(Self.mainQueueId) ? Self.mainQueueId : queueIds.first ?? ""
    }

    private static let mainQueueId = "main"
}
