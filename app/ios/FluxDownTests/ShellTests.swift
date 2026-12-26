import Foundation
import ShellKit
import Testing

@testable import FluxDown

struct ShellTests {
    /// 上次选定了语言，这次启动后第一次改偏好就是切回跟随系统：通知与提示框的文字也要跟着换。
    @Test func clearingTheChosenLanguageFollowsTheSystem() throws {
        let suite = "test.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let system = Shell(defaults: defaults).texts.language
        let chosen = system == "de" ? "fr" : "de"
        defaults.set(chosen, forKey: DevicePrefs.localeKey)

        let shell = Shell(defaults: defaults)
        #expect(shell.texts.language == chosen)
        try shell.prefs.set([DevicePrefs.localeKey: .null])
        #expect(shell.texts.language == system)
    }
}
