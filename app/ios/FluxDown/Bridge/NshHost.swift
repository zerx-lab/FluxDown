import NativeShell
import ShellKit
import UIKit
import os

/// 一个 NSH 视图与外壳之间的桥：转发调用、发送事件、记录可见与就绪。
///
/// 这里不含任何领域逻辑；加调用请写领域（见 `ShellDomain`）。
final class NshHost {
    enum Phase {
        /// 已载入或即将载入，TSX 还没报告 `app.ready`。
        case loading
        /// TSX 已报告 `app.ready`，能处理唤起。
        case ready
        /// 引擎停下了在等用户重试，或窗口已关闭。画面可能还在，但不会再响应。
        case stopped
    }

    let view = NshAppView()
    private(set) var phase = Phase.loading
    var isReady: Bool { phase == .ready }
    /// 所在窗口在前台。
    private(set) var isVisible = false
    private(set) var lastUsed = ContinuousClock.now
    /// TSX 状态每作废一次就加一，见 `HostRequest.isCurrent`。
    private(set) var generation = 0

    private let shell: Shell
    private var reloads = ReloadBudget()
    private var visibilityWaiters: [CheckedContinuation<Void, Never>] = []
    #if FULL_FLAVOR
        /// 这个界面里现有的插件界面：跟随本设备的外观与语言。
        private let pluginSurfaces = NSHashTable<PluginSurface>.weakObjects()
    #endif

    init(shell: Shell) {
        self.shell = shell
        view.limits = NshLimits(memoryMB: 512, callBudget: 4, maxNodes: 200_000)
        view.onError = { [weak self] message in self?.engineDidFail(message) }
        for call in HostCall.allCases {
            view.handle(call.rawValue) { [weak self] data, reply in self?.dispatch(call, data, reply) }
        }
        view.register(component: PasteButton.name) { PasteButton($0) }
        for control in SystemControl.allCases {
            view.register(component: control.component) { control.make($0) }
        }
        #if FULL_FLAVOR
            view.register(component: PluginSurface.name) { [weak self] context in
                let surface = PluginSurface(context)
                if let self {
                    surface.apply(self.shell.prefs.current)
                    pluginSurfaces.add(surface)
                }
                return surface
            }
        #endif
        apply(shell.prefs.current)
        shell.interfaces.add(self)
    }

    // MARK: - 调用与事件

    private func dispatch(_ call: HostCall, _ data: Any?, _ reply: NshHostReply) {
        guard let handler = shell.calls[call] else {
            reply.reject(BridgeFailure.unsupported(call.rawValue).jsonText)
            return
        }
        // 在这里取，不能等任务开始：那时界面可能已经换了一份。
        let generation = generation
        // 主线程上的任务按创建次序开始，同一界面的调用因此保持先后。
        Task {
            do {
                guard let value = JSONValue(data) else { throw BridgeFailure.invalid("arguments must be JSON") }
                let request = HostRequest(arguments: try CallArguments(value), interface: self, generation: generation)
                reply.resolve(try await handler(request).foundation)
            } catch {
                let failure = shell.texts.failure(error)
                // 界面只显示 `text` 或按错误码说明，原因只有这里会记。
                if failure.code != .cancelled { ShellLog.interface.failure(call, failure, level: .default) }
                reply.reject(failure.jsonText)
            }
        }
    }

    /// 发事件给这一个界面；它还没开始监听时由 NSH 保留。
    /// 停下的界面不发：NSH 会留给下一次载入，而那时的界面自己会取最新状态。
    func send(_ event: HostEvent, _ data: JSONValue) {
        if phase != .stopped { view.send(event.rawValue, data.foundation) }
    }

    func markReady() {
        phase = .ready
        shell.interfaces.didBecomeReady(self)
    }

    // MARK: - 载入

    /// 载入界面；停下之后可以再次载入。
    func load() {
        phase = .loading
        view.params = launchParams.mapValues(\.foundation)
        do {
            guard let url = Bundle.main.url(forResource: "bundle", withExtension: "nshc", subdirectory: "nsh") else {
                throw CocoaError(.fileNoSuchFile)
            }
            try view.loadBundle(at: url)
        } catch {
            phase = .stopped
            ShellLog.interface.failure("load the interface", error, level: .fault)
            // 首次载入时视图还没进窗口，等这一轮布局结束才弹得出提示。
            Task { offerReload() }
        }
    }

    /// CONTRACT §3.1。
    private var launchParams: [String: JSONValue] {
        let prefs = shell.prefs.current
        return [
            "platform": "ios",
            "osVersion": .string(UIDevice.current.systemVersion),
            "apiLevel": nil,
            "appVersion": .string(AppInfo.version),
            "flavor": .string(AppInfo.flavor),
            "surface": "main",
            "deviceName": .string(UIDevice.current.name),
            "prefs": prefs.json,
            "locale": JSONValue(optional: prefs.locale),
            "systemLocales": .array(Locale.preferredLanguages.map(JSONValue.string)),
            "controls": .array(SystemControl.allCases.map { .string($0.rawValue) }),
        ]
    }

    private func engineDidFail(_ message: String) {
        ShellLog.interface.error("engine: \(EngineFault.publicSummary(message), privacy: .public)")
        ShellLog.interface.info("engine: \(message, privacy: .private)")
        guard EngineFault.isFatal(message), phase != .stopped else { return }
        // 先收回它占用的会话与常亮，新的唤起改为排队；用户可能过很久才点重试。
        reset()
        if reloads.allows(at: .now) { load() } else { offerReload() }
    }

    /// 自动重载救不回来：让用户决定何时再试。下载由外壳继续，不受影响。
    private func offerReload() {
        guard let presenter else { return }
        let texts = shell.texts
        let alert = UIAlertController(title: texts(.accountErrorUnknown), message: nil, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: texts(.mobileRetry), style: .default) { [weak self] _ in self?.load() })
        presenter.present(alert, animated: true)
    }

    // MARK: - 状态

    /// 跟随窗口进出前台。不可见时 `wire` 停止拉取。
    func setVisible(_ visible: Bool) {
        guard visible != isVisible else { return }
        isVisible = visible
        send(.lifecycle, ["visible": .bool(visible)])
        if visible { resumeWaiters() }
        shell.interfaces.visibilityChanged.send(self)
    }

    #if FULL_FLAVOR
        /// 插件被卸载或主机被移除：停掉它们的界面，返回时引擎已经释放。
        func removePlugins(scopes: [String]) async {
            for surface in pluginSurfaces.allObjects where surface.belongs(to: scopes) { await surface.remove() }
        }
    #endif

    func markUsed() { lastUsed = .now }

    /// 等到界面可见；它停下或关闭时也返回，所以之后要再确认自己等的东西还在。
    func untilVisible() async {
        guard !isVisible, phase != .stopped else { return }
        await withCheckedContinuation { visibilityWaiters.append($0) }
    }

    private func resumeWaiters() {
        let waiters = visibilityWaiters
        visibilityWaiters = []
        for waiter in waiters { waiter.resume() }
    }

    func apply(_ prefs: DevicePrefs) {
        let style = prefs.interfaceStyle
        if view.appearance != style { view.appearance = style }
        // 系统面板（分享、选择器、提示框）跟随同一外观。
        view.window?.overrideUserInterfaceStyle = style
        let locale = prefs.locale.map(Locale.init(identifier:))
        if view.locale != locale { view.locale = locale }
        #if FULL_FLAVOR
            for surface in pluginSurfaces.allObjects { surface.apply(prefs) }
        #endif
    }

    /// 弹出系统面板的控制器：所在窗口最上层。界面不在窗口里时为 nil。
    var presenter: UIViewController? {
        guard var top = view.window?.rootViewController else { return nil }
        while let next = top.presentedViewController, !next.isBeingDismissed { top = next }
        return top
    }

    // 页面自己决定状态栏与方向；NSH 按应用汇总，不分窗口。
    static var statusBarStyle: UIStatusBarStyle { NshAppView.preferredStatusBarStyle }
    static var isStatusBarHidden: Bool { NshAppView.prefersStatusBarHidden }
    static var statusBarAnimation: UIStatusBarAnimation { NshAppView.preferredStatusBarUpdateAnimation }
    static var orientations: UIInterfaceOrientationMask? { NshAppView.supportedInterfaceOrientations }

    /// 窗口关闭。
    func close() {
        isVisible = false
        shell.interfaces.remove(self)
        reset()
    }

    /// TSX 状态没有了：释放它名下的一切。
    private func reset() {
        phase = .stopped
        generation += 1
        shell.interfaceDidReset(self)
        resumeWaiters()
    }
}

extension DevicePrefs {
    /// 应用内选定的外观。
    var interfaceStyle: UIUserInterfaceStyle {
        switch themeMode {
        case .system: .unspecified
        case .light: .light
        case .dark: .dark
        }
    }
}
