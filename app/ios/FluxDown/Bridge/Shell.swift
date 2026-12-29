import Foundation
import ShellKit
import UIKit
import os

/// 外壳的公共部分，进程内一个。领域从这里取主机、偏好、界面与前后台状态。
///
/// 全部状态在主线程上读写；耗时的事放进 `@concurrent` 函数。
final class Shell {
    /// 供 `AppDelegate` 与 `SceneDelegate` 使用（它们由系统创建，无法注入）；其余代码一律用传入的实例。
    static let shared = Shell()

    /// 应用级前后台状态。
    let lifecycle = AppLifecycle()
    /// 现有的界面：发事件、问有没有可见界面、取弹出系统面板的位置。
    let interfaces = Interfaces()
    /// 本设备偏好。
    let prefs: PrefsStore
    /// 已保存的主机、当前主机与访问凭据。
    let hosts: HostStore
    /// 主机连接与状态投影：`links.current`、`links.local`、`links.changed`。
    let links: HostLinks
    /// TSX 打开的会话：由 `sessionId` 找到主机连接。
    let sessions: CoreSessions
    /// 其他应用要求打开的链接与文件。冷启动时的也从这里来。
    let openedURLs = Channel<[UIOpenURLContext]>()
    let calls = CallTable()

    /// 外壳自己显示的文字，跟随应用内选定的语言。
    private(set) var texts: ShellTexts
    /// `texts` 载入时选定的语言；nil = 跟随系统。
    private var appliedLocale: String?

    private var domains: [any ShellDomain] = []

    init(defaults: UserDefaults = .standard) {
        let core = CoreClient()
        prefs = PrefsStore(defaults: defaults)
        hosts = HostStore(defaults: defaults)
        links = HostLinks(core: core, hosts: hosts, lifecycle: lifecycle)
        sessions = CoreSessions(links: links)
        appliedLocale = prefs.current.locale
        texts = Self.loadTexts(prefs.current.locale)
        prefs.changed.observe { [unowned self] prefs in apply(prefs) }
    }

    /// 应用启动时调用一次，早于任何界面。
    func start() {
        lifecycle.start()
        domains = Domains.all.map { $0.init(self) }
        for domain in domains { domain.register(calls) }
        links.start()
    }

    func interfaceDidReset(_ interface: NshHost) {
        sessions.closeAll(of: interface)
        for domain in domains { domain.interfaceDidReset(interface) }
    }

    private func apply(_ prefs: DevicePrefs) {
        if prefs.locale != appliedLocale {
            appliedLocale = prefs.locale
            texts = Self.loadTexts(prefs.locale)
        }
        for interface in interfaces.all { interface.apply(prefs) }
        interfaces.send(.prefsChanged, ["values": prefs.json])
    }

    private static func loadTexts(_ locale: String?) -> ShellTexts {
        let directory = Bundle.main.bundleURL.appendingPathComponent("shell-strings", isDirectory: true)
        do {
            return try ShellTexts(directory: directory, selected: locale, preferred: Locale.preferredLanguages)
        } catch {
            // 只有打包漏了词典才会到这里：文案退化为键名，功能不受影响。
            ShellLog.app.failure("load the shell strings", error, level: .fault)
            return ShellTexts(language: "en", table: [:])
        }
    }
}
