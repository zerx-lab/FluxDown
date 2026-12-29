import ShellKit
import Testing

@testable import FluxDown

struct CallCoverageTests {
    /// 只有契约标明 Android 专有的几组可以没有实现；商店版另外没有种子文件与插件。
    /// 领域忘了写进 `Domains.swift` 时编译照样通过，界面却只会收到 `unsupported`。
    @Test func everyOtherContractCallIsImplemented() {
        let absent = HostCall.allCases.filter { call in
            ["export.", "update.", "browser."].contains(where: call.rawValue.hasPrefix)
                || [.diagnosticsSharedLogs, .diagnosticsPickSharedLogs].contains(call)
                || AppInfo.isStore && (call.rawValue.hasSuffix("Torrents") || call.rawValue.hasPrefix("plugins."))
        }
        #expect(Set(HostCall.allCases).subtracting(Shell.shared.calls.registered) == Set(absent))
    }
}
