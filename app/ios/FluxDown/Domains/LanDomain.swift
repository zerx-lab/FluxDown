import Foundation
import Network
import ShellKit

/// 局域网发现（CONTRACT §3.10 `lan.*`）：浏览 `_fluxdown._tcp`，解析出地址后发 `lan.found`。
///
/// 只在要求浏览的界面看得见时工作：看不见就取消浏览和解析，重新看见后自动继续。
final class LanDomain: ShellDomain {
    private static let restartDelay = Duration.seconds(3)
    private static let resolveAttempts = 3
    private static let resolveInterval = Duration.seconds(5)

    private enum Fault { case denied, failed }

    private let shell: Shell
    private var claims = InterfaceClaims<ObjectIdentifier>()

    private var browser: NWBrowser?
    /// 每开始或停止一次就加一，用来丢弃上一次浏览迟到的回调。
    private var run = 0
    private var restart: Task<Void, Never>?
    private var fault: Fault?
    private var services: [String: Service] = [:]
    private var published: JSONValue?

    private struct Service {
        var advert: LanDiscovery.Advert
        /// 同一台机器在每块网卡上各有一个。
        var endpoints: Set<NWEndpoint>
        var address: String?
        var resolving: Task<Void, Never>
    }

    init(_ shell: Shell) {
        self.shell = shell
        shell.interfaces.visibilityChanged.observe { [unowned self] _ in update() }
        shell.lifecycle.changed.observe { [unowned self] phase in
            // 用户刚答完系统的询问，或从系统设置回来：被拒绝的浏览不会自己恢复，重来一次。
            if phase == .active, fault == .denied { stop() }
            update()
        }
    }

    func register(_ calls: CallTable) {
        calls.on(.lanBrowseStart) { [unowned self] request in
            guard request.isCurrent else { throw BridgeFailure.cancelled }
            claims.set(ObjectIdentifier(request.interface), true)
            LocalNetworkPermission.markPrompted()
            let isRunning = browser != nil
            update()
            // 已在为另一个窗口浏览：把现有结果补发给新来的。
            if isRunning { publish(force: true) }
            return .null
        }
        calls.on(.lanBrowseStop) { [unowned self] request in
            release(request.interface)
            return .null
        }
    }

    func interfaceDidReset(_ interface: NshHost) { release(interface) }

    private func release(_ interface: NshHost) {
        claims.set(ObjectIdentifier(interface), false)
        update()
    }

    // MARK: - 浏览

    private func update() {
        let visible = shell.interfaces.all.lazy.filter(\.isVisible).map { ObjectIdentifier($0) }
        let isWanted = shell.lifecycle.isForeground && claims.isActive(visible: visible)
        if !isWanted { stop() } else if browser == nil, restart == nil { start() }
    }

    private func start() {
        run += 1
        let run = run
        let browser = NWBrowser(for: .bonjourWithTXTRecord(type: LanDiscovery.serviceType, domain: nil), using: .tcp)
        browser.stateUpdateHandler = { @Sendable [weak self] state in
            MainActor.assumeIsolated {
                guard let self, self.run == run else { return }
                self.stateDidChange(state)
            }
        }
        browser.browseResultsChangedHandler = { @Sendable [weak self] results, _ in
            MainActor.assumeIsolated {
                guard let self, self.run == run else { return }
                self.resultsDidChange(results)
            }
        }
        self.browser = browser
        browser.start(queue: .main)
    }

    private func stop() {
        run += 1
        browser?.cancel()
        browser = nil
        restart?.cancel()
        restart = nil
        for service in services.values { service.resolving.cancel() }
        services = [:]
        fault = nil
        published = nil
    }

    private func stateDidChange(_ state: NWBrowser.State) {
        switch state {
        case .ready:
            fault = nil
            // 界面可能还留着上次浏览的结果，从头发一次。
            publish(force: true)
        case let .waiting(error):
            didFail(error)
        case let .failed(error):
            didFail(error)
            browser?.cancel()
            browser = nil
            restart = Task {
                do { try await Task.sleep(for: Self.restartDelay) } catch { return }
                restart = nil
                update()
            }
        default:
            break
        }
    }

    private func didFail(_ error: NWError) {
        ShellLog.app.failure("lan browse", error)
        fault = error.isLocalNetworkDenied ? .denied : .failed
        // 系统的询问框还在屏幕上时也报「拒绝」，用户还没选，先不提示；回到活跃状态会重来一次。
        if fault == .denied, shell.lifecycle.phase != .active { return }
        publish()
    }

    private func resultsDidChange(_ results: Set<NWBrowser.Result>) {
        var found: [String: (txt: [String: String], endpoints: Set<NWEndpoint>)] = [:]
        for result in results {
            guard case let .service(name, _, _, _) = result.endpoint else { continue }
            var item = found[name] ?? ([:], [])
            if case let .bonjour(record) = result.metadata { item.txt.merge(record.dictionary) { old, _ in old } }
            item.endpoints.insert(result.endpoint)
            found[name] = item
        }
        for (name, service) in services where found[name] == nil {
            service.resolving.cancel()
            services[name] = nil
        }
        for (name, item) in found.sorted(by: { $0.key < $1.key }) {
            let advert = LanDiscovery.Advert(service: name, txt: item.txt)
            if services[name]?.endpoints == item.endpoints {
                services[name]?.advert = advert
            } else if services[name] != nil || services.count < LanDiscovery.maxServices {
                services[name]?.resolving.cancel()
                services[name] = Service(
                    advert: advert, endpoints: item.endpoints, address: services[name]?.address,
                    resolving: resolve(name, Array(item.endpoints))
                )
            }
        }
        publish()
    }

    /// 刚上线的主机可能还没开始监听，隔几秒再试。
    private func resolve(_ name: String, _ endpoints: [NWEndpoint]) -> Task<Void, Never> {
        Task {
            for attempt in 0 ..< Self.resolveAttempts {
                if attempt > 0 {
                    do { try await Task.sleep(for: Self.resolveInterval) } catch { return }
                }
                for endpoint in endpoints {
                    let address = await ServiceResolver(endpoint).resolve()
                    guard !Task.isCancelled else { return }
                    guard let address else { continue }
                    services[name]?.address = address
                    publish()
                    return
                }
            }
        }
    }

    // MARK: - 事件

    /// 只列已解析出地址的设备：没有地址的连不上。内容没变就不发。
    private func publish(force: Bool = false) {
        let devices = LanDiscovery.devices(services.values.filter { $0.address != nil }.map(\.advert)).compactMap { advert in
            services[advert.service]?.address.map { (advert: advert, address: $0) }
        }
        let error: String? = switch fault {
        case .denied: shell.texts(.mobileDiagLocalNetHint)
        case .failed: shell.texts(.localServiceActionFailed)
        case nil: nil
        }
        let payload = LanDiscovery.json(devices, error: error)
        guard force || payload != published else { return }
        published = payload
        shell.interfaces.send(.lanFound, payload)
    }
}

/// 用一次性连接把 Bonjour 服务换成 IPv4 `host:port`：连得上的那个地址就是真正可达的。对端只看到一次立即关闭的连接。
private final class ServiceResolver {
    private static let timeout = Duration.seconds(6)

    private let connection: NWConnection
    private var continuation: CheckedContinuation<String?, Never>?

    init(_ endpoint: NWEndpoint) {
        let parameters = NWParameters.tcp
        if let ip = parameters.defaultProtocolStack.internetProtocol as? NWProtocolIP.Options { ip.version = .v4 }
        connection = NWConnection(to: endpoint, using: parameters)
    }

    /// 主机离线、只有 IPv6、超时或任务取消 → nil。
    func resolve() async -> String? {
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                guard !Task.isCancelled else { return continuation.resume(returning: nil) }
                self.continuation = continuation
                connection.stateUpdateHandler = { @Sendable [weak self] state in
                    MainActor.assumeIsolated { self?.stateDidChange(state) }
                }
                connection.start(queue: .main)
                Task { [weak self] in
                    do { try await Task.sleep(for: Self.timeout) } catch { return }
                    self?.finish(nil)
                }
            }
        } onCancel: {
            Task { @MainActor in finish(nil) }
        }
    }

    private func stateDidChange(_ state: NWConnection.State) {
        switch state {
        case .ready:
            guard case let .hostPort(.ipv4(address), port)? = connection.currentPath?.remoteEndpoint else { return finish(nil) }
            finish(LanDiscovery.address(ipv4: [UInt8](address.rawValue), port: port.rawValue))
        case .failed, .cancelled:
            finish(nil)
        default:
            break
        }
    }

    private func finish(_ address: String?) {
        guard let continuation else { return }
        self.continuation = nil
        connection.stateUpdateHandler = nil
        connection.cancel()
        continuation.resume(returning: address)
    }
}
