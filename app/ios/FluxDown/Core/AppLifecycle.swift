import UIKit

/// 应用级前后台状态。多窗口下以应用通知为准，不看单个窗口。
final class AppLifecycle {
    enum Phase: Sendable {
        case active
        /// 仍在前台但不接收操作：切换器、来电、系统面板。离开应用前必经这一步。
        case inactive
        case background
    }

    private(set) var phase = Phase.background
    let changed = Channel<Phase>()

    var isForeground: Bool { phase != .background }

    func start() {
        phase = switch UIApplication.shared.applicationState {
        case .active: .active
        case .inactive: .inactive
        default: .background
        }
        observe(UIApplication.willEnterForegroundNotification, .inactive)
        observe(UIApplication.didBecomeActiveNotification, .active)
        observe(UIApplication.willResignActiveNotification, .inactive)
        observe(UIApplication.didEnterBackgroundNotification, .background)
    }

    /// 系统在主线程上发这些通知；同步处理，进入后台前的收尾才来得及。
    private func observe(_ name: Notification.Name, _ phase: Phase) {
        NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) { [weak self] _ in
            MainActor.assumeIsolated { self?.enter(phase) }
        }
    }

    private func enter(_ next: Phase) {
        guard next != phase else { return }
        phase = next
        changed.send(next)
    }
}
