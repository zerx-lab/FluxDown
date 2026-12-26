import Foundation
import Testing

@testable import ShellKit

struct DocumentPathTests {
    private static let applications = "/var/mobile/Containers/Data/Application"
    private static let old = "\(applications)/11111111-1111-1111-1111-111111111111/Documents"
    private static let current = "\(applications)/22222222-2222-2222-2222-222222222222/Documents"
    private let tree = DocumentTree(root: current)

    @Test(arguments: ["", "/视频/a#1 100%.mp4", "/😀/e\u{301}", "/a?b;c"])
    func movesOldContainerPathsToTheCurrentOne(suffix: String) {
        #expect(tree.resolve(Self.old + suffix) == Self.current + suffix)
        #expect(tree.resolve("/private" + Self.old + suffix) == Self.current + suffix)
        #expect(tree.resolve(Self.current + suffix) == Self.current + suffix)
        #expect(tree.resolve("/private" + Self.current + suffix) == Self.current + suffix)
    }

    @Test func normalizesRedundantSeparators() {
        #expect(tree.resolve("\(Self.current)//a/./b/") == "\(Self.current)/a/b")
    }

    @Test(arguments: [
        "", "a", "Documents/a", "/", "/var/mobile", "/mnt/share/Documents/video",
        "\(current)Backup/a", "\(old)Backup/a", "\(current)/../Library", "\(old)/a/../../Library",
        // `/` 后接组合符号时不能漏掉分隔，否则 `..` 会藏进前一段。
        "\(current)/../\u{301}x", "\(current)/a\0b",
        "\(applications)/22222222-2222-2222-2222-222222222222/Library/a",
        "\(applications)/other/Documents/a",
    ])
    func rejectsPathsOutsideDocuments(path: String) {
        #expect(tree.resolve(path) == nil)
    }

    @Test func rebasesOnlyInsideAnAppContainer() {
        let tree = DocumentTree(root: "/Users/me/Documents")
        #expect(tree.resolve(Self.old) == nil)
        #expect(tree.resolve("/Users/me/Documents/a") == "/Users/me/Documents/a")
    }

    @Test func escapesFilesAppAddresses() throws {
        let path = "/var/a#b/100%/c?d/中 😀"
        let url = try #require(DocumentTree.filesAppURL(directory: path))
        #expect(url.scheme == "shareddocuments")
        #expect(url.fragment == nil && url.query == nil)
        #expect(url.path(percentEncoded: false) == path)
    }

    @Test func validatesNames() throws {
        #expect(try DocumentTree.validName("  a#%😀 ") == "a#%😀")
        #expect(try DocumentTree.validName(String(repeating: "中", count: 255)).count == 255)
        for name in ["", " \n", ".", "..", "a/b", "a/\u{301}b", "a\0b"] {
            #expect(throws: DocumentError.nameInvalid) { try DocumentTree.validName(name) }
        }
        for name in [String(repeating: "中", count: 256), String(repeating: "😀", count: 128)] {
            #expect(throws: DocumentError.nameTooLong) { try DocumentTree.validName(name) }
        }
    }
}

/// 真实磁盘上的行为：`root` 是文稿目录，`outside` 在它旁边。
final class DocumentDiskTests {
    private let base: URL
    private let root: String
    private let outside: String
    private let tree: DocumentTree
    private let files = FileManager.default

    init() throws {
        base = files.temporaryDirectory.appending(path: "DocumentTree-\(UUID().uuidString)")
        root = base.appending(path: "Documents").path
        outside = base.appending(path: "Library").path
        tree = DocumentTree(root: root)
        for path in [root, "\(outside)/secret"] {
            try files.createDirectory(atPath: path, withIntermediateDirectories: true)
        }
    }

    deinit { try? files.removeItem(at: base) }

    private func makeDirectory(_ name: String) throws {
        try files.createDirectory(atPath: "\(root)/\(name)", withIntermediateDirectories: true)
    }

    private func makeFile(_ name: String) throws {
        try Data("x".utf8).write(to: URL(filePath: "\(root)/\(name)"))
    }

    @Test func findsEntriesWithUnusualNames() throws {
        for name in ["中文 #1 100%.txt", "😀?.txt", String(repeating: "长", count: 255)] {
            try makeFile(name)
            let entry = try tree.entry("\(root)/\(name)")
            #expect(entry == .init(path: "\(root)/\(name)", isDirectory: false, isReadable: true))
        }
        try makeDirectory("a")
        #expect(try tree.entry("\(root)/a").isDirectory)
    }

    @Test func reportsMissingEntries() throws {
        try makeFile("f")
        for name in ["none", "f/below", String(repeating: "长", count: 300)] {
            #expect(throws: DocumentError.missing) { try self.tree.entry("\(self.root)/\(name)") }
        }
    }

    @Test func refusesSymbolicLinksThatLeaveDocuments() throws {
        try makeDirectory("real/inner")
        try files.createSymbolicLink(atPath: "\(root)/escape", withDestinationPath: outside)
        try files.createSymbolicLink(atPath: "\(root)/alias", withDestinationPath: "\(root)/real")

        #expect(try tree.list(root).directories.map(\.name) == ["alias", "real"])
        #expect(try tree.list("\(root)/alias").directories.map(\.name) == ["inner"])
        for path in ["\(root)/escape", "\(root)/escape/secret", "\(root)/escape/none"] {
            #expect(throws: DocumentError.outside) { try self.tree.list(path) }
            #expect(try !tree.isWritable(path))
        }
        #expect(throws: DocumentError.outside) { try self.tree.entry("\(self.root)/escape/secret") }
        #expect(throws: DocumentError.outside) {
            try self.tree.createDirectory(in: "\(self.root)/escape", name: "new")
        }
        #expect(throws: DocumentError.outside) { try self.tree.createDirectory(in: self.root, name: "escape") }
        #expect(try files.contentsOfDirectory(atPath: outside) == ["secret"])
    }

    @Test func listsOnlyVisibleDirectoriesInNaturalOrder() throws {
        for name in ["第10集", "第2集", ".hidden", "a#%😀"] { try makeDirectory(name) }
        try makeFile("file")
        let listing = try tree.list(root)
        #expect(Set(listing.directories.map(\.name)) == ["第10集", "第2集", "a#%😀"])
        let names = listing.directories.map(\.name)
        #expect(try #require(names.firstIndex(of: "第2集")) < #require(names.firstIndex(of: "第10集")))
        #expect(listing.parent == nil)
        #expect(listing.directories.allSatisfy { $0.path == "\(root)/\($0.name)" })
    }

    @Test func listsTheNearestExistingParent() throws {
        try makeDirectory("a")
        try makeFile("a/file")
        for path in ["\(root)/a/gone/deeper", "\(root)/a/file"] {
            let listing = try tree.list(path)
            #expect(listing.path == "\(root)/a")
            #expect(listing.parent == root)
        }
    }

    @Test func createsDirectories() throws {
        let path = try tree.createDirectory(in: root, name: " 中 #%😀 ")
        #expect(path == "\(root)/中 #%😀")
        #expect(try tree.entry(path).isDirectory)
        #expect(try tree.createDirectory(in: root, name: "中 #%😀") == path)

        try makeFile("taken")
        #expect(throws: DocumentError.nameTaken) { try self.tree.createDirectory(in: self.root, name: "taken") }
        #expect(throws: DocumentError.notDirectory) {
            try self.tree.createDirectory(in: "\(self.root)/taken", name: "a")
        }
        #expect(throws: DocumentError.missing) { try self.tree.createDirectory(in: "\(self.root)/none", name: "a") }
    }

    @Test func probesWritabilityWithoutLeavingAnything() throws {
        try makeDirectory("locked")
        try makeFile("file")
        try files.setAttributes([.posixPermissions: 0o555], ofItemAtPath: "\(root)/locked")
        #expect(try tree.isWritable(root))
        #expect(try tree.isWritable("\(root)/new/deeper"))
        #expect(try !tree.isWritable("\(root)/locked"))
        #expect(try !tree.isWritable("\(root)/locked/new"))
        #expect(try !tree.isWritable("\(root)/file"))
        #expect(try !tree.isWritable("\(root)/new/\(String(repeating: "长", count: 256))"))
        #expect(try !tree.isWritable(outside))
        #expect(try Set(files.contentsOfDirectory(atPath: root)) == ["locked", "file"])
    }
}

struct ImportTextTests {
    @Test func decodesByMark() {
        #expect(ImportText.decode(Data("链接😀".utf8)) == "链接😀")
        #expect(ImportText.decode(Data([0xEF, 0xBB, 0xBF, 0x61])) == "a")
        #expect(ImportText.decode(Data([0xFF, 0xFE, 0x2D, 0x4E])) == "中")
        #expect(ImportText.decode(Data([0xFE, 0xFF, 0x4E, 0x2D])) == "中")
        #expect(ImportText.decode(Data()) == "")
    }

    @Test(arguments: [
        [0xFF, 0xD8, 0xFF, 0xE0], [0x61, 0x00, 0x62], [0xD6, 0xD0], [0xFF, 0xFE, 0x61], [0xFF, 0xFE, 0x00, 0xD8],
    ] as [[UInt8]])
    func rejectsBinary(bytes: [UInt8]) {
        #expect(ImportText.decode(Data(bytes)) == nil)
    }

    @Test func enforcesTheLimit() throws {
        let url = FileManager.default.temporaryDirectory.appending(path: "ImportText-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: url) }
        try Data(repeating: 0x61, count: ImportText.maxBytes).write(to: url)
        #expect(try ImportText.read(url).utf8.count == ImportText.maxBytes)
        try Data(repeating: 0x61, count: ImportText.maxBytes + 1).write(to: url)
        #expect(throws: ImportText.Failure.tooLarge) { try ImportText.read(url) }
    }
}
