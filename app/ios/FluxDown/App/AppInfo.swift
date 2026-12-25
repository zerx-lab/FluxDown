import Foundation
import ShellKit
import os

enum AppInfo {
    nonisolated static let version =
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""

    /// 商店版不含 BT 与 eD2K：本机与远端主机都不登记、不接收、不提示。
    nonisolated static var isStore: Bool {
        #if FULL_FLAVOR
            false
        #else
            true
        #endif
    }

    nonisolated static var flavor: String { isStore ? "store" : "full" }
}

/// 系统日志。公开的内容会附进诊断报告，报告承诺不含链接、文件名、主机地址和账户信息。
///
/// 失败一律用 `Logger.failure` 记。其余日志里的字符串只有固定取值（枚举、错误码）才能标 `.public`；
/// 错误的 `message` 与 `localizedDescription` 不行。
enum ShellLog {
    nonisolated static let app = logger("app")
    nonisolated static let core = logger("core")
    nonisolated static let interface = logger("interface")

    nonisolated static func logger(_ category: String) -> Logger {
        Logger(subsystem: Bundle.main.bundleIdentifier ?? "com.fluxdown.app", category: category)
    }
}

extension Logger {
    /// 记一次失败：公开的只有动作与 `BridgeFailure.publicSummary`。
    ///
    /// `action` 只收字面量：拼进文件名或地址时编译不过。
    nonisolated func failure(_ action: StaticString, _ error: any Error, level: OSLogType = .error) {
        write(action.description, error, level)
    }

    nonisolated func failure(_ call: HostCall, _ error: any Error, level: OSLogType = .error) {
        write(call.rawValue, error, level)
    }

    private nonisolated func write(_ action: String, _ error: any Error, _ level: OSLogType) {
        let failure = BridgeFailure.wrap(error)
        log(level: level, "\(action, privacy: .public) failed: \(failure.publicSummary, privacy: .public)")
        // 原文另记一条，级别低于诊断报告收集的范围。
        info("\(action, privacy: .public): \(failure.message, privacy: .private)")
    }
}
