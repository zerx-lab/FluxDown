import UIKit

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    static func main() {
        LegacySceneState.discard()
        _ = UIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, NSStringFromClass(AppDelegate.self))
    }

    func application(
        _: UIApplication, didFinishLaunchingWithOptions _: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // 通知代理与后台任务都要在启动完成前登记；没有窗口的后台启动也走这里。
        Shell.shared.start()
        return true
    }
}

/// 旧版（SwiftUI）留下的窗口存档。
///
/// 系统把场景代理的类名存进应用容器，覆盖安装后仍按 `SwiftUI.AppSceneDelegate` 恢复窗口，而新版没有 SwiftUI 界面。
/// 启动前发现这样的存档就删掉，系统会按 Info.plist 重新建立窗口。
private enum LegacySceneState {
    static func discard() {
        let sessions = URL.libraryDirectory.appending(
            path: "Saved Application State/\(Bundle.main.bundleIdentifier ?? "").savedState/KnownSceneSessions",
            directoryHint: .isDirectory
        )
        guard let archive = try? Data(contentsOf: sessions.appending(path: "data.data")),
            archive.range(of: Data("SwiftUI.AppSceneDelegate".utf8)) != nil
        else { return }
        do {
            try FileManager.default.removeItem(at: sessions)
        } catch {
            ShellLog.app.failure("discard old scene sessions", error)
        }
    }
}
