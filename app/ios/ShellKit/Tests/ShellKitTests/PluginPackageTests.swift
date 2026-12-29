import Foundation
import Testing

@testable import ShellKit

struct PluginPackageTests {
    private static func arguments(
        entry: String = "main.js", base: String? = nil, files: [(path: String, data: String)] = [("main.js", "x")],
        encoding: String = "utf8"
    ) throws -> CallArguments {
        var fields: [String: JSONValue] = [
            "entry": .string(entry),
            "files": .array(files.map { ["path": .string($0.path), "encoding": .string(encoding), "data": .string($0.data)] }),
        ]
        if let base { fields["base"] = .string(base) }
        return try CallArguments(.object(fields))
    }

    private static func rejects(_ arguments: CallArguments) {
        #expect(throws: BridgeFailure.self) { try PluginPackage(arguments) }?.expectInvalid()
    }

    @Test(arguments: [
        "", "/a.js", "a.js/", "a//b.js", ".", "..", "./a.js", "a/./b.js", "../a.js", "a/../b.js", "a\\b.js", "..\\a.js",
        "c:/a.js", "a:b", "a\0b", "a/..",
        // `/` 后面的组合字符会和它并成一个字符。
        "../\u{0301}/a.js",
    ])
    func unsafePathsRejectTheWholePackage(path: String) throws {
        #expect(!PluginPackage.isSafe(path: path))
        Self.rejects(try Self.arguments(files: [("main.js", "x"), (path, "y")]))
        Self.rejects(try Self.arguments(entry: path, files: [("main.js", "x"), (path, "y")]))
    }

    @Test(arguments: ["a.js", "dist/assets/a b.png", "a..b/c.js", ".hidden", "..."])
    func relativePathsAreAllowed(path: String) {
        #expect(PluginPackage.isSafe(path: path))
    }

    @Test func filesAreDecodedAndShellOwnedOnesDropped() throws {
        let package = try PluginPackage(
            Self.arguments(
                entry: "dist/main.js",
                files: [
                    ("dist/main.js", "aGk="), ("dist/capabilities.json", "e30="), ("app.json", "e30="),
                    ("dist/App.JSON", "e30="), ("dist/assets/nsh-updater.json", "e30="), ("dist/Assets/NSH-Updater.json", "e30="),
                    ("dist/capabilities.json/x.js", "e30="), ("dist/nsh-updater.json", "e30="), ("dist/assets/a.png", "AAE="),
                ],
                encoding: "base64"
            ))
        // 不在 `assets/` 下的同名数据文件照常保留。
        #expect(package.files.map(\.path) == ["dist/main.js", "dist/nsh-updater.json", "dist/assets/a.png"])
        #expect(package.files.map(\.data) == [Data("hi".utf8), Data("{}".utf8), Data([0, 1])])
        #expect(!package.isGPUI)
        #expect(try PluginPackage(Self.arguments(base: "gpui")).isGPUI)
    }

    @Test func malformedPackagesAreRejected() throws {
        Self.rejects(try Self.arguments(files: [("main.js", "not base64!")], encoding: "base64"))
        Self.rejects(try Self.arguments(encoding: "hex"))
        Self.rejects(try Self.arguments(base: "web"))
        Self.rejects(try Self.arguments(entry: "other.js"))
        Self.rejects(try Self.arguments(entry: "app.json", files: [("app.json", "{}")]))
    }

    @Test func packagesAboveFourMegabytesAreRejected() throws {
        let half = String(repeating: "a", count: PluginPackage.maxBytes / 2)
        _ = try PluginPackage(Self.arguments(files: [("main.js", half), ("b.js", half)]))
        Self.rejects(try Self.arguments(files: [("main.js", half), ("b.js", half), ("c.js", "a")]))
        // 丢弃的文件也算在包里。
        Self.rejects(try Self.arguments(files: [("main.js", half), ("app.json", half), ("c.js", "a")]))
    }

    @Test(arguments: [("a@b", "a@bc"), ("a@bc", "a@b"), ("a@b", "a@b ")])
    func forgettingAScopeLeavesSimilarNames(forgotten: String, kept: String) throws {
        let scope = try #require(PluginLayout.directory(scope: "host/\(forgotten)"))
        #expect(PluginLayout.directory(key: "host/\(forgotten)/view/1/v").hasPrefix(scope + "/"))
        #expect(!PluginLayout.directory(key: "host/\(kept)/view/1/v").hasPrefix(scope + "/"))
        let other = try #require(PluginLayout.directory(scope: "host/\(kept)"))
        #expect(other != scope && !other.hasPrefix(scope + "/"))
    }

    @Test func versionsOfOneViewShareAFamily() throws {
        let key = "host/a@b/view/1/v1"
        let family = try #require(PluginLayout.family(key: key))
        #expect(PluginLayout.family(key: "host/a@b/view/2/v2") == family)
        #expect(PluginLayout.directory(key: key).hasPrefix(family + "/"))
        #expect(PluginLayout.family(key: "host/a@b/view2/1/v1") != family)
        #expect(PluginLayout.directory(key: "host/a@b/view/2/v1") != PluginLayout.directory(key: key))
        #expect(PluginLayout.family(key: "host/a@b/view") == nil)
    }

    @Test func keysNeverBecomePaths() throws {
        let names = PluginLayout.directory(key: "../..//a").split(separator: "/")
        #expect(names.count == 4)
        #expect(names.allSatisfy { $0.count == 33 && $0.dropFirst().allSatisfy(\.isHexDigit) })
        #expect(PluginLayout.directory(scope: "") == nil)
    }

    @Test func onlyListedCapabilitiesAreGranted() throws {
        let filtered = try PluginCapabilities.filtered(
            """
            {"host":["*"],"network":{"hosts":["a.com"],"sockets":["a.com:1"],"http":[{"host":"b.com"}]},
             "fs":{"read":["/"]},"webview":{"hosts":["*"]},"process":{"execute":["sh"]},"statusBar":true,
             "openUrl":false,"audio":true,"clipboard":false,"picker":true,"homeDir":"yes","unknown":true}
            """)
        #expect(
            try JSONValue(json: Data(filtered.utf8)) == [
                "host": ["fluxdown.*", "portable.*"], "network": ["hosts": ["a.com"]], "openUrl": false,
                "audio": true, "clipboard": false, "picker": true,
            ])
    }

    @Test func nothingBeyondTheHostChannelByDefault() throws {
        for text in [#"{"network":{"sockets":["a.com:1"]}}"#, #"{"network":{"hosts":["a.com",1]}}"#] {
            let filtered = try PluginCapabilities.filtered(text)
            #expect(try JSONValue(json: Data(filtered.utf8)) == ["host": ["fluxdown.*", "portable.*"]])
        }
    }

    @Test(arguments: ["", "{", "[]", "true", "null", #"{"network":}"#])
    func malformedCapabilitiesAreRejected(text: String) {
        #expect(throws: BridgeFailure.self) { try PluginCapabilities.filtered(text) }?.expectInvalid()
    }
}

extension BridgeFailure {
    fileprivate func expectInvalid(sourceLocation: SourceLocation = #_sourceLocation) {
        #expect(code == .invalidArgument, sourceLocation: sourceLocation)
    }
}
