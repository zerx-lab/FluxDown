import Foundation
import Network
import ShellKit
import UIKit
import dnssd

/// CONTRACT §3.6 的 `state`。
enum PermissionState: String {
    case granted, denied, undetermined, unsupported
}

/// 「本地网络」权限。系统没有查询接口，只能实际用一次来判断；没询问过时，这一次会弹出系统的询问。
final class LocalNetworkPermission {
    /// 在哪台设备上触发过系统的询问，值为 `identifierForVendor`：备份恢复到新设备后要重新算作没问过。
    private static let promptedKey = "lan.permission_prompted"
    /// 询问框从发起访问到出现的时间。
    private static let promptDelay = Duration.seconds(1)

    private let lifecycle: AppLifecycle
    /// 离开活跃状态的次数：系统的询问框出现时应用会暂时不活跃。
    private var interruptions = 0
    private var activeWaiters: [CheckedContinuation<Void, Never>] = []
    /// 最近一次有结论的结果；没连网络时探测没有结论，沿用它。
    private var last = PermissionState.undetermined

    init(_ lifecycle: AppLifecycle) {
        self.lifecycle = lifecycle
        lifecycle.changed.observe { [self] phase in
            guard phase == .active else { return interruptions += 1 }
            let waiters = activeWaiters
            activeWaiters = []
            for waiter in waiters { waiter.resume() }
        }
    }

    /// 即将访问本地网络，系统可能弹出询问。
    static func markPrompted() {
        UserDefaults.standard.set(UIDevice.current.identifierForVendor?.uuidString, forKey: promptedKey)
    }

    /// 不会引出系统的询问。
    func status() async -> PermissionState {
        let prompted = UserDefaults.standard.string(forKey: Self.promptedKey)
        guard let prompted, prompted == UIDevice.current.identifierForVendor?.uuidString else { return .undetermined }
        return await probe()
    }

    func request() async -> PermissionState {
        Self.markPrompted()
        let before = interruptions
        let state = await probe()
        if state == .granted { return state }
        // 询问框还在屏幕上时，系统按「拒绝」或「没有结果」回答；等用户选完再判断一次。
        do { try await Task.sleep(for: Self.promptDelay) } catch { return state }
        guard interruptions != before || lifecycle.phase != .active else { return state }
        if lifecycle.phase != .active { await withCheckedContinuation { activeWaiters.append($0) } }
        return await probe()
    }

    private func probe() async -> PermissionState {
        if let allowed = await LocalNetworkProbe().run() { last = allowed ? .granted : .denied }
        return last
    }
}

extension NWError {
    /// 用户没有允许「本地网络」。
    var isLocalNetworkDenied: Bool {
        if case let .dns(code) = self { Int(code) == kDNSServiceErr_PolicyDenied } else { false }
    }
}

/// 广播一个临时服务再把它找出来：找得到 = 已允许，系统以策略拒绝 = 未允许。
private final class LocalNetworkProbe {
    private static let timeout = Duration.seconds(3)

    private let name = UUID().uuidString
    private var listener: NWListener?
    private var browser: NWBrowser?
    private var continuation: CheckedContinuation<Bool?, Never>?

    /// 没有结论（如没连网络）→ nil。
    func run() async -> Bool? {
        await withCheckedContinuation { continuation in
            self.continuation = continuation
            do {
                try start()
            } catch {
                ShellLog.app.failure("local network probe", error)
                finish(nil)
            }
            Task { [weak self] in
                do { try await Task.sleep(for: Self.timeout) } catch { return }
                self?.finish(nil)
            }
        }
    }

    private func start() throws {
        let listener = try NWListener(using: .tcp)
        listener.service = NWListener.Service(name: name, type: LanDiscovery.probeServiceType)
        listener.newConnectionHandler = { @Sendable connection in connection.cancel() }
        listener.stateUpdateHandler = { @Sendable [weak self] state in
            MainActor.assumeIsolated {
                switch state {
                case let .waiting(error), let .failed(error): self?.didFail(error)
                default: break
                }
            }
        }
        let browser = NWBrowser(for: .bonjour(type: LanDiscovery.probeServiceType, domain: nil), using: .tcp)
        browser.stateUpdateHandler = { @Sendable [weak self] state in
            MainActor.assumeIsolated {
                switch state {
                case let .waiting(error), let .failed(error): self?.didFail(error)
                default: break
                }
            }
        }
        browser.browseResultsChangedHandler = { @Sendable [weak self] results, _ in
            MainActor.assumeIsolated { self?.didFind(results) }
        }
        self.listener = listener
        self.browser = browser
        listener.start(queue: .main)
        browser.start(queue: .main)
    }

    private func didFind(_ results: Set<NWBrowser.Result>) {
        let isOwn = results.contains { result in
            if case let .service(name, _, _, _) = result.endpoint { name == self.name } else { false }
        }
        if isOwn { finish(true) }
    }

    /// 其他错误（没连网络）不说明权限，等到超时。
    private func didFail(_ error: NWError) {
        if error.isLocalNetworkDenied { finish(false) }
    }

    private func finish(_ allowed: Bool?) {
        guard let continuation else { return }
        self.continuation = nil
        listener?.cancel()
        browser?.cancel()
        continuation.resume(returning: allowed)
    }
}
