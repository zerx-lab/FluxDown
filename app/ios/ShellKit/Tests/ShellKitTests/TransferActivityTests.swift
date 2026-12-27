import Foundation
import Testing

@testable import ShellKit

private let texts = ShellTexts(
    language: "en",
    table: [
        "fgServiceActiveTitleOne": "Downloading {count} task", "fgServiceActiveTitleOther": "Downloading {count} tasks",
        "mobileDlNotifWaiting": "{n} waiting", "mobileDlNotifRemaining": "{time} left", "etaSeconds": "{n}s",
        "etaMinutes": "{n}m", "etaHours": "{n}h",
    ]
)

private func task(
    _ id: String, _ status: TaskStatus = .downloading, _ downloaded: Int64 = 0, of total: Int64 = 0
) -> CoreTask {
    CoreTask(id: id, fileName: "\(id).bin", status: status, downloaded: downloaded, total: total)
}

private func host(_ tasks: [CoreTask], _ stats: CoreStats, isLoading: Bool = false) -> HostProjection {
    var projection = HostProjection()
    _ = projection.apply(.snapshot(CoreSnapshot(isLoading: isLoading, tasks: tasks, stats: stats)), now: 0)
    return projection
}

struct TransferTextTests {
    private func shown(_ tasks: [CoreTask], _ stats: CoreStats, isLoading: Bool = false) -> [String] {
        let activity = host(tasks, stats, isLoading: isLoading).activity
        return [activity.title(texts), activity.subtitle(texts, format: ShellFormat())]
    }

    @Test func oneTaskShowsNameSpeedAndRemainingTime() {
        #expect(
            shown([task("a", .downloading, 1024, of: 11 * 1024)], CoreStats(active: 1, downBps: 1024))
                == ["a.bin", "1.00 KB/s · 10s left"]
        )
    }

    @Test func severalTasksShowTotals() {
        let tasks = [task("a", .downloading, 0, of: 60 * 1024), task("b", .downloading, 0, of: 60 * 1024)]
        #expect(
            shown(tasks, CoreStats(active: 2, pending: 2, retryPending: 1, downBps: 1024))
                == ["Downloading 2 tasks", "1.00 KB/s · 2m left · 3 waiting"]
        )
    }

    @Test func unknownSizeOmitsRemainingTime() {
        #expect(shown([task("a", .downloading, 5)], CoreStats(active: 1, downBps: 1024)) == ["a.bin", "1.00 KB/s"])
        // 有一个大小未知，总剩余时间就不可信。
        let mixed = [task("a", .downloading, 0, of: 1024), task("b", .preparing)]
        #expect(shown(mixed, CoreStats(active: 2, downBps: 1024)) == ["Downloading 2 tasks", "1.00 KB/s"])
    }

    @Test func unknownSpeedOmitsSpeedAndRemainingTime() {
        #expect(shown([task("a", .downloading, 0, of: 1024)], CoreStats(active: 1)) == ["a.bin", ""])
    }

    @Test func onlyWaitingShowsNoSpeed() {
        #expect(shown([task("a", .pending)], CoreStats(pending: 1, downBps: 1024)) == ["1 waiting", ""])
    }

    @Test func loadingFallsBackToCounts() {
        #expect(
            shown([], CoreStats(active: 1, downBps: 1024), isLoading: true) == ["Downloading 1 task", "1.00 KB/s"]
        )
    }
}

struct TransferProgressTests {
    @Test func finishedTaskKeepsCounting() {
        var projection = host(
            [task("a", .downloading, 50, of: 100), task("b", .downloading, 0, of: 100)], CoreStats(active: 2)
        )
        #expect(projection.activity.progress == TransferProgress(completed: 50, total: 200))
        _ = projection.apply(.task(task("a", .completed, 100, of: 100)), now: 0)
        #expect(projection.activity.progress == TransferProgress(completed: 100, total: 200))
        _ = projection.apply(.task(task("b", .paused, 0, of: 100)), now: 0)
        // 只剩完成的任务：本轮结束，下一轮从零开始。
        #expect(!projection.isTransferring)
    }

    private func vod(
        _ id: String, _ downloaded: Int64, of total: Int64, _ written: UInt64, _ fragments: UInt64
    ) -> CoreTask {
        var result = task(id, .downloading, downloaded, of: total)
        result.fragments = HlsFragments(written: written, total: fragments)
        return result
    }

    @Test func aggregatesFragmentCountsButDoesNotMixThemWithBytes() {
        let a = vod("a", 8, of: 80, 50, 100)
        let stats = CoreStats(active: 3, downBps: 10)
        let all = host([a, vod("b", 2, of: 40, 10, 20), vod("c", 1, of: 0, 0, 80)], stats).activity
        #expect(all.progress == fragments(60, of: 200))
        #expect(all.etaSeconds == nil)

        var projection = host([a, task("b", .downloading, 2, of: 40)], stats)
        let mixed = projection.activity
        #expect(mixed.progress == TransferProgress(completed: 10, total: -1))
        #expect(mixed.etaSeconds == nil)
        #expect(mixed.downBps == 10)
        // 按字节计的那个完成后，只剩点播，重新有了确定的进度。
        _ = projection.apply(.task(task("b", .completed, 40, of: 40)), now: 0)
        #expect(projection.activity.progress == fragments(50, of: 100))
    }

    private func fragments(_ written: Int64, of total: Int64) -> TransferProgress {
        TransferProgress(completed: written * FragmentMeter.unit, total: total * FragmentMeter.unit)
    }

    @Test func fragmentCountsReplaceByteProgressUntilTheyBecomeInvalid() {
        var projection = host([vod("vod", 5, of: 0, 50, 100)], CoreStats(active: 1))
        #expect(projection.activity.progress == fragments(50, of: 100))
        // 估算的总大小回退、完整任务到达，都不影响分片进度。
        let progress = CoreProgress(taskId: "vod", status: .downloading, downloaded: 6, total: 7)
        _ = projection.apply(.progress(progress), now: 0)
        _ = projection.apply(.task(task("vod", .downloading, 6, of: 0)), now: 0)
        #expect(projection.activity.progress == fragments(50, of: 100))
        _ = projection.apply(.fragments(taskId: "vod", HlsFragments(written: 5, total: 0)), now: 0)
        #expect(projection.activity.progress == TransferProgress(completed: 6, total: -1))
    }

    /// 一个分片下载期间，主机报的已下载字节与分片数都不变，只有速度说明字节在到达。
    @Test(arguments: [(0, 0), (2, 2000)] as [(UInt64, Int64)])
    func bytesInsideAFragmentMoveProgressWithoutPassingTheNextOne(written: UInt64, stored: Int64) {
        var projection = host([vod("vod", stored, of: 0, written, 10)], CoreStats(active: 1))
        func sample(_ second: Int64, bps: Int64) -> Int64 {
            let progress = CoreProgress(taskId: "vod", status: .downloading, downloaded: stored, total: 0, bps: bps)
            _ = projection.apply(.progress(progress), now: second)
            #expect(projection.activity.etaSeconds == nil)
            return projection.activity.progress.completed
        }
        var last = sample(0, bps: 100)
        // 平均分片 1000 字节，这里收到它的 20 倍：分片比平均大得多时也要一直前进。
        for second in Int64(1)...200 {
            let next = sample(second, bps: 100)
            #expect(next > last)
            last = next
        }
        #expect(last <= Int64(written) * FragmentMeter.unit + FragmentMeter.unit * 95 / 100)
        // 没有字节到达就停住，不假装前进。
        #expect(sample(201, bps: 0) == last)

        let count = HlsFragments(written: written + 1, total: 10)
        _ = projection.apply(.fragments(taskId: "vod", count), now: 201)
        #expect(projection.activity.progress.completed == Int64(written + 1) * FragmentMeter.unit)
        #expect(sample(202, bps: 100) > Int64(written + 1) * FragmentMeter.unit)
    }

    @Test func fragmentShareFollowsTheAverageSize() {
        var meter = FragmentMeter(HlsFragments(written: 2, total: 10)!)
        meter.receive(bps: 250, stored: 2000, now: 0)
        meter.receive(bps: 250, stored: 2000, now: 2)
        #expect(meter.completed == 2 * FragmentMeter.unit + FragmentMeter.unit / 2)
        // 应用挂起过：这段时间没有采样，不按速度补算。
        meter.receive(bps: 1, stored: 2000, now: 5000)
        #expect(meter.completed < 2 * FragmentMeter.unit + FragmentMeter.unit * 6 / 10)
    }

    @Test func fragmentProgressNeverGoesBack() {
        var meter = FragmentMeter(HlsFragments(written: 5, total: 10)!)
        meter.receive(bps: 500, stored: 5000, now: 0)
        meter.receive(bps: 500, stored: 5000, now: 1)
        let before = meter.completed
        // 主机重发较小的计数，或平均大小变大。
        meter.update(HlsFragments(written: 4, total: 10)!)
        #expect(meter.completed == before)
        meter.receive(bps: 1, stored: 50_000, now: 2)
        #expect(meter.completed > before)
        meter.finish()
        #expect(meter.completed == meter.total)
    }

    @Test func neverReportsCompletion() {
        let projection = host([task("a", .downloading, 100, of: 100)], CoreStats(active: 1))
        #expect(projection.activity.progress == TransferProgress(completed: 99, total: 100))
    }

    @Test func unknownSizeIsIndeterminate() {
        let projection = host([task("a", .downloading, 7)], CoreStats(active: 1))
        #expect(projection.activity.progress == TransferProgress(completed: 7, total: -1))
    }

    /// 大小已知的任务下完后，进度要靠大小未知的那个继续前进，不能停在接近完成的位置。
    @Test func unknownSizeKeepsMovingAfterTheKnownTaskFinishes() {
        var projection = host([task("a", .downloading, 50, of: 100), task("b", .downloading, 7)], CoreStats(active: 2))
        #expect(projection.activity.progress == TransferProgress(completed: 57, total: -1))
        _ = projection.apply(.task(task("a", .completed, 100, of: 100)), now: 0)
        #expect(projection.activity.progress == TransferProgress(completed: 107, total: -1))
        let progress = CoreProgress(taskId: "b", status: .downloading, downloaded: 9, total: 0)
        _ = projection.apply(.progress(progress), now: 1)
        #expect(projection.activity.progress == TransferProgress(completed: 109, total: -1))
        // 它也下完后，剩下的任务重新有确定的进度。
        _ = projection.apply(.task(task("c", .downloading, 0, of: 91)), now: 1)
        _ = projection.apply(.task(task("b", .completed, 9, of: 0)), now: 1)
        #expect(projection.activity.progress == TransferProgress(completed: 109, total: 200))
    }

    @Test func preparingTaskDoesNotHideTheKnownProgress() {
        let projection = host([task("a", .downloading, 50, of: 100), task("b", .preparing)], CoreStats(active: 2))
        #expect(projection.activity.progress == TransferProgress(completed: 50, total: 100))
    }

    @Test func busyMatchesActivity() {
        let cases = [
            host([], CoreStats()), host([task("a")], CoreStats(active: 1)), host([], CoreStats(retryPending: 1)),
            host([], CoreStats(active: 1), isLoading: true), HostProjection(),
        ]
        for projection in cases { #expect(projection.isTransferring == projection.activity.isBusy) }
        var stale = cases[1]
        _ = stale.apply(.stale, now: 0)
        #expect(!stale.isTransferring)
    }

    /// 系统逐个字段观察进度：任何一步看起来像「已完成」都会提前结束续跑任务。
    @Test func intermediateStepsNeverLookFinished() {
        let progress = Progress(totalUnitCount: 0)
        // 观察回调在赋值处同步执行，与测试同一线程。
        nonisolated(unsafe) var sawFinished = false
        let observers = [
            progress.observe(\.totalUnitCount) { value, _ in sawFinished = sawFinished || value.isFinished },
            progress.observe(\.completedUnitCount) { value, _ in sawFinished = sawFinished || value.isFinished },
        ]
        defer { observers.forEach { $0.invalidate() } }
        let steps: [TransferProgress] = [
            .init(completed: 90, total: 100), .init(completed: 150, total: 1000), .init(completed: 5, total: 10),
            .init(completed: 5000, total: -1), .init(completed: 10, total: 1000), .init(completed: 999, total: 1000),
            .init(completed: 7000, total: -1), .init(completed: 8000, total: -1),
        ]
        for step in steps {
            step.apply(to: progress)
            #expect(progress.completedUnitCount == step.completed)
            #expect(progress.totalUnitCount == step.total)
        }
        #expect(!sawFinished)
    }
}
