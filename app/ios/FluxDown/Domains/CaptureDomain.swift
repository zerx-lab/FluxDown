import ShellKit
import UIKit
import os

/// 外部唤起（CONTRACT §3.7）：识别其他应用交来的链接与文件、免打扰处理、排队交给界面确认。
///
/// 处理过程属于进程：界面还没就绪、关闭或重新载入时，唤起都不会丢。
final class CaptureDomain: ShellDomain {
    private enum Incoming {
        case link(CaptureRequest)
        #if FULL_FLAVOR
            case torrents([TorrentInbox.Document])
        #endif
    }

    /// 等主机的结果。
    private enum Readiness {
        /// 已连上；连接由调用者释放。
        case live(HostLink)
        /// 等待期间切换了主机。
        case switched
        case failed(BridgeFailure)
    }

    /// 正在建立的连接。放弃等待后才连上的，由建立它的任务释放。
    private final class Connecting {
        var link: HostLink?
        var failure: BridgeFailure?
        var isAbandoned = false

        var state: CaptureHostWait.Connection {
            if let failure { return .failed(failure) }
            guard let link else { return .opening }
            if link.projection.isLive { return .live }
            return link.isEnded ? .ended : .reconnecting
        }
    }

    #if FULL_FLAVOR
        private static let extraPrefixes = ["magnet:?", "ed2k://"]
        private let torrents: TorrentInbox
    #else
        private static let extraPrefixes: [String] = []
    #endif

    /// 从收到唤起算起，一批唤起不会逐条超时。
    private static let hostTimeout = Duration.seconds(15)

    private let shell: Shell
    private let log = ShellLog.logger("capture")

    private var intake: [(item: Incoming, arrivedAt: ContinuousClock.Instant)] = []
    private var isProcessing = false
    private var hostWaiters: [CheckedContinuation<Void, Never>] = []

    private var queue = CaptureQueue()
    private var isDeliveryScheduled = false

    private var settlements: [CaptureSettlement] = []
    private var notice: String?
    private weak var noticeAlert: UIAlertController?

    init(_ shell: Shell) {
        self.shell = shell
        #if FULL_FLAVOR
            torrents = TorrentInbox(shell)
        #endif
        shell.openedURLs.observe { [unowned self] in receive($0) }
        shell.links.changed.observe { [unowned self] _ in hostDidChange() }
        shell.hosts.changed.observe { [unowned self] _ in hostDidChange() }
        shell.interfaces.ready.observe { [unowned self] _ in interfaceDidChange() }
        shell.interfaces.visibilityChanged.observe { [unowned self] _ in interfaceDidChange() }
    }

    func register(_ calls: CallTable) {
        calls.on(.captureDone) { [unowned self] request in
            try finish(
                request.arguments.string("id"), result: request.arguments.string("result"), by: request.interface
            )
            return .null
        }
        #if FULL_FLAVOR
            calls.on(.filesPickTorrents) { [unowned self] request in
                ["files": .array(try await torrents.pick(for: request).map(\.json))]
            }
            calls.on(.filesSubmitTorrents) { [unowned self] request in try await torrents.submit(request.arguments) }
        #endif
    }

    func interfaceDidReset(_ interface: NshHost) {
        #if FULL_FLAVOR
            torrents.discardAll(of: interface)
        #endif
        queue.release(ObjectIdentifier(interface))
        deliverNext()
    }

    private func interfaceDidChange() {
        deliverNext()
        sendSettlements()
        presentNotice()
    }

    // MARK: - 接收

    private func receive(_ contexts: [UIOpenURLContext]) {
        let files = contexts.filter(\.url.isFileURL)
        for context in contexts where !context.url.isFileURL { receive(context.url) }
        guard !files.isEmpty else { return }
        #if FULL_FLAVOR
            let documents = files.filter { $0.url.pathExtension.lowercased() == "torrent" }
                .map { TorrentInbox.Document(url: $0.url, isCopy: !$0.options.openInPlace) }
            if documents.count < files.count { show(shell.texts(.unsupportedDropHint)) }
            if !documents.isEmpty { enqueue(.torrents(documents)) }
        #else
            show(shell.texts(.unsupportedDropHintGeneric))
        #endif
    }

    private func receive(_ url: URL) {
        guard var request = CaptureRequest.parse(url, extraPrefixes: Self.extraPrefixes) else { return }
        // 其他主机上的路径在这里无从校验。
        if request.saveDir != nil { request.saveDirState = .confirm }
        // 不进处理队列：前面的唤起可能还在等主机。
        if request.isTextOnly { offer([request]) } else { enqueue(.link(request)) }
    }

    private func enqueue(_ item: Incoming) {
        intake.append((item, .now))
        guard !isProcessing else { return }
        isProcessing = true
        Task { await processIntake() }
    }

    /// 逐个处理，保持先后。用户常常唤起后立刻回到来源应用，因此向系统申请把手上的做完。
    private func processIntake() async {
        let grace = BackgroundGrace()
        while !intake.isEmpty {
            let next = intake.removeFirst()
            switch next.item {
            case let .link(request): await process(request, arrivedAt: next.arrivedAt)
            #if FULL_FLAVOR
                case let .torrents(documents): await process(documents)
            #endif
            }
        }
        isProcessing = false
        grace.end()
    }

    #if FULL_FLAVOR
        private func process(_ documents: [TorrentInbox.Document]) async {
            let (tokens, failure) = await torrents.receive(documents)
            // 种子暂存给出的失败都有 `text`。
            if let text = failure?.text { show(text) }
            if !tokens.isEmpty { offer([CaptureRequest(torrents: tokens)]) }
        }
    #endif

    private func process(_ received: CaptureRequest, arrivedAt: ContinuousClock.Instant) async {
        var request = received
        let hostId = shell.hosts.roster.currentId
        let deadline = arrivedAt + Self.hostTimeout
        switch await readiness(of: hostId, whileCurrent: hostId, until: deadline) {
        case .switched:
            offerConfirmation(request)
        case let .failed(failure):
            offerConfirmation(request, failure: failure)
        case let .live(link):
            defer { shell.links.release(link) }
            if link.isLocal { await checkSaveDir(&request, link) }
            let needsPhone = thisPhone().map { CapturePlan.needsPhone(request, host: link.projection, phone: $0) }
            if needsPhone == true { await waitForPhone(whileCurrent: hostId, until: deadline) }
            // 等待期间切换过主机就不再替用户决定下到哪里。
            guard shell.hosts.roster.currentId == hostId else { return offerConfirmation(request) }
            let plan = CapturePlan.make(request, host: link.projection, phone: thisPhone())
            switch plan {
            case let .confirm(groups): offer(groups)
            case let .create(task): await create(task, for: request, on: link)
            case let .createOnPhone(task):
                guard let local = shell.links.local else { return offerConfirmation(request) }
                await create(task, for: request, on: local)
            case let .dispatch(order): await dispatch(order, for: request, on: link)
            }
        }
    }

    /// 当前主机就是本机时为 nil。
    private func thisPhone() -> ThisPhone? {
        let hostId = shell.hosts.roster.currentId
        guard hostId != HostRoster.localId else { return nil }
        var credential: String?
        do throws(BridgeFailure) {
            credential = try shell.hosts.credential(hostId)
        } catch {
            log.failure("read the host credential", error)
        }
        return ThisPhone(credential: credential, local: shell.links.local?.projection)
    }

    /// 冷启动时远端可能比本机引擎先连上。没等到就按本机没连上处理。
    private func waitForPhone(whileCurrent hostId: String, until deadline: ContinuousClock.Instant) async {
        // 本机的连接由 `HostLinks` 一直持有，这里不用留着。
        if case let .live(local) = await readiness(of: HostRoster.localId, whileCurrent: hostId, until: deadline) {
            shell.links.release(local)
        }
    }

    // MARK: - 等主机

    /// 等 `hostId` 连上；期间当前主机不再是 `currentId` 就不等了。
    private func readiness(
        of hostId: String, whileCurrent currentId: String, until deadline: ContinuousClock.Instant
    ) async -> Readiness {
        let connecting = Connecting()
        Task {
            do throws(BridgeFailure) {
                let link = try await shell.links.acquire(hostId)
                if connecting.isAbandoned { shell.links.release(link) } else { connecting.link = link }
            } catch {
                connecting.failure = error
            }
            hostDidChange()
        }
        let timer = Task {
            do { try await Task.sleep(until: deadline, clock: .continuous) } catch { return }
            hostDidChange()
        }
        defer { timer.cancel() }
        var wait = CaptureHostWait()
        while true {
            let link = connecting.link
            let step = wait.next(
                connecting.state, isCurrentHost: shell.hosts.roster.currentId == currentId,
                isExpired: ContinuousClock.now >= deadline
            )
            switch step {
            case .wait: break
            case .retry: link?.retryNow()
            case .ready: if let link { return .live(link) }
            case .switched:
                abandon(connecting)
                return .switched
            case let .failed(failure):
                abandon(connecting)
                return .failed(failure)
            }
            await withCheckedContinuation { hostWaiters.append($0) }
        }
    }

    private func abandon(_ connecting: Connecting) {
        connecting.isAbandoned = true
        if let link = connecting.link { shell.links.release(link) }
    }

    private func hostDidChange() {
        guard !hostWaiters.isEmpty else { return }
        let waiters = hostWaiters
        hostWaiters = []
        for waiter in waiters { waiter.resume() }
    }

    // MARK: - 免打扰

    private func create(_ task: SilentTask, for request: CaptureRequest, on link: HostLink) async {
        // 指定的目录在校验时已经试过。
        if link.isLocal, request.saveDir == nil, await !SaveDirectory.isWritable(task.saveDir) {
            let failure = shell.texts.failure(.ioError, .appFailPermission)
            return offerConfirmation(request, failure: failure)
        }
        do throws(BridgeFailure) {
            let result = try await link.invoke(SilentTask.method, task.params)
            settle(CaptureSettlement(.created, hostId: link.hostId, taskId: result["taskId"]?.stringValue))
        } catch {
            if CaptureDelivery.isCreateUncertain(error, isRemote: !link.isLocal) {
                settle(CaptureSettlement(.uncertain, hostId: link.hostId))
            } else {
                offerConfirmation(request, failure: error)
            }
        }
    }

    private func dispatch(_ order: DispatchOrder, for request: CaptureRequest, on link: HostLink) async {
        do throws(BridgeFailure) {
            _ = try await link.invoke(order.method, order.params)
            settle(CaptureSettlement(.sent, hostId: link.hostId, target: order.target))
        } catch {
            if CaptureDelivery.isDispatchUncertain(error) {
                settle(CaptureSettlement(.uncertain, hostId: link.hostId, target: order.target))
            } else {
                // 确定没有送达：仍预选规则命中的设备。
                var request = request
                request.suggestedTarget = order.target
                request.routingError = .dispatchFailed
                offer([request], failure: error)
            }
        }
    }

    private func checkSaveDir(_ request: inout CaptureRequest, _ link: HostLink) async {
        guard let requested = request.saveDir else { return }
        let checked = await SaveDirectory.check(requested, trusted: link.projection.usedSaveDirs)
        request.saveDir = checked.path
        request.saveDirState = checked.state
    }

    private func settle(_ settlement: CaptureSettlement) {
        log.info("silent \(settlement.result.rawValue, privacy: .public)")
        settlements.append(settlement)
        sendSettlements()
    }

    /// 只发给看得见的界面；都不可见时留到用户回来。
    private func sendSettlements() {
        guard !settlements.isEmpty, let target = shell.interfaces.target, target.isVisible else { return }
        let waiting = settlements
        settlements = []
        for settlement in waiting { target.send(.captureSettled, settlement.json) }
    }

    // MARK: - 交给界面

    /// 设备规则取当前主机的。
    private func offerConfirmation(_ request: CaptureRequest, failure: BridgeFailure? = nil) {
        let host = shell.links.current?.projection ?? HostProjection()
        offer(CapturePlan.confirmation(request, host: host, phone: thisPhone()), failure: failure)
    }

    private func offer(_ requests: [CaptureRequest], failure: BridgeFailure? = nil) {
        if let failure { log.failure("silent capture", failure, level: .default) }
        for var request in requests {
            if let failure { request.failure = failure }
            queue.offer(request, at: .now)
        }
        deliverNext()
    }

    /// 只交给看得见的界面：交给后台窗口的请求，用户在眼前的窗口里看不到。都不可见时留到用户回来。
    private func deliverNext() {
        guard let target = shell.interfaces.target, target.isVisible else { return }
        switch queue.next(for: ObjectIdentifier(target), at: .now) {
        case .idle: break
        case let .wait(instant): scheduleDelivery(at: instant)
        case let .deliver(request): target.send(.capture, request.json)
        }
    }

    private func scheduleDelivery(at instant: ContinuousClock.Instant) {
        guard !isDeliveryScheduled else { return }
        isDeliveryScheduled = true
        Task {
            // 这个任务从不取消，睡眠不会提前结束。
            try? await Task.sleep(until: instant, clock: .continuous)
            isDeliveryScheduled = false
            deliverNext()
        }
    }

    private func finish(_ id: String, result: String, by interface: NshHost) throws(BridgeFailure) {
        guard ["created", "dismissed", "failed"].contains(result) else { throw .invalid("unknown result") }
        guard let request = queue.finish(id, by: ObjectIdentifier(interface)) else {
            throw BridgeFailure(.notFound, "capture not found")
        }
        #if FULL_FLAVOR
            // 失败的留着，界面还可以再提交。
            if result != "failed" { torrents.discard(request.torrents.map(\.token)) }
        #else
            _ = request
        #endif
        deliverNext()
    }

    // MARK: - 提示

    private func show(_ message: String) {
        notice = message
        presentNotice()
    }

    /// 冷启动时窗口还没准备好，等界面就绪再弹。连续的提示只保留最后一条。
    private func presentNotice() {
        guard let message = notice, let presenter = shell.interfaces.presenter else { return }
        notice = nil
        if let noticeAlert, noticeAlert.presentingViewController != nil {
            noticeAlert.message = message
            return
        }
        let alert = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: shell.texts(.confirm), style: .default))
        noticeAlert = alert
        presenter.present(alert, animated: true)
    }
}

/// 应用退到后台后仍让手上的请求发完；系统收回时间时自动结束。
private final class BackgroundGrace {
    private var id = UIBackgroundTaskIdentifier.invalid

    init() {
        id = UIApplication.shared.beginBackgroundTask(withName: "capture") { [weak self] in self?.end() }
    }

    func end() {
        guard id != .invalid else { return }
        UIApplication.shared.endBackgroundTask(id)
        id = .invalid
    }
}
