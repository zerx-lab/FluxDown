import Foundation

/// 汇报给系统 `Progress` 的进度，单位是字节或点播分片的百万分之一；`total < 0` = 不确定。
public struct TransferProgress: Equatable, Sendable {
    public var completed: Int64
    public var total: Int64

    public init(completed: Int64, total: Int64) {
        self.completed = completed
        self.total = total
    }

    /// 不确定进度仍带已下载字节数，让系统看到「还在前进」而不判定停滞。
    public static let indeterminate = TransferProgress(completed: 0, total: -1)

    /// 写进系统的 `Progress`。两个字段只能先后赋值，次序要保证中间状态不会被看成「已完成」。
    public func apply(to progress: Progress) {
        let current = progress.totalUnitCount
        if total < 0 || (current >= 0 && total >= current) {
            progress.totalUnitCount = total
            progress.completedUnitCount = completed
        } else {
            progress.completedUnitCount = completed
            progress.totalUnitCount = total
        }
    }
}

extension HostProjection {
    /// 与 `activity.isBusy` 相同，但不遍历活跃任务：每条信号都要判断一次。
    public var isTransferring: Bool {
        (isLoading ? stats.active : active.count) + stats.pending + stats.retryPending > 0
    }
}

/// 本机引擎此刻的传输情况：决定续跑任务是否存在，并给出系统界面上的标题与副标题。
public struct TransferActivity: Equatable, Sendable {
    public var active: Int
    /// 排队加待重试。
    public var waiting: Int
    public var downBps: Int64
    /// 恰有一个任务在传输时的文件名。
    public var fileName: String?
    /// 全部活跃任务大小已知且有速度时的剩余秒数；有点播时不估，它的总大小不可靠。
    public var etaSeconds: Int64?
    public var progress: TransferProgress

    public static let idle = TransferActivity(active: 0, waiting: 0, downBps: 0)

    public init(
        active: Int, waiting: Int, downBps: Int64, fileName: String? = nil, etaSeconds: Int64? = nil,
        progress: TransferProgress = .indeterminate
    ) {
        self.active = active
        self.waiting = waiting
        self.downBps = downBps
        self.fileName = fileName
        self.etaSeconds = etaSeconds
        self.progress = progress
    }

    /// - Parameter tasks: 活跃任务；nil = 任务表还没载入完，只有统计数字可用。
    init(stats: CoreStats, tasks: [CoreTask]?, progress: TransferProgress) {
        self.init(
            active: tasks?.count ?? stats.active, waiting: stats.pending + stats.retryPending, downBps: stats.downBps,
            progress: progress
        )
        guard let tasks, !tasks.isEmpty else { return }
        if tasks.count == 1, !tasks[0].fileName.isEmpty { fileName = tasks[0].fileName }
        guard tasks.allSatisfy({ $0.total > 0 && $0.fragments == nil }) else { return }
        let remaining = tasks.reduce(Int64(0)) { $0 + max(0, $1.total - $1.downloaded) }
        etaSeconds = ShellFormat.etaSeconds(remaining: remaining, speed: downBps)
    }

    /// 传输、排队或等待重试：进程需要继续运行。
    public var isBusy: Bool { active + waiting > 0 }

    /// 一个任务写文件名，多个写任务数；只剩排队时写等待数。
    public func title(_ texts: ShellTexts) -> String {
        guard active > 0 else { return texts(.mobileDlNotifWaiting, ["n": "\(waiting)"]) }
        if let fileName { return fileName }
        return texts(active == 1 ? .fgServiceActiveTitleOne : .fgServiceActiveTitleOther, ["count": "\(active)"])
    }

    /// 速度 · 剩余时间 · 等待数，未知的部分直接省略。
    public func subtitle(_ texts: ShellTexts, format: ShellFormat) -> String {
        guard active > 0 else { return "" }
        var parts: [String] = []
        if downBps > 0 { parts.append(format.speed(downBps)) }
        if let etaSeconds { parts.append(texts(.mobileDlNotifRemaining, ["time": ShellFormat.eta(etaSeconds, texts: texts)])) }
        if waiting > 0 { parts.append(texts(.mobileDlNotifWaiting, ["n": "\(waiting)"])) }
        return parts.joined(separator: " · ")
    }
}

/// 一轮忙碌期内参与总进度的任务，保证系统进度条不因某个任务完成而回退。
///
/// - 下载中 / 准备中：加入并更新；完成的成员保留，按 100% 计；
/// - 暂停、失败、删除：移出；
/// - 排队中的任务开始传输后才加入：它可能很久都不跑，不应拉高总量；
/// - 点播按分片计，其余按字节计。传输中的任务两种都有时无法相加，进度为不确定；
/// - 有大小未知的任务在下载时也为不确定：只算其余任务的话，它们下完后数值就不再变，系统会当作停滞而结束续跑。
struct TransferBatch: Equatable, Sendable {
    private struct Member: Equatable {
        var downloaded: Int64
        var total: Int64
        var fragments: FragmentMeter?
        /// 正在下载，但既没有总大小也没有分片数。准备中的不算：大小多半马上就知道。
        var isUnbounded = false
        var isFinished = false
    }

    private var members: [String: Member] = [:]

    mutating func reset() {
        if !members.isEmpty { members.removeAll(keepingCapacity: true) }
    }

    mutating func observe(_ task: CoreTask) {
        if task.status.isActive {
            var fragments: FragmentMeter?
            if let count = task.fragments {
                fragments = members[task.id]?.fragments ?? FragmentMeter(count)
                fragments?.update(count)
            }
            members[task.id] = Member(
                downloaded: task.downloaded, total: task.total, fragments: fragments,
                isUnbounded: task.status == .downloading && task.total <= 0 && fragments == nil
            )
        } else if task.status == .completed, let member = members[task.id] {
            // 总量未知的任务完成后以已下载字节为准。
            let total = max(task.total, task.downloaded)
            var fragments = member.fragments
            fragments?.finish()
            members[task.id] = Member(downloaded: total, total: total, fragments: fragments, isFinished: true)
        } else {
            members[task.id] = nil
        }
    }

    /// 下载中的一次采样；只有点播要靠它在分片之间前进。
    mutating func receive(_ progress: CoreProgress, now: Int64) {
        members[progress.taskId]?.fragments?.receive(bps: progress.bps, stored: progress.downloaded, now: now)
    }

    mutating func remove(_ id: String) { members[id] = nil }

    mutating func retain(_ isKnown: (String) -> Bool) {
        members = members.filter { isKnown($0.key) }
    }

    /// `completed` 至多为 `total - 1`，续跑任务只由外壳显式宣告完成。
    var progress: TransferProgress {
        var downloaded: Int64 = 0
        var bytes = (completed: Int64(0), total: Int64(0), running: 0)
        var fragments = (completed: Int64(0), total: Int64(0), running: 0)
        var isUnbounded = false
        for member in members.values {
            downloaded += member.downloaded
            isUnbounded = isUnbounded || member.isUnbounded
            let running = member.isFinished ? 0 : 1
            if let meter = member.fragments {
                fragments.completed += meter.completed
                fragments.total += meter.total
                fragments.running += running
            } else {
                bytes.running += running
                guard member.total > 0 else { continue }
                bytes.completed += min(member.downloaded, member.total)
                bytes.total += member.total
            }
        }
        // 单位跟随传输中的任务，已完成的另一种任务不再计入。
        let isMixed = fragments.running > 0 && bytes.running > 0
        let usesFragments = bytes.running == 0 && (fragments.running > 0 || bytes.total == 0)
        let sum = usesFragments ? fragments : bytes
        guard !isMixed, !isUnbounded, sum.total > 0 else { return TransferProgress(completed: downloaded, total: -1) }
        return TransferProgress(completed: min(sum.completed, sum.total - 1), total: sum.total)
    }
}
