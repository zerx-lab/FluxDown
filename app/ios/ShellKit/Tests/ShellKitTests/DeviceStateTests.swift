import Foundation
import Testing

@testable import ShellKit

/// 覆盖安装后主机不丢：这里的 JSON 是旧版写进 `UserDefaults` 的原样。
struct HostRosterTests {
    private let legacy = Data(
        """
        [{"id":"0b2c","name":"NAS","endpoint":"http://192.168.1.5:17800"},
         {"id":"77aa","name":"书房电脑","endpoint":"ws://10.0.0.2:17800","linkFingerprint":"f1f2"}]
        """.utf8
    )

    @Test func readsTheOldFormat() throws {
        let roster = try HostRoster(listData: legacy, currentRemote: "77aa")
        #expect(roster.hosts.map(\.name) == ["NAS", "书房电脑"])
        #expect(roster.hosts.map(\.linkFingerprint) == [nil, "f1f2"])
        #expect(roster.currentId == "77aa")
        // 写回后仍是同一批主机。
        #expect(try HostRoster(listData: roster.encodedList(), currentRemote: roster.currentRemote) == roster)
    }

    @Test func oneDamagedEntryDoesNotLoseTheOthers() throws {
        let data = Data(#"[{"id":"a"},{"id":"b","name":"NAS","endpoint":"http://nas:17800","isLocal":false},7]"#.utf8)
        #expect(try HostRoster(listData: data, currentRemote: nil).hosts.map(\.id) == ["b"])
        #expect(throws: (any Error).self) { try HostRoster(listData: Data("{".utf8), currentRemote: nil) }
    }

    @Test func currentFallsBackToThisDevice() throws {
        #expect(try HostRoster(listData: legacy, currentRemote: "gone").currentId == HostRoster.localId)
        #expect(try HostRoster(listData: nil, currentRemote: "0b2c").currentId == HostRoster.localId)

        var roster = try HostRoster(listData: legacy, currentRemote: "0b2c")
        _ = try roster.remove("0b2c")
        #expect(roster.currentId == HostRoster.localId)
        #expect(roster.currentRemote == nil)
        #expect(throws: BridgeFailure.self) { try roster.setCurrent("0b2c") }
    }

    /// 重新配对同一台电脑只更新地址，不多出一台，也不覆盖用户起的名字。
    @Test func pairingTheSameMachineAgainUpdatesInPlace() throws {
        var roster = try HostRoster(listData: legacy, currentRemote: nil)
        let host = roster.add(name: "DESKTOP-1", endpoint: "ws://10.0.0.9:17800", linkFingerprint: "f1f2")
        #expect(host.id == "77aa")
        #expect(host.name == "书房电脑")
        #expect(roster.hosts.map(\.endpoint) == ["http://192.168.1.5:17800", "ws://10.0.0.9:17800"])
    }

    @Test(arguments: [
        ("100.64.0.7:17800", "100.64.0.7"), ("https://nas.example.com/flux", "nas.example.com"),
        ("http://[fe80::1]:17800", "fe80::1"),
    ])
    func unnamedHostUsesItsAddress(endpoint: String, name: String) {
        var roster = HostRoster()
        let host = roster.add(name: "  ", endpoint: endpoint, linkFingerprint: nil)
        #expect(host.name == name)
    }
}

struct DevicePrefsTests {
    /// 名册与系统写进同一个域的键不能交给 TSX，也不能被它改掉。
    @Test func onlySharedKeysAreVisible() {
        let prefs = DevicePrefs(stored: [
            "mobile.bg_continue": false, "ui.downloads.collapsed_groups": ["a", "b"], "hosts.remotes": Data("[]".utf8),
            "hosts.lastRemote": "0b2c", "AppleLanguages": ["zh-Hans"],
        ])
        #expect(prefs.values == ["mobile.bg_continue": false, "ui.downloads.collapsed_groups": #"["a","b"]"#])
        #expect(!prefs.continuesInBackground)
    }

    @Test func foreignKeysAndNestedValuesAreRefused() {
        #expect(throws: BridgeFailure.self) { try DevicePrefs.validate(["hosts.lastRemote": "x"]) }
        #expect(throws: BridgeFailure.self) { try DevicePrefs.validate(["ui.a": 1, "ui.b": ["x"]]) }
        #expect(throws: Never.self) { try DevicePrefs.validate(["ui.a": 1, "mobile.locale": nil]) }
    }

    /// 旧版没有的键与写坏的值都按默认处理，不影响通知与续跑。
    @Test func unknownValuesFallBackToDefaults() {
        let prefs = DevicePrefs(stored: [
            "mobile.speed_unit": "knots", "appearance.theme_mode": "", "mobile.locale": "", "mobile.notify_on_fail": "yes",
        ])
        #expect(prefs.format == ShellFormat(sizeUnits: .legacy, speedUnit: .bytes))
        #expect(prefs.themeMode == .system)
        #expect(prefs.locale == nil)
        #expect(prefs.notifiesFailure)
        #expect(prefs.continuesInBackground)
    }
}

struct EngineFaultTests {
    /// 前三条是 NSH 0.11 停机时的原文片段；普通异常只报告，引擎继续运行。
    @Test(arguments: [
        ("the app used more than its memory limit (512 MB) and was stopped. Keep large data out of JS", true),
        ("the app created more than 2147483647 views and was stopped: NSH node ids ran out.", true),
        ("InternalError: out of memory\n    at render (App.tsx:3)", true),
        ("TypeError: cannot read property 'name' of undefined\n    at Row (Row.tsx:12)", false),
        ("the call took longer than 4 s and was interrupted", false),
    ])
    func onlyAStoppedEngineIsFatal(message: String, fatal: Bool) {
        #expect(EngineFault.isFatal(message) == fatal)
    }

    /// 堆栈与后续行可能带用户数据。
    @Test func logsOnlyTheFirstLine() {
        #expect(EngineFault.publicSummary("TypeError: x\n  at https://host/a?token=1") == "TypeError: x")
        #expect(EngineFault.publicSummary("TypeError: " + String(repeating: "a", count: 5000)).count == 200)
        #expect(EngineFault.publicSummary("Uncaught BridgeError: cannot delete /downloads/a.mkv") == "BridgeError")
        #expect(EngineFault.publicSummary("cannot reach nas.example.com") == "unknown error")
    }

    @Test func reloadsStopWhenTheyDoNotHelp() {
        var budget = ReloadBudget()
        let start = ContinuousClock.now
        let allowed = [0, 5, 10, 120].map { budget.allows(at: start + .seconds($0)) }
        #expect(allowed == [true, true, false, true])
    }
}
