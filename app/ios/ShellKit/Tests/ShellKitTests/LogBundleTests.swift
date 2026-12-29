import Foundation
import Testing

@testable import ShellKit

struct LogBundleTests {
    @Test(arguments: [
        ("agent.log", true), ("agent.log.1", true), ("fluxdown_2026-12-24.2.log", true),
        ("agent.log.", false), ("agent.log.gz", false), ("fluxdown.db", false), ("catalog", false),
    ])
    func onlyLogFilesAreRead(name: String, expected: Bool) {
        #expect(LogBundle.isLog(name) == expected)
    }

    @Test func everyLineIsRedacted() {
        let log = "GET https://nas/a?token=hunter2\r\nCookie: a=hunter2\r\nplain\npassword=hunter2"
        let text = String(decoding: LogBundle.redacted(Data(log.utf8), omitted: 0), as: UTF8.self)
        #expect(!text.contains("hunter2") && !text.contains("nas"))
        #expect(text.split(whereSeparator: \.isNewline).contains("plain"))
    }

    @Test func partialFirstLineIsDropped() {
        // 原行是 `password=hunter2`，截断后只剩值。
        let text = String(decoding: LogBundle.redacted(Data("hunter2\nplain\n".utf8), omitted: 9), as: UTF8.self)
        #expect(text == "[truncated: first 9 bytes omitted]\nplain\n")
        let single = String(decoding: LogBundle.redacted(Data("hunter2".utf8), omitted: 9), as: UTF8.self)
        #expect(!single.contains("hunter2"))
    }

    @Test func archiveIsWrittenAndStagingRemoved() throws {
        let folder = try TemporaryFolder()
        let logs = folder.url.appendingPathComponent("logs", isDirectory: true)
        try FileManager.default.createDirectory(at: logs, withIntermediateDirectories: true)
        try Data("engine failed\n".utf8).write(to: logs.appendingPathComponent("agent.log"))
        try Data("private".utf8).write(to: logs.appendingPathComponent("state.db"))

        let output = folder.url.appendingPathComponent("out", isDirectory: true)
        try FileManager.default.createDirectory(at: output, withIntermediateDirectories: true)
        let archive = output.appendingPathComponent("fluxdown-logs.zip")
        try Data("left by the engine".utf8).write(to: archive)
        let missing = folder.url.appendingPathComponent("missing", isDirectory: true)
        try LogBundle.write(
            [.init(name: "agent", directory: logs), .init(name: "engine", directory: missing)], report: "os: 27\n", to: archive
        )

        let data = try Data(contentsOf: archive)
        #expect(data.starts(with: Data("PK".utf8)))
        for name in ["diagnostics.txt", "agent/agent.log", "engine/unavailable.txt"] {
            #expect(data.range(of: Data(name.utf8)) != nil, "\(name)")
        }
        #expect(data.range(of: Data("state.db".utf8)) == nil)
        #expect(try FileManager.default.contentsOfDirectory(atPath: output.path) == ["fluxdown-logs.zip"])
    }

    @Test func newestLogsComeFirstWithinTheLimit() throws {
        let folder = try TemporaryFolder()
        let logs = folder.url.appendingPathComponent("logs", isDirectory: true)
        try FileManager.default.createDirectory(at: logs, withIntermediateDirectories: true)
        for (name, age) in [("new.log", 0.0), ("old.log", 3600.0)] {
            let file = logs.appendingPathComponent(name)
            try Data(String(repeating: "line\n", count: 20).utf8).write(to: file)
            try FileManager.default.setAttributes([.modificationDate: Date.now.addingTimeInterval(-age)], ofItemAtPath: file.path)
        }
        let archive = folder.url.appendingPathComponent("fluxdown-logs.zip")
        try LogBundle.write([.init(name: "engine", directory: logs)], report: "", to: archive, maxSourceBytes: 50)

        let data = try Data(contentsOf: archive)
        #expect(data.range(of: Data("new.log".utf8)) != nil)
        #expect(data.range(of: Data("old.log".utf8)) == nil)
    }
}

private final class TemporaryFolder {
    let url = FileManager.default.temporaryDirectory.appendingPathComponent("log-bundle-\(UUID().uuidString)", isDirectory: true)

    init() throws { try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true) }

    deinit { try? FileManager.default.removeItem(at: url) }
}
