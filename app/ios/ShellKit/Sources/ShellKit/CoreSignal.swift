/// `TaskDto.status`（0–5）。未知值一律不算活跃，也不触发通知。
public enum TaskStatus: Int32, Sendable {
    case pending = 0
    case downloading = 1
    case paused = 2
    case completed = 3
    case failed = 4
    case preparing = 5
    case unknown = -1

    public init(wire: Int32) { self = TaskStatus(rawValue: wire) ?? .unknown }

    /// 下载中或准备中（与 Rust `matches!(status, 1 | 5)` 一致）。
    public var isActive: Bool { self == .downloading || self == .preparing }

    /// 有了结果：已完成或已失败。
    var isSettled: Bool { self == .completed || self == .failed }
}

/// HLS 点播已写入的媒体分片数与总数。点播的总字节数是引擎估算的，会来回变，进度以分片为准。
public struct HlsFragments: Equatable, Sendable {
    public var written: Int64
    public var total: Int64

    /// 总数为零、大得离谱，或已写入超过总数时没有意义，返回 nil。
    public init?(written: UInt64, total: UInt64) {
        guard total > 0, total <= UInt64(Int32.max), written <= total else { return nil }
        self.written = Int64(written)
        self.total = Int64(total)
    }
}

/// 外壳关心的任务字段。界面用的其余字段由 wire 直接送给 TSX，不经过这里。
public struct CoreTask: Equatable, Sendable {
    public var id: String
    public var fileName: String
    /// 所在主机上的保存目录。
    public var saveDir: String
    public var status: TaskStatus
    public var downloaded: Int64
    /// ≤ 0 = 大小未知。
    public var total: Int64
    public var errorMessage: String
    /// Unix 秒；0 = 未知。
    public var createdAt: Int64
    public var completedAt: Int64
    /// nil = 不是 HLS 点播，或主机还没给出计数。
    public var fragments: HlsFragments?

    public init(
        id: String, fileName: String, saveDir: String = "", status: TaskStatus, downloaded: Int64 = 0, total: Int64 = 0,
        errorMessage: String = "", createdAt: Int64 = 0, completedAt: Int64 = 0, fragments: HlsFragments? = nil
    ) {
        self.id = id
        self.fileName = fileName
        self.saveDir = saveDir
        self.status = status
        self.downloaded = downloaded
        self.total = total
        self.errorMessage = errorMessage
        self.createdAt = createdAt
        self.completedAt = completedAt
        self.fragments = fragments
    }
}

/// 高频进度事件：没有时间字段，文件名可能为空。
public struct CoreProgress: Equatable, Sendable {
    public var taskId: String
    public var status: TaskStatus
    /// 点播只算已落盘的分片：一个分片下载期间它不变，字节是否在到达要看 `bps`。
    public var downloaded: Int64
    public var total: Int64
    /// 按实际收到的字节测得的速度，每秒字节数。
    public var bps: Int64
    public var fileName: String
    public var errorMessage: String

    public init(
        taskId: String, status: TaskStatus, downloaded: Int64, total: Int64, bps: Int64 = 0, fileName: String = "",
        errorMessage: String = ""
    ) {
        self.taskId = taskId
        self.status = status
        self.downloaded = downloaded
        self.total = total
        self.bps = bps
        self.fileName = fileName
        self.errorMessage = errorMessage
    }
}

public struct CoreStats: Equatable, Sendable {
    public var active: Int
    public var pending: Int
    public var retryPending: Int
    public var downBps: Int64

    public init(active: Int = 0, pending: Int = 0, retryPending: Int = 0, downBps: Int64 = 0) {
        self.active = active
        self.pending = pending
        self.retryPending = retryPending
        self.downBps = downBps
    }
}

/// 等待用户答复的选择请求。
public struct CoreSelection: Equatable, Sendable {
    public enum Kind: Equatable, Sendable {
        /// BT 文件选择；商店版不出现。
        case torrent
        case fileExists(fileName: String)
        /// 选插件或插件给出的变体：只在界面里选，外壳不发通知也不代答。
        case plugin
        case other
    }

    public var requestId: String
    public var taskId: String
    public var kind: Kind
    /// 「使用默认项」的答复：协议 `SelectionOutcome` 的 JSON，原样交给 `daemon.selection.resolve`。
    public var defaultOutcome: JSONValue

    public init(requestId: String, taskId: String, kind: Kind, defaultOutcome: JSONValue = .null) {
        self.requestId = requestId
        self.taskId = taskId
        self.kind = kind
        self.defaultOutcome = defaultOutcome
    }

    /// 本应用能不能处理：不能的既不通知也不代答，由主机按默认处理。
    /// - Parameter includesTorrents: 商店版不处理 BT 文件选择。
    public func isSupported(includesTorrents: Bool) -> Bool {
        switch kind {
        case .torrent: includesTorrents
        case .plugin: false
        case .fileExists, .other: true
        }
    }
}

/// 可下发的设备，只用来判断规则命中的设备还在不在；已撤销配对的设备由映射层剔除。
/// 云设备的 `id` 是 `deviceId`，局域网设备的 `id` 是链路指纹。
public struct CoreDevice: Equatable, Sendable {
    public var id: String
    /// 云设备：这台机器自己的条目。
    public var isCurrent: Bool

    public init(id: String, isCurrent: Bool = false) {
        self.id = id
        self.isCurrent = isCurrent
    }
}

public struct CoreSnapshot: Equatable, Sendable {
    /// 任务表仍在分页载入：`tasks` 为空或不完整。
    public var isLoading: Bool
    public var tasks: [CoreTask]
    public var stats: CoreStats
    public var selections: [CoreSelection]
    public var config: [String: String]
    public var queueIds: [String]
    public var cloudDevices: [CoreDevice]
    public var linkDevices: [CoreDevice]
    /// 协议分区的 JSON 文本，键见 `CoreSection`。
    public var sections: [String: String]

    public init(
        isLoading: Bool = false, tasks: [CoreTask] = [], stats: CoreStats = CoreStats(),
        selections: [CoreSelection] = [], config: [String: String] = [:], queueIds: [String] = [],
        cloudDevices: [CoreDevice] = [], linkDevices: [CoreDevice] = [], sections: [String: String] = [:]
    ) {
        self.isLoading = isLoading
        self.tasks = tasks
        self.stats = stats
        self.selections = selections
        self.config = config
        self.queueIds = queueIds
        self.cloudDevices = cloudDevices
        self.linkDevices = linkDevices
        self.sections = sections
    }
}

/// 外壳读取的通用分区名（Rust `sections.rs`）。
public enum CoreSection {
    public static let preferences = "agent.preferences"
}

/// `HostSession.nextSignal()` 里外壳要处理的部分；其余事件由映射层丢弃。
public enum CoreSignal: Equatable, Sendable {
    case snapshot(CoreSnapshot)
    case task(CoreTask)
    case taskDeleted(String)
    case progress(CoreProgress)
    /// 点播的分片计数；nil = 计数已失效，退回按字节。
    case fragments(taskId: String, HlsFragments?)
    case stats(CoreStats)
    case selectionPending(CoreSelection)
    case selectionResolved(String)
    case config([String: String])
    case queues([String])
    case cloudDevices([CoreDevice])
    case linkDevices([CoreDevice])
    case section(name: String, json: String)
    /// 连接中断，核心正在重连；恢复后会再来一个快照。
    case stale
    /// 会话已结束，不会再恢复。
    case fatal
}
