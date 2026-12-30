@testable import FluxBridge
import FluxDomain
import FluxRustBindings
import Testing

/// `HostSnapshotDto` 的任务表分页载入标志经 UniFFI DTO → 领域模型 → 状态仓库保真：
/// 加载态快照（空占位 + 总数）不得被当成完整列表。
struct SnapshotMappingTests {
    private func dto(tasksLoading: Bool, taskTotal: UInt64) -> HostSnapshotDto {
        HostSnapshotDto(
            info: HostInfoDto(serviceName: "t", serviceVersion: "1", protocolVersion: 17, capabilities: []),
            daemonConnected: true,
            tasksLoading: tasksLoading,
            taskTotal: taskTotal,
            tasks: [],
            runtime: [],
            queues: [],
            queueOrder: [],
            groups: [],
            stats: RuntimeStatsDto(
                activeTasks: 0, pendingTasks: 0, totalDownloadBps: 0, totalUploadBps: 0,
                diskFreeBytes: nil, saveDir: "", retryPendingTasks: 0, localWorkCount: 0, downloadPolicyEpoch: 0
            ),
            priorityTaskId: nil,
            pendingSelections: [],
            config: [:],
            configRevision: 1,
            rssSources: [],
            cloudDevices: [],
            linkDevices: [],
            categories: [],
            sections: [:]
        )
    }

    @Test func loadingSnapshotKeepsTheFlagAndTotal() {
        let snapshot = dto(tasksLoading: true, taskTotal: 230_000).domain
        #expect(snapshot.tasksLoading)
        #expect(snapshot.taskTotal == 230_000)
        #expect(snapshot.tasks.isEmpty)
    }

    @Test func completeSnapshotIsNotLoading() {
        let snapshot = dto(tasksLoading: false, taskTotal: 0).domain
        #expect(!snapshot.tasksLoading)
        #expect(snapshot.taskTotal == 0)
    }

    @Test func recordingMappingKeepsProtocolAndMissingValues() {
        for value: String? in ["flv", "dash", "hls", "future", nil] {
            let runtime = TaskRuntimeDto(
                taskId: "stream", sampleSequence: 7, activeTransfers: 1, connectedPeers: nil,
                totalBytes: 0, segments: [], recording: value, hlsFragments: nil, diagnosticLimiterQueueId: nil
            ).domain
            #expect(runtime.recording == value)
            #expect(runtime.isRecording(for: .downloading) == (value != nil && value != "future"))
            #expect(!runtime.isRecording(for: .failed))
        }
    }

    @MainActor
    @Test func globalOnlySnapshotAndLegacySampleUseDifferentQueueLimits() {
        var snapshot = dto(tasksLoading: false, taskTotal: 1)
        var sample = TaskRuntimeDto(
            taskId: "t", sampleSequence: 1, activeTransfers: 1, connectedPeers: nil,
            totalBytes: 100, segments: [], recording: nil, hlsFragments: nil, diagnosticLimiterQueueId: ""
        )
        snapshot.runtime = [sample]
        var state = snapshot.domain
        state.tasks = [DownloadTask(taskId: "t", url: "https://example.com/f", fileName: "f", status: .downloading, queueId: "q")]
        var queue = TaskQueue(queueId: "q", name: "Q")
        state.queues = [queue]
        let store = HostStore()
        store.apply(.snapshot(state))
        let watch = store.watchDiagnosticQueue(taskID: "t")
        let global = watch.generation
        queue.speedLimitKbps = 10
        store.apply(.event(.queuesChanged([queue])))
        #expect(watch.generation == global)
        sample.sampleSequence = 2
        sample.diagnosticLimiterQueueId = nil
        store.apply(.event(.taskRuntimeChanged(sample.domain)))
        let legacy = watch.generation
        #expect(legacy != global)
        queue.speedLimitKbps = 20
        store.apply(.event(.queuesChanged([queue])))
        #expect(watch.generation != legacy)
    }

    @Test func categoryMappingCarriesUrlPattern() {
        let dto = CategoryDto(
            id: "site", name: "Site", icon: "globe", extensions: [], regexPattern: "",
            urlPattern: "https://*.example.com/*", position: 2, visible: true, builtinType: nil
        )
        let category = dto.domain
        #expect(category.urlPattern == "https://*.example.com/*")
        #expect(category.regexPattern.isEmpty)
        #expect(category.id == "site")
    }

    /// 任务级 BT 限速与超级做种逐字段落到领域模型（`native/mobile/src/dto.rs::TaskDto`）。
    @Test func taskMappingCarriesBtLimitsAndSuperSeeding() {
        let dto = TaskDto(
            taskId: "t", url: "magnet:?xt=urn:btih:x", originUrl: "", fileName: "f", saveDir: "/d",
            status: 3, downloadedBytes: 0, totalBytes: 0, errorMessage: "",
            offlineFailureRevision: nil, createdAt: 0, completedAt: 0,
            queueId: "", groupId: "", rssSourceId: "", fileMissing: false, isDirectory: true, autoRoute: "",
            sourceCdn: 0, sourceProxy: 0, sourceNic: 0, uploadedBytes: 0, seedingStatus: 1,
            seedingMessage: "", seedingTimeSecs: 0, btSequential: true, btFirstLastPiecesFirst: false,
            btDownloadLimitBps: 3_000_000_000, seedUploadLimitBps: 51_200, btSuperSeeding: true,
            duplicateDownload: false, recordFlv: false, requestMethod: ""
        )
        let task = dto.domain
        #expect(task.isDirectory)
        #expect(task.btSequential && !task.btFirstLastPiecesFirst)
        #expect(task.btDownloadLimitBps == 3_000_000_000)
        #expect(task.seedUploadLimitBps == 51_200)
        #expect(task.btSuperSeeding)
        #expect(task.offlineFailureRevision == nil)
        var failed = dto
        failed.status = 4
        failed.offlineFailureRevision = 3_000_000_000
        #expect(failed.domain.offlineFailureRevision == 3_000_000_000)
        var unlimited = dto
        unlimited.btDownloadLimitBps = 0
        unlimited.seedUploadLimitBps = 0
        unlimited.btSuperSeeding = false
        unlimited.isDirectory = false
        let plain = unlimited.domain
        #expect(!plain.isDirectory)
        #expect(plain.btDownloadLimitBps == 0 && plain.seedUploadLimitBps == 0 && !plain.btSuperSeeding)
    }

    @Test func createTaskRequestKeepsFreshDownloadAndCaptureHints() {
        let request = CreateTaskRequest(
            url: "https://example.com/play", fileName: "clip.mp4",
            freshDownload: true, hlsHint: true, nameIsHint: true
        ).dto
        #expect(request.freshDownload)
        #expect(request.hlsHint)
        #expect(request.nameIsHint)
    }

    @Test func taskDtoKeepsDuplicateDownloadCompleted() {
        var dto = TaskDto(
            taskId: "t", url: "https://example.com/f", originUrl: "", fileName: "f", saveDir: "/d",
            status: 3, downloadedBytes: 10, totalBytes: 10, errorMessage: "",
            offlineFailureRevision: nil, createdAt: 0, completedAt: 1,
            queueId: "", groupId: "", rssSourceId: "", fileMissing: false, isDirectory: false, autoRoute: "",
            sourceCdn: 0, sourceProxy: 0, sourceNic: 0, uploadedBytes: 0, seedingStatus: 0,
            seedingMessage: "", seedingTimeSecs: 0, btSequential: false, btFirstLastPiecesFirst: false,
            btDownloadLimitBps: 0, seedUploadLimitBps: 0, btSuperSeeding: false,
            duplicateDownload: true, recordFlv: false, requestMethod: ""
        )
        #expect(dto.domain.status == .completed)
        #expect(dto.domain.duplicateDownload)
        #expect(dto.domain.requestMethod.isEmpty)
        dto.duplicateDownload = false
        #expect(!dto.domain.recordFlv)
        dto.recordFlv = true
        #expect(dto.domain.recordFlv)
        #expect(dto.domain.requestMethod.isEmpty)
        dto.recordFlv = false
        dto.requestMethod = "POST"
        #expect(!dto.domain.duplicateDownload)
        #expect(dto.domain.requestMethod == "POST")
    }

    @MainActor
    @Test func loadingFlagReachesTheStoreAndClearsOnTheCompleteSnapshot() {
        let store = HostStore()
        store.apply(.snapshot(dto(tasksLoading: true, taskTotal: 5).domain))
        #expect(store.state.tasksLoading && store.state.taskTotal == 5)
        store.apply(.snapshot(dto(tasksLoading: false, taskTotal: 5).domain))
        #expect(!store.state.tasksLoading && store.state.taskTotal == 0)
    }
}
