import FluxDomain
import Testing

struct DownloadTaskTests {
    private func artifact() -> DownloadTask {
        DownloadTask(
            taskId: "downloaded-seed", url: "https://example.com/seed",
            fileName: "剧集  中文.ToRrEnT", saveDir: #"D:\下载  2024\深层\种子"#,
            status: .completed
        )
    }

    @Test func downloadedTorrentOnControlledHostCanBeOpenedWithoutPhonePath() {
        #expect(artifact().canCreateFromTorrent)
        var task = artifact()
        task.fileName = "not-a-torrent.mkv"
        #expect(!task.canCreateFromTorrent)
        task.fileName = "seed.torrent.bak"
        #expect(!task.canCreateFromTorrent)
    }

    @Test(arguments: [TaskStatus.pending, .preparing, .downloading, .paused, .failed, .unknown])
    func unfinishedOrUnknownTaskCannotOpenTorrent(_ status: TaskStatus) {
        var task = artifact()
        task.status = status
        #expect(!task.canCreateFromTorrent)
    }

    @Test func missingFilesAndRealDirectoriesCannotBeOpenedAsTorrent() {
        var task = artifact()
        task.fileMissing = true
        #expect(!task.canCreateFromTorrent)
        task.fileMissing = false
        task.isDirectory = true
        #expect(!task.canCreateFromTorrent)
        task.isDirectory = false
        #expect(task.canCreateFromTorrent)
    }

    @Test(arguments: ["magnet:?xt=urn:btih:x", "MAGNET:?xt=urn:btih:x", "torrent-file://x", "TORRENT-FILE://x"])
    func btPayloadIsNotAnOrdinaryDownloadedTorrent(_ url: String) {
        var task = artifact()
        task.url = url
        #expect(!task.canCreateFromTorrent)
    }
}
