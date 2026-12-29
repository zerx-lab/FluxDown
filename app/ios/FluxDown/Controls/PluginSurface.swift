#if FULL_FLAVOR
    import NativeShell
    import ShellKit
    import UIKit
    import os

    /// 原生组件 `fluxdown.plugin`（CONTRACT §3.13）：一个插件界面，独立的 NSH 引擎。
    ///
    /// 协议、权限与跳转全在 TSX，这里只给授权与存储目录、双向转发。系统返回手势由引擎自己的页面栈接，
    /// 它退无可退时才轮到应用。
    final class PluginSurface: NshComponent {
        static let name = "fluxdown.plugin"

        /// `packages/plugin-ui/src/protocol.ts` 的 `HostCalls` 与 `HostPosts`；其余的名字 NSH 直接拒绝。
        private static let hostNames = [
            "fluxdown.call", "fluxdown.invoke", "portable.event", "portable.image",
            "fluxdown.toast", "fluxdown.close", "fluxdown.navigate", "fluxdown.copy", "fluxdown.openUrl", "fluxdown.contentWidth",
        ]
        /// 凑齐这些属性才载入。
        private static let loadProps: Set<String> = ["app", "scope", "capabilities", "params"]
        /// 报错时还什么都没画，等这么久再下结论。
        private static let firstFrameGrace = Duration.seconds(1)

        /// 停下后为 nil：引擎随视图释放，释放时写完存储。
        private var engine: NshAppView?
        let view = UIView()

        private let context: NshComponentContext
        private var props: [String: String] = [:]
        /// 数据归属与包，见 `belongs(to:)`。
        private var owners: [String] = []
        /// 只载入一次，之后改属性不理会。
        private var isStarted = false
        /// 起不来或已停止。
        private var isStopped = false
        /// 画出过内容，见 `noteDrawn`。
        private var hasDrawn = false
        private var launch: PluginStore.Launch?
        /// 应用发来、TSX 还没用 `reply` 答复的调用。
        private var pending: [String: NshHostReply] = [:]
        private var lastCall = 0

        init(_ context: NshComponentContext) {
            self.context = context
            let engine = NshAppView()
            self.engine = engine
            engine.frame = view.bounds
            engine.autoresizingMask = [.flexibleWidth, .flexibleHeight]
            view.addSubview(engine)
            // 与 Android 的插件组件相同。
            engine.limits = NshLimits(memoryMB: 256, callBudget: 4, maxNodes: 200_000)
            engine.onError = { [weak self] message in self?.engineDidFail(message) }
            for name in Self.hostNames {
                engine.handle(name) { [weak self] data, reply in self?.forward(name, data, reply) }
            }
        }

        isolated deinit {
            rejectPending("the plugin interface closed")
            if let launch { Task { await PluginStore.shared.close(launch) } }
        }

        /// 跟随本设备的外观与语言。
        func apply(_ prefs: DevicePrefs) {
            guard let engine else { return }
            let style = prefs.interfaceStyle
            if engine.appearance != style { engine.appearance = style }
            let locale = prefs.locale.map(Locale.init(identifier:))
            if engine.locale != locale { engine.locale = locale }
        }

        /// 数据归属或包在 `scopes` 之下。
        func belongs(to scopes: [String]) -> Bool {
            owners.contains { owner in scopes.contains { owner == $0 || owner.hasPrefix($0 + "/") } }
        }

        /// 停下，等引擎写完存储并释放。自动释放池可能让它多活一会儿。
        func remove() async {
            weak let released = engine
            fail("the plugin was removed")
            for _ in 0..<100 where released != nil { try? await Task.sleep(for: .milliseconds(20)) }
        }

        // MARK: - 来自界面

        func setProp(_ name: String, _ value: Any?) {
            guard !isStarted, Self.loadProps.contains(name) else { return }
            props[name] = value as? String
            guard let app = props["app"], let scope = props["scope"], let capabilities = props["capabilities"],
                let params = props["params"]
            else { return }
            isStarted = true
            props = [:]
            owners = [app, scope]
            Task { [weak self] in
                do {
                    let launch = try await PluginStore.shared.open(app: app, scope: scope, capabilities: capabilities)
                    guard let self else {
                        await PluginStore.shared.close(launch)
                        return
                    }
                    self.launch = launch
                    if let engine, !isStopped { try load(launch, params: params, into: engine) }
                } catch {
                    ShellLog.interface.failure("load a plugin interface", error)
                    self?.fail((error as? BridgeFailure)?.message ?? error.localizedDescription)
                }
            }
        }

        func command(_ name: String, _ args: Any?) {
            guard let args = args as? [String: Any] else { return }
            switch name {
            case "reply":
                guard let id = args["id"] as? String, let reply = pending.removeValue(forKey: id) else { return }
                if let error = args["error"] as? String {
                    reply.reject(error)
                } else {
                    reply.resolve(args["value"])
                }
            case "send":
                if let event = args["name"] as? String { engine?.send(event, args["data"]) }
            default:
                break
            }
        }

        // MARK: - 引擎

        private func load(_ launch: PluginStore.Launch, params: String, into engine: NshAppView) throws {
            guard let params = try JSONValue(json: Data(params.utf8)).objectValue else {
                throw BridgeFailure.invalid("params must be a JSON object")
            }
            engine.params = params.mapValues(\.foundation)
            engine.storageDirectory = launch.storage
            engine.cacheOptions = NshCacheOptions(location: launch.imageCache.map { .directory($0) } ?? .off)
            try engine.grantCapabilities(launch.capabilities)
            try engine.loadBundle(at: launch.bundle)
        }

        private func forward(_ name: String, _ data: Any?, _ reply: NshHostReply) {
            guard !isStopped else {
                reply.reject("the plugin interface stopped")
                return
            }
            noteDrawn()
            lastCall += 1
            let id = String(lastCall)
            // `host.post` 没有人等答复。
            if !reply.isPost { pending[id] = reply }
            context.emit("call", ["id": id, "name": name, "data": data ?? NSNull()])
        }

        private func engineDidFail(_ message: String) {
            // 插件代码的报错可能带任何内容，公开的日志只记引擎停机。
            ShellLog.interface.info("plugin engine: \(message, privacy: .private)")
            if EngineFault.isFatal(message) {
                ShellLog.interface.error("plugin engine: \(EngineFault.publicSummary(message), privacy: .public)")
                fail(message)
                return
            }
            // NSH 只给一段文字：载入时抛错（应用没挂载）和运行中的异常分不开，区别是画没画出过东西。
            guard !noteDrawn() else { return }
            // 引擎在自己的线程上启动，启动阶段的异常可能先于首帧到达主线程，所以缓一下再看。
            Task { [weak self] in
                try? await Task.sleep(for: Self.firstFrameGrace)
                guard let self, !noteDrawn() else { return }
                ShellLog.interface.error("plugin engine: did not start")
                fail(message)
            }
        }

        /// 现在或此前画出过内容。层次是 `NshAppView` → NSH 的容器 → 载入时插入的引擎根视图，
        /// 应用挂载的视图才进根视图（NSH `embed.rs`、`view.rs` 的 `Inner::load`、`mount.rs` 的 `Mounter::new`）。
        @discardableResult
        private func noteDrawn() -> Bool {
            if !hasDrawn, let engine {
                hasDrawn = engine.subviews.contains { container in
                    container.subviews.contains { !$0.subviews.isEmpty }
                }
            }
            return hasDrawn
        }

        /// 只影响自己；不自动重载，由 TSX 显示原因与「重新打开」。
        private func fail(_ message: String) {
            guard !isStopped else { return }
            isStopped = true
            rejectPending("the plugin interface stopped")
            context.emit("error", ["message": message])
            // 可能正在引擎自己的回调里，留到下一拍再释放。
            guard let engine else { return }
            self.engine = nil
            engine.removeFromSuperview()
            DispatchQueue.main.async { withExtendedLifetime(engine) {} }
        }

        private func rejectPending(_ reason: String) {
            for reply in pending.values { reply.reject(reason) }
            pending = [:]
        }
    }
#endif
