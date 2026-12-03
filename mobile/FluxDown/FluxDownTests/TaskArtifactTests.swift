import FluxUI
import Testing

struct TaskArtifactTests {
    @Test func actualDirectoryWinsOverMisleadingFilenameExtension() {
        #expect(FileKind.from(fileName: "Season.mkv", isDirectory: true) == .directory)
        #expect(FileKind.from(fileName: "Season.mkv", isDirectory: false) == .video)
        #expect(FileKind.from(fileName: "seed.torrent", isDirectory: true) == .directory)
        #expect(FileKind.from(fileName: "seed.torrent", isDirectory: false) == .torrent)
    }
}
