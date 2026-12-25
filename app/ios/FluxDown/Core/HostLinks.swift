import CoreBindings
import Foundation
import ShellKit

/// 一台主机的连接：一个底层会话加它的状态投影。由 `HostLinks` 创建，多个使用者共享。
final class HostLink {
    let hostId: String
    /// 通知、续跑、常亮与唤起所需的主机状态；拿到连接时已有首个快照。
    ///
    /// 用时现读，不要存副本：任务表有 10 万条时，存着的副本会让下一个事件整表复制。
    fileprivate(set) var projection: HostProjection
    /// 会话已结束，不会恢复；要继续用得重新 `acquire`。断线重连期间不算结束，见 `projection.isLive`。
    fileprivate(set) var isEnded = false

    fileprivate let session: HostSession
    fileprivate var users = 0

    fileprivate init(hostId: String, session: HostSession, projection: HostProjection) {
        self.hostId = hostId
        self.session = session
        self.projection = projection
    }

    var isLocal: Bool { hostId == HostRoster.localId }

    /// 调用协议方法（`daemon.*`、`agent.*`、`session.*`），参数与结果都是协议原样 JSON。
    func invoke(_ method: String, _ params: JSONValue? = nil) async throws(BridgeFailure) -> JSONValue {
        let text = try await invokeText(method, params)
        do {
            return try JSONValue(json: Data(text.utf8))
        } catch {
            throw BridgeFailure(.internal, "\(method) returned invalid JSON")
        }
    }

    /// 同 `invoke`，结果保留为 JSON 文本，直接转交 TSX。
    func invokeText(_ method: String, _ params: JSONValue?) async throws(BridgeFailure) -> String {
        do {
            return try await session.invoke(method: method, paramsJson: params?.jsonText())
        } catch {
            throw BridgeFailure(core: error)
        }
    }

    /// 给一个界面的协议事件流；可以同时有多条。会话结束后，要等批量导入都有了结果才结束。
    func attachWire() -> WireStream { session.attachWire() }

    /// 断线时立即重连：不等退避间隔，迟迟没有结果的连接尝试也作废重来。
    func retryNow() { session.retryNow() }
}

/// 当前主机或本机的一次状态变化；新状态读 `link.projection`。
struct HostChange {
    let link: HostLink
    /// 这次变化带来的通知事项，多数时候为空。
    let notifications: NotificationDelta
}

/// 全部主机连接，按主机共享。
///
/// 本机与当前主机的连接由外壳一直持有：没有界面时通知与续跑照常工作。其他主机的连接用完即断。
final class HostLinks {
    /// 一次进行中的连接，以及等它结果的使用者。
    private final class Attempt {
        /// nil = 主机中途变了，这次作废。
        typealias Outcome = Result<HostLink?, BridgeFailure>

        var waiters: [CheckedContinuation<Outcome, Never>] = []

        func finish(_ outcome: Outcome) {
            for waiter in waiters { waiter.resume(returning: outcome) }
            waiters = []
        }
    }

    /// 当前主机与本机的状态变化。改投目标、配对等临时会话不在此列。
    let changed = Channel<HostChange>()

    private let core: CoreClient
    private let hosts: HostStore
    private let lifecycle: AppLifecycle
    private var open: [String: HostLink] = [:]
    private var opening: [String: Attempt] = [:]
    private var held: [String: HostLink] = [:]

    init(core: CoreClient, hosts: HostStore, lifecycle: AppLifecycle) {
        self.core = core
        self.hosts = hosts
        self.lifecycle = lifecycle
    }

    /// 本机连接；引擎还没启动或启动失败时为 nil。
    var local: HostLink? { open[HostRoster.localId] }
    /// 当前主机的连接；没连上时为 nil。
    var current: HostLink? { open[hosts.roster.currentId] }

    /// 启动本机引擎。当前主机是远端时，它的连接在界面打开会话或处理唤起时建立。
    func start() {
        hosts.changed.observe { [unowned self] _ in updateHeld() }
        lifecycle.changed.observe { [unowned self] phase in lifecycleDidChange(phase) }
        openLocal()
    }

    // MARK: - 取用

    /// 取得一台主机的连接，没有就建立。用完必须 `release`；一次性使用请用 `withLink`。
    func acquire(_ hostId: String) async throws(BridgeFailure) -> HostLink {
        // 等待期间别的使用者可能恰好用完并关掉它，此时再建立一次。
        for _ in 0..<2 {
            let link = try await established(hostId)
            guard !link.isEnded else { continue }
            link.users += 1
            return link
        }
        throw BridgeFailure(.unavailable, "the host session ended")
    }

    func release(_ link: HostLink) {
        link.users -= 1
        if link.users == 0, !link.isEnded { end(link) }
    }

    func withLink<Value>(_ hostId: String, _ body: (HostLink) async throws -> Value) async throws -> Value {
        let link = try await acquire(hostId)
        defer { release(link) }
        return try await body(link)
    }

    /// 主机的地址或凭据变了，或被移除：结束现有连接，用它的会话都会收到结束。
    /// 还没连上的立即按新的名册重来，不等旧地址超时。
    func drop(_ hostId: String) {
        opening.removeValue(forKey: hostId)?.finish(.success(nil))
        if let link = open[hostId] { end(link) }
    }

    /// 真实连接一次，确认地址与凭据可用。
    func verify(endpoint: String, accessKey: String) async throws(BridgeFailure) {
        try await core.openRemote(endpoint: endpoint, accessKey: accessKey).disconnect()
    }

    func openHostUpdate(_ hostId: String) async throws(BridgeFailure) -> HostUpdateLink {
        let (endpoint, key) = try address(hostId)
        return try await core.openHostUpdate(endpoint: endpoint, accessKey: key)
    }

    // MARK: - 建立与结束

    private func established(_ hostId: String) async throws(BridgeFailure) -> HostLink {
        while true {
            if let link = open[hostId] { return link }
            let attempt = opening[hostId] ?? begin(hostId)
            let outcome = await withCheckedContinuation { attempt.waiters.append($0) }
            if let link = try outcome.get() { return link }
        }
    }

    private func begin(_ hostId: String) -> Attempt {
        let attempt = Attempt()
        opening[hostId] = attempt
        Task {
            let outcome: Attempt.Outcome
            do throws(BridgeFailure) {
                outcome = .success(try await connect(hostId, attempt))
            } catch {
                outcome = .failure(error)
            }
            if opening[hostId] === attempt { opening[hostId] = nil }
            attempt.finish(outcome)
        }
        return attempt
    }

    /// 期间主机变了就断开并返回 nil。
    private func connect(_ hostId: String, _ attempt: Attempt) async throws(BridgeFailure) -> HostLink? {
        let session = try await openSession(hostId)
        // 会话打开时首个快照已经在队列里，取出来再交给使用者。
        var projection = HostProjection()
        guard let first = await session.nextCoreSignal() else {
            throw BridgeFailure(.unavailable, "the host session ended")
        }
        let delta = projection.apply(first, now: Self.now)
        guard opening[hostId] === attempt else {
            session.disconnect()
            return nil
        }
        let link = HostLink(hostId: hostId, session: session, projection: projection)
        open[hostId] = link
        updateHeld()
        announce(link, delta)
        Task { await listen(link) }
        return link
    }

    private func openSession(_ hostId: String) async throws(BridgeFailure) -> HostSession {
        guard hostId == HostRoster.localId else {
            let (endpoint, key) = try address(hostId)
            return try await core.openRemote(endpoint: endpoint, accessKey: key)
        }
        let session = try await core.openLocal()
        // 引擎启动后默认按前台工作；在后台启动的要补一次。
        if !lifecycle.isForeground { try await core.setForeground(false) }
        return session
    }

    private func address(_ hostId: String) throws(BridgeFailure) -> (endpoint: String, key: String) {
        guard let host = hosts.roster.host(hostId) else { throw BridgeFailure(.notFound, "host not found") }
        return (host.endpoint, try hosts.credential(hostId))
    }

    /// 每个会话都要一直取信号：没人取时核心的驱动会停下，界面的事件流也跟着停。
    private func listen(_ link: HostLink) async {
        while let signal = await link.session.nextCoreSignal(), !link.isEnded {
            let delta = link.projection.apply(signal, now: Self.now)
            if signal == .fatal { break }
            announce(link, delta)
        }
        end(link)
    }

    /// 结束后不再共享，下次 `acquire` 新建连接。仍拿着它的会话照常收完自己的事件流。
    private func end(_ link: HostLink) {
        guard !link.isEnded else { return }
        link.isEnded = true
        _ = link.projection.apply(.fatal, now: Self.now)
        if open[link.hostId] === link { open[link.hostId] = nil }
        if held[link.hostId] === link { held[link.hostId] = nil }
        link.session.disconnect()
        announce(link, NotificationDelta())
    }

    private static var now: Int64 { Int64(Date.now.timeIntervalSince1970) }

    // MARK: - 外壳自己的持有

    private func isWatched(_ hostId: String) -> Bool {
        hostId == HostRoster.localId || hostId == hosts.roster.currentId
    }

    private func announce(_ link: HostLink, _ delta: NotificationDelta) {
        if isWatched(link.hostId) { changed.send(HostChange(link: link, notifications: delta)) }
    }

    private func updateHeld() {
        for (hostId, link) in held where !isWatched(hostId) {
            held[hostId] = nil
            release(link)
        }
        for (hostId, link) in open where isWatched(hostId) && held[hostId] == nil {
            link.users += 1
            held[hostId] = link
        }
    }

    private func lifecycleDidChange(_ phase: AppLifecycle.Phase) {
        Task {
            do throws(BridgeFailure) {
                try await core.setForeground(phase != .background)
            } catch {
                ShellLog.core.failure("set foreground", error)
            }
        }
        if phase == .active, local == nil { openLocal() }
    }

    /// 失败只记日志：界面打开本机会话时会再试，并把原因显示给用户。
    private func openLocal() {
        Task {
            do throws(BridgeFailure) {
                _ = try await established(HostRoster.localId)
            } catch {
                ShellLog.core.failure("start the local engine", error)
            }
        }
    }
}
