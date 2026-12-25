import BackgroundTasks
import ShellKit
import UIKit
import os

/// 离开应用后继续下载：本机引擎有活跃、排队或待重试的任务时，让进程继续运行。与当前主机无关。
///
/// 用 `BGContinuedProcessingTask`，系统在锁屏与灵动岛显示标题、副标题与进度，用户可随时停止：
/// - 只能在前台提交，所以本机一开始忙就提交；离开应用前（`inactive`）再补一次。
/// - 每次提交用一个新标识，匹配 Info.plist 里的 `<bundle>.download.*`；同一标识登记两次会被系统终止。
/// - 任务没在运行就进入后台时，用 `beginBackgroundTask` 争取系统给的短暂时间。
/// - 系统或用户停止只结束续跑，不改动引擎里的任务；回到前台仍在忙就重新提交。
///
/// 事件驱动，没有轮询：汇报最多每秒一次，最后一次变化一定会汇报。
final class TransferDomain: ShellDomain {
    private static let log = ShellLog.logger("background")
    private static let reportInterval: Duration = .seconds(1)
    /// 队列接力时活跃数会瞬间归零，而后台里无法重新提交，因此空闲一会儿才结束。
    private static let idleGrace: Duration = .seconds(3)

    private enum Continued {
        case idle
        case submitting(String)
        /// 已提交，等系统启动。
        case queued(String)
        case running(BGContinuedProcessingTask)

        var pendingId: String? {
            switch self {
            case let .submitting(id), let .queued(id): id
            case .idle, .running: nil
            }
        }

        var runningTask: BGContinuedProcessingTask? {
            if case let .running(task) = self { task } else { nil }
        }
    }

    private let shell: Shell
    private var isBusy = false
    private var continued = Continued.idle
    /// 已登记、留给下一次提交的标识；nil = 系统不允许登记。
    private var nextId: String?
    /// 上次提交因用户或系统禁止后台运行而被拒。
    private var isDenied = false

    private var graceId = UIBackgroundTaskIdentifier.invalid
    /// 这次离开应用后的后台时间已用尽；回到前台前不再申请。
    private var isTimeSpent = false

    private var idleTask: Task<Void, Never>?
    private var reportTask: Task<Void, Never>?
    private var lastReport: ContinuousClock.Instant?

    /// 应用启动完成前创建，首个任务标识在此登记。
    init(_ shell: Shell) {
        self.shell = shell
        nextId = registerId()
        shell.links.changed.observe { [unowned self] change in
            if change.link.isLocal { activityDidChange(change.link.projection.isTransferring) }
        }
        shell.lifecycle.changed.observe { [unowned self] phase in lifecycleDidChange(phase) }
        shell.prefs.changed.observe { [unowned self] prefs in
            if prefs.continuesInBackground { submitIfNeeded() } else { finish() }
        }
    }

    func register(_ calls: CallTable) {
        calls.on(.systemBackground) { [unowned self] _ in
            [
                "continuedProcessing": .bool(isSupported),
                "promoted": "unsupported",
                "restricted": .bool(isDenied || UIApplication.shared.backgroundRefreshStatus != .available),
            ]
        }
    }

    /// 模拟器能登记，但不会运行后台任务。
    private var isSupported: Bool {
        #if targetEnvironment(simulator)
            false
        #else
            nextId != nil
        #endif
    }

    // MARK: - 状态变化

    private func lifecycleDidChange(_ phase: AppLifecycle.Phase) {
        switch phase {
        case .active:
            isTimeSpent = false
            endGrace()
            submitIfNeeded()
        case .inactive:
            submitIfNeeded()
        case .background:
            beginGraceIfNeeded()
        }
    }

    private func activityDidChange(_ busy: Bool) {
        let wasBusy = isBusy
        isBusy = busy
        if busy {
            idleTask?.cancel()
            idleTask = nil
            if !wasBusy {
                submitIfNeeded()
                beginGraceIfNeeded()
            }
            scheduleReport()
        } else if wasBusy {
            idleTask = Task {
                do { try await Task.sleep(for: Self.idleGrace) } catch { return }
                idleTask = nil
                finish()
            }
        }
    }

    private var activity: TransferActivity { shell.links.local?.projection.activity ?? .idle }

    private func texts(for activity: TransferActivity) -> (title: String, subtitle: String) {
        let texts = shell.texts
        return (activity.title(texts), activity.subtitle(texts, format: shell.prefs.current.format))
    }

    // MARK: - 提交

    private func registerId() -> String? {
        let id = "\(Bundle.main.bundleIdentifier ?? "").download.\(UUID().uuidString.lowercased().prefix(8))"
        let isPermitted = BGTaskScheduler.shared.register(forTaskWithIdentifier: id, using: .main) { [weak self] task in
            guard let self, let task = task as? BGContinuedProcessingTask else { return task.setTaskCompleted(success: false) }
            didLaunch(task)
        }
        guard isPermitted else {
            Self.log.fault("BGTaskSchedulerPermittedIdentifiers does not allow \(id, privacy: .public)")
            return nil
        }
        return id
    }

    /// 只在状态转折时调用，不随进度调用：被系统拒绝后不会反复重试。
    private func submitIfNeeded() {
        guard isBusy, shell.lifecycle.isForeground, shell.prefs.current.continuesInBackground,
            case .idle = continued, let id = nextId
        else { return }
        nextId = registerId()
        continued = .submitting(id)
        let (title, subtitle) = texts(for: activity)
        Task { await submit(id, title: title, subtitle: subtitle) }
    }

    private func submit(_ id: String, title: String, subtitle: String) async {
        let request = BGContinuedProcessingTaskRequest(identifier: id, title: title, subtitle: subtitle)
        request.strategy = .queue
        do {
            if #available(iOS 27, *) {
                try await Self.submitOffMain(request)
            } else {
                try BGTaskScheduler.shared.submit(request)
            }
        } catch {
            Self.log.failure("submit the continued task", error, level: .default)
            isDenied = (error as? BGTaskScheduler.Error)?.code == .notPermitted
            if continued.pendingId == id { continued = .idle }
            beginGraceIfNeeded()
            return
        }
        isDenied = false
        if case .submitting(id) = continued {
            continued = .queued(id)
        } else if continued.runningTask?.identifier != id {
            // 提交途中已经空闲：撤回系统里的请求。
            BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: id)
        }
    }

    /// 系统要求不在主线程上调用。
    @available(iOS 27, *)
    @concurrent
    private nonisolated static func submitOffMain(_ request: sending BGContinuedProcessingTaskRequest) async throws {
        try await BGTaskScheduler.shared.submitTaskRequest(request)
    }

    // MARK: - 运行与结束

    private func didLaunch(_ task: BGContinuedProcessingTask) {
        let id = task.identifier
        guard continued.pendingId == id else { return task.setTaskCompleted(success: true) }
        task.expirationHandler = { @Sendable [weak self] in
            Task { @MainActor in self?.didExpire(id) }
        }
        continued = .running(task)
        endGrace()
        report()
    }

    /// 用户在系统界面点了停止，或系统收回资源。
    private func didExpire(_ id: String) {
        guard let task = continued.runningTask, task.identifier == id else { return }
        Self.log.notice("the continued task was stopped by the user or the system")
        cancelReport()
        continued = .idle
        if !shell.lifecycle.isForeground { isTimeSpent = true }
        task.setTaskCompleted(success: false)
    }

    /// 本机已空闲，或用户关掉了「离开应用时继续下载」。
    private func finish() {
        cancelReport()
        switch continued {
        case .idle: break
        case let .submitting(id), let .queued(id): BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: id)
        case let .running(task): task.setTaskCompleted(success: true)
        }
        continued = .idle
        endGrace()
    }

    // MARK: - 汇报

    private func scheduleReport() {
        guard continued.runningTask != nil, reportTask == nil else { return }
        let wait = lastReport.map { Self.reportInterval - (.now - $0) } ?? .zero
        guard wait > .zero else { return report() }
        reportTask = Task {
            do { try await Task.sleep(for: wait) } catch { return }
            reportTask = nil
            report()
        }
    }

    private func cancelReport() {
        reportTask?.cancel()
        reportTask = nil
    }

    private func report() {
        // 空闲宽限期内保持最后的内容，不闪成空白。
        guard let task = continued.runningTask, isBusy else { return }
        lastReport = .now
        let activity = activity
        activity.progress.apply(to: task.progress)
        let (title, subtitle) = texts(for: activity)
        if title != task.title || subtitle != task.subtitle { task.updateTitle(title, subtitle: subtitle) }
    }

    // MARK: - 短暂宽限

    private func beginGraceIfNeeded() {
        guard !shell.lifecycle.isForeground, isBusy, shell.prefs.current.continuesInBackground, !isTimeSpent,
            graceId == .invalid, continued.runningTask == nil
        else { return }
        graceId = UIApplication.shared.beginBackgroundTask(withName: "fluxdown.transfers") { [weak self] in
            self?.isTimeSpent = true
            self?.endGrace()
        }
    }

    private func endGrace() {
        guard graceId != .invalid else { return }
        UIApplication.shared.endBackgroundTask(graceId)
        graceId = .invalid
    }
}
