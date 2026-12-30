import FluxDomain
import Foundation
import Testing

/// 与 Android `HostStoreTest` 覆盖同一组 reducer 规则（删除哨兵 / 旧采样丢弃 / 非活跃清段 / Stale 只读 / 合帧）。
@MainActor
struct HostStoreTests {
    private func task(_ id: String, _ status: TaskStatus) -> DownloadTask {
        DownloadTask(taskId: id, url: "https://x/\(id)", fileName: "\(id).bin", saveDir: "/d", status: status, downloadedBytes: 50, totalBytes: 100)
    }

    private func seg(_ i: Int32, _ active: Bool?) -> Segment {
        Segment(index: i, startByte: Int64(i) * 10, endByte: Int64(i) * 10 + 9, downloadedBytes: 5, active: active)
    }

    private func runtime(_ id: String, _ seq: UInt64, _ segs: [Segment], transfers: UInt32 = 2) -> TaskRuntime {
        TaskRuntime(taskId: id, sampleSequence: seq, activeTransfers: transfers, connectedPeers: nil, totalBytes: 100, segments: segs)
    }

    private func snapshot(_ tasks: [DownloadTask], runtime: [String: TaskRuntime] = [:]) -> HostSignal {
        .snapshot(HostSnapshot(
            info: HostInfo(serviceName: "t", serviceVersion: "1", protocolVersion: 7, capabilities: []),
            tasks: tasks,
            runtime: runtime,
            configRevision: 1
        ))
    }

    private func progress(_ id: String, _ status: TaskStatus, speed: Int64, error: String = "") -> HostSignal {
        .event(.taskProgress(TaskProgress(taskId: id, status: status.rawValue, downloadedBytes: 60, totalBytes: 100, speed: speed, errorMessage: error)))
    }

    /// 合帧间隔设为一小时：非结构性事件只能经 `flush()` 发布，测试不依赖时序。
    private func store() -> HostStore { HostStore(clock: { 1_000_000 }, publishInterval: .seconds(3600)) }

    @Test func secondarySelectionsRetireOnlyTheirOwnersReview() {
        let s = store()
        s.apply(snapshot([task("a", .pending), task("b", .pending)]))
        func pending(_ id: String, _ owner: String) {
            s.apply(.event(.selectionPending(SelectionRequest(requestId: id, taskId: owner, kind: .hls([]),
                                                             defaultChoice: .cancelled, deadlineUnixMs: 0))))
        }
        func resolve(_ id: String) { s.apply(.event(.selectionResolved(requestId: id))) }

        pending("a1", "a")
        let target = s.watchDiagnosticQueue(taskID: "a")
        let environment = s.watchDiagnosticQueue(taskID: nil)
        let initial = target.generation
        pending("b1", "b")
        #expect(target.generation == initial)
        pending("a2", "a")
        let both = target.generation
        #expect(both > initial)
        resolve("b1")
        #expect(target.generation == both)
        resolve("a2")
        let remaining = target.generation
        #expect(remaining > both)
        resolve("a2")
        #expect(target.generation == remaining)
        resolve("a1")
        #expect(target.generation > remaining)
        #expect(environment.generation == 0)
    }

    @Test func diagnosticReportExpiresOnTargetFullUpdateEvenWhenMobileFieldsAreIdentical() throws {
        let s = store()
        let other = task("b", .pending)
        s.apply(snapshot([task("a", .downloading), other]))
        let selected = s.watchDiagnosticQueue(taskID: "a")
        let environment = s.watchDiagnosticQueue(taskID: nil)
        let report = selected.generation
        let counts = environment.generation

        s.apply(.event(.taskChanged(other)))
        s.apply(progress("a", .downloading, speed: 100))
        s.flush()
        #expect(selected.generation == report)

        // 仅哈希变化时，移动端收到的全量任务与当前快照完全相同。
        let current = try #require(s.state.tasks.first { $0.taskId == "a" })
        s.apply(.event(.taskChanged(current)))
        #expect(selected.generation != report)
        #expect(environment.generation == counts)
    }

    @Test func diagnosticQueueDependenciesSurviveUnrelatedEditsButNotFastReverts() {
        let s = store()
        var target = task("a", .pending)
        target.queueId = "q"
        s.apply(snapshot([target, task("other", .pending)]))
        var queue = TaskQueue(queueId: "q", name: "Downloads")
        var other = TaskQueue(queueId: "x", name: "Other", speedLimitKbps: 10)
        func publish() { s.apply(.event(.queuesChanged([other, queue]))) }
        publish()
        let selected = s.watchDiagnosticQueue(taskID: "a")
        let environment = s.watchDiagnosticQueue(taskID: nil)
        let noQueue = s.watchDiagnosticQueue(taskID: "other")
        let baseline = selected.generation
        let counts = environment.generation
        let unassigned = noQueue.generation

        queue.name = "Renamed"
        queue.uploadLimitKbps = 5
        other.speedLimitKbps = 20
        other.maxConcurrent = 4
        publish()
        #expect(environment.generation == counts)
        #expect(selected.generation == baseline)
        other.isRunning = false
        publish()
        other.isRunning = true
        publish()
        #expect(environment.generation != counts)
        #expect(selected.generation == baseline)

        let running = environment.generation
        other.speedLimitKbps = 0
        queue.speedLimitKbps = 10
        publish()
        #expect(environment.generation == running)
        #expect(selected.generation != baseline)
        let limited = selected.generation
        queue.maxConcurrent = 1
        publish()
        queue.maxConcurrent = 0
        publish()
        #expect(selected.generation != limited)
        let beforeMove = selected.generation
        target.queueId = "x"
        s.apply(.event(.taskChanged(target)))
        target.queueId = "q"
        s.apply(.event(.taskChanged(target)))
        #expect(selected.generation != beforeMove)
        let beforeRemoval = selected.generation
        s.apply(.event(.queuesChanged([TaskQueue(queueId: "", name: "Empty", isRunning: false)])))
        publish()
        #expect(selected.generation != beforeRemoval)
        #expect(noQueue.generation == unassigned)
    }

    @Test func diagnosticQueueFollowsBoundSpeedButCurrentSchedulingAfterMove() {
        let s = store()
        var target = task("a", .downloading)
        target.queueId = "old"
        var sample = runtime("a", 5, [])
        sample.diagnosticLimiterQueueId = "old"
        s.apply(snapshot([target], runtime: ["a": sample]))
        var old = TaskQueue(queueId: "old", name: "Old", speedLimitKbps: 10)
        var current = TaskQueue(queueId: "new", name: "New", speedLimitKbps: 10)
        func publish() { s.apply(.event(.queuesChanged([old, current]))) }
        publish()
        target.queueId = "new"
        s.apply(.event(.taskChanged(target)))
        let watch = s.watchDiagnosticQueue(taskID: "a")
        let moved = watch.generation
        current.speedLimitKbps = 20
        old.isRunning = false
        old.maxConcurrent = 2
        publish()
        #expect(watch.generation == moved)
        current.scheduleEnabled = true
        publish()
        #expect(watch.generation != moved)
        for speed: Int64 in [0, -1, 0] {
            let before = watch.generation
            old.speedLimitKbps = speed
            publish()
            #expect(watch.generation != before)
        }
        let beforeRemoval = watch.generation
        s.apply(.event(.queuesChanged([current])))
        #expect(watch.generation != beforeRemoval)
    }

    @Test func diagnosticBindingUsesOnlyAcceptedActiveSamplesAcrossRestarts() {
        let s = store()
        defer { s.flush() }
        var target = task("a", .downloading)
        target.queueId = "q"
        var queue = TaskQueue(queueId: "q", name: "Q")
        func changeSpeed() {
            queue.speedLimitKbps += 1
            s.apply(.event(.queuesChanged([queue])))
        }
        func sample(_ seq: UInt64, _ binding: String?) -> TaskRuntime {
            var value = runtime("a", seq, [])
            value.diagnosticLimiterQueueId = binding
            return value
        }
        s.apply(snapshot([target]))
        changeSpeed()
        let watch = s.watchDiagnosticQueue(taskID: "a")
        let original = watch.generation
        s.apply(.event(.taskRuntimeChanged(sample(5, "q"))))
        s.apply(.event(.taskRuntimeChanged(sample(4, ""))))
        s.apply(.event(.taskRuntimeChanged(sample(6, nil))))
        #expect(watch.generation == original)
        s.apply(.event(.taskRuntimeChanged(sample(7, ""))))
        let global = watch.generation
        #expect(global != original)
        changeSpeed()
        #expect(watch.generation == global)
        s.apply(progress("a", .paused, speed: 0))
        s.apply(.event(.taskRuntimeChanged(sample(8, ""))))
        s.apply(progress("a", .downloading, speed: 0))
        let restarted = watch.generation
        changeSpeed()
        #expect(watch.generation != restarted)

        target.status = .failed
        s.apply(snapshot([target], runtime: ["a": sample(9, "")]))
        target.status = .preparing
        s.apply(.event(.taskChanged(target)))
        s.apply(progress("a", .downloading, speed: 0))
        let restored = watch.generation
        changeSpeed()
        #expect(watch.generation != restored)
        s.apply(progress("a", .preparing, speed: 0))
        let preparing = watch.generation
        s.apply(.event(.taskRuntimeChanged(sample(10, ""))))
        #expect(watch.generation == preparing)
        changeSpeed()
        #expect(watch.generation != preparing)
        s.apply(progress("a", .downloading, speed: 0))
        let active = watch.generation
        changeSpeed()
        #expect(watch.generation == active)
    }

    @Test func diagnosticQueueRankUsesVisiblePositionBeforeBatching() {
        let s = store()
        defer { s.flush() }
        var target = task("a", .pending)
        target.queueId = "q"
        s.apply(snapshot([target]))
        let row = QueueOrderEntry(taskId: "a", order: 10)
        s.apply(.event(.queuePositionsChanged([row])))
        s.flush()
        let selected = s.watchDiagnosticQueue(taskID: "a")
        let environment = s.watchDiagnosticQueue(taskID: nil)
        let initial = selected.generation
        let counts = environment.generation
        func insert(_ order: Int64) {
            s.apply(.event(.queueOrderChanged(removed: [], added: [QueueOrderEntry(taskId: "b", order: order)])))
        }
        insert(20)
        #expect(selected.generation == initial)
        insert(5)
        s.apply(.event(.queuePositionsChanged([row])))
        #expect(selected.generation != initial)
        #expect(environment.generation == counts)
        func hiddenRank() {
            let before = selected.generation
            insert(5)
            #expect(selected.generation == before)
            s.apply(.event(.queuePositionsChanged([row])))
            #expect(selected.generation == before)
        }
        selected.scheduled = true
        hiddenRank()
        selected.scheduled = false
        s.apply(.event(.queuesChanged([TaskQueue(queueId: "q", name: "Stopped", isRunning: false)])))
        hiddenRank()
        s.apply(.event(.queuesChanged([])))
        s.apply(.event(.selectionPending(SelectionRequest(requestId: "r", taskId: "a", kind: .hls([]),
                                                         defaultChoice: .cancelled, deadlineUnixMs: 0))))
        hiddenRank()
        s.apply(.event(.selectionResolved(requestId: "r")))
        target.status = .downloading
        s.apply(.event(.taskChanged(target)))
        hiddenRank()
    }

    @Test func resyncInvalidatesOperationsEvenWithIdenticalVisibleState() {
        let s = store()
        let initial = snapshot([task("a", .downloading)])
        s.apply(initial)
        let baseline = s.controlGeneration
        s.apply(progress("a", .downloading, speed: 1024))
        s.flush()
        #expect(s.controlGeneration == baseline)
        for event in [
            initial, .event(.daemonConnectionChanged(connected: false)), .event(.daemonConnectionChanged(connected: true)),
            .event(.sectionChanged(name: HostSection.agentSession, json: Data("null".utf8))),
            .event(.notice(name: HostNoticeName.sessionRevoked, json: Data(#""sessionExpired""#.utf8))),
        ] {
            let generation = s.controlGeneration
            s.apply(event)
            #expect(s.controlGeneration != generation)
        }
    }

    @Test func progressWithDeletedSentinelRemovesTaskAndRuntime() {
        let s = store()
        s.apply(snapshot([task("a", .downloading)], runtime: ["a": runtime("a", 1, [seg(0, true)])]))
        s.apply(progress("a", .failed, speed: 0, error: "deleted"))
        #expect(s.state.task("a") == nil)
        #expect(s.state.runtime["a"] == nil)
    }

    @Test func staleRuntimeSampleIsDroppedAndEmptySegmentsKeepPrevious() {
        let s = store()
        s.apply(snapshot([task("a", .downloading)], runtime: ["a": runtime("a", 5, [seg(0, true), seg(1, true)])]))
        s.apply(.event(.taskRuntimeChanged(runtime("a", 4, [seg(0, false)]))))
        s.flush()
        #expect(s.state.runtime["a"]?.segments.count == 2)

        s.apply(.event(.taskRuntimeChanged(runtime("a", 6, [], transfers: 1))))
        s.flush()
        let rt = s.state.runtime["a"]
        #expect(rt?.sampleSequence == 6)
        #expect(rt?.segments.count == 2)
        #expect(rt?.activeTransfers == 1)
    }

    @Test func recordingCannotSurviveAPauseOrReturnFromAnInactiveSample() {
        let s = store()
        var sample = runtime("a", 1, [])
        sample.recording = "flv"
        s.apply(snapshot([task("a", .downloading)], runtime: ["a": sample]))
        #expect(s.state.runtime["a"]?.recording == "flv")
        s.apply(progress("a", .paused, speed: 0))
        #expect(s.state.runtime["a"]?.recording == nil)
        sample.sampleSequence += 1
        s.apply(.event(.taskRuntimeChanged(sample)))
        s.apply(progress("a", .downloading, speed: 0))
        #expect(s.state.runtime["a"]?.recording == nil)
        s.apply(snapshot([task("a", .paused)], runtime: ["a": sample]))
        s.apply(progress("a", .preparing, speed: 0))
        #expect(s.state.runtime["a"]?.recording == nil)
        s.apply(snapshot([task("a", .downloading)], runtime: ["a": sample]))
        s.apply(.fatal(HostError(.unavailable)))
        #expect(s.state.runtime["a"]?.recording == nil)
    }

    @Test func pausingClearsActiveSegmentsAndLiveSpeed() {
        let s = store()
        s.apply(snapshot([task("a", .downloading)], runtime: ["a": runtime("a", 1, [seg(0, true), seg(1, nil)])]))
        s.apply(progress("a", .downloading, speed: 4096))
        s.flush()
        #expect(s.state.speed("a").down == 4096)

        s.apply(progress("a", .paused, speed: 4096))
        let st = s.state
        #expect(st.task("a")?.status == .paused)
        #expect(st.speed("a").down == 0)
        #expect(st.runtime["a"]?.segments.allSatisfy { $0.active == false } == true)
        #expect(st.runtime["a"]?.activeTransfers == 0)
    }

    @Test func completedTasksLeaveNoRuntimeAndLateSamplesCannotReaddIt() {
        let s = store()
        s.apply(snapshot([]))
        for index in 0..<600 {
            let id = "t\(index)"
            s.apply(.event(.taskChanged(task(id, .downloading))))
            s.apply(.event(.taskRuntimeChanged(runtime(id, UInt64(index) + 1, [seg(0, true)]))))
            s.flush()
            #expect(Set(s.state.runtime.keys) == [id])
            // 两条完成路径：taskChanged / taskProgress。
            if index % 2 == 0 {
                s.apply(.event(.taskChanged(task(id, .completed))))
            } else {
                s.apply(progress(id, .completed, speed: 0))
            }
            s.flush()
            #expect(s.state.runtime.isEmpty)
            // 迟到的采样（序号更高也一样）不得把条目加回来。
            s.apply(.event(.taskRuntimeChanged(runtime(id, UInt64(index) + 10_000, [seg(0, true)]))))
            s.flush()
            #expect(s.state.runtime.isEmpty)
        }
        #expect(s.state.tasks.count == 600)
    }

    @Test func snapshotRuntimeOfCompletedTasksIsDroppedButPausedAndFailedKeepSegments() {
        let s = store()
        let ids = ["run", "paused", "failed", "done", "gone"]
        s.apply(snapshot(
            [task("run", .downloading), task("paused", .paused), task("failed", .failed), task("done", .completed)],
            runtime: Dictionary(uniqueKeysWithValues: ids.map { ($0, runtime($0, 1, [seg(0, true)])) })
        ))
        #expect(Set(s.state.runtime.keys) == ["run", "paused", "failed"])
        s.apply(progress("paused", .completed, speed: 0))
        s.apply(progress("failed", .paused, speed: 0))
        s.flush()
        #expect(Set(s.state.runtime.keys) == ["run", "failed"])
        #expect(s.state.runtime["failed"]?.segments.allSatisfy { $0.active == false } == true)
    }

    @Test func staleSignalMakesStateReadOnlyAndDropsRuntimeAndSpeeds() {
        let s = store()
        s.apply(snapshot([task("a", .downloading)], runtime: ["a": runtime("a", 1, [seg(0, true)])]))
        s.apply(progress("a", .downloading, speed: 100))
        s.apply(.stale)
        let st = s.state
        #expect(st.isReadOnly)
        #expect(st.runtime.isEmpty)
        #expect(st.speeds.isEmpty)
        #expect(st.tasks.count == 1)
    }

    @Test func progressPreservesDirectoryUntilFullTaskChange() {
        let s = store()
        var download = task("a", .downloading)
        s.apply(snapshot([download]))
        s.apply(progress("a", .downloading, speed: 100))
        s.flush()
        #expect(s.state.task("a")?.saveDir == "/d")
        download.saveDir = #"\\nas\下载  目录"#
        s.apply(.event(.taskChanged(download)))
        #expect(s.state.task("a")?.saveDir == download.saveDir)
    }

    @Test func highFrequencyProgressIsCoalescedIntoOnePublish() {
        let s = store()
        s.apply(snapshot([task("a", .downloading)]))
        for i in 1...20 { s.apply(progress("a", .downloading, speed: Int64(i))) }
        #expect(s.state.speeds["a"] == nil, "non-structural progress must not publish synchronously")
        s.flush()
        #expect(s.state.speed("a").down == 20)
    }

    @Test func resyncSnapshotKeepsInsertionOrderAndSpeedHistory() {
        let s = store()
        s.apply(snapshot([task("a", .downloading), task("b", .paused)]))
        s.apply(.event(.taskChanged(task("c", .pending))))
        #expect(s.state.tasks.map(\.taskId) == ["a", "b", "c"])
        s.apply(.event(.runtimeStatsChanged(RuntimeStats(totalDownloadBps: 512))))
        s.apply(snapshot([task("a", .downloading)]))
        #expect(s.state.tasks.map(\.taskId) == ["a"])
        #expect(s.state.speedHistory.latestDown == 512)
    }

    private func keys(_ pairs: [(String, Int64)]) -> [QueueOrderEntry] {
        pairs.map { QueueOrderEntry(taskId: $0.0, order: $0.1) }
    }

    @Test func queueOrderDeltaKeepsRanksByKeyAndDoesNotRekeyOthers() {
        let s = store()
        s.apply(snapshot([task("a", .pending), task("b", .pending), task("c", .pending)]))
        s.apply(.event(.queuePositionsChanged(keys([("a", 10), ("b", 20), ("c", 30)]))))
        s.flush()
        #expect(["a", "b", "c"].map { s.state.queueOrder.rank(of: $0) } == [1, 2, 3])

        // 队首出队：其余任务的键不变，名次整体前移。
        s.apply(.event(.queueOrderChanged(removed: ["a"], added: [])))
        s.flush()
        #expect(["a", "b", "c"].map { s.state.queueOrder.rank(of: $0) } == [0, 1, 2])
        #expect(s.state.queueOrder.order(of: "b") == 20)

        // 新增排在键的名次位置；同任务多次出现以最后一项为准；已有任务按新键移动。
        s.apply(.event(.queueOrderChanged(removed: [], added: keys([("d", 5), ("d", 25), ("b", 40)]))))
        s.flush()
        #expect(s.state.queueOrder.entries.map(\.taskId) == ["d", "c", "b"])
        #expect(["d", "c", "b"].map { s.state.queueOrder.rank(of: $0) } == [1, 2, 3])

        // 全量消息整表替换。
        s.apply(.event(.queuePositionsChanged(keys([("c", 1), ("b", 2)]))))
        s.flush()
        #expect(["d", "b", "c"].map { s.state.queueOrder.rank(of: $0) } == [0, 2, 1])
    }

    // MARK: 任务表分页载入（tasksLoading）

    /// Rust 驱动在分页拉取期间先发的「加载态」快照：任务表为空占位，只带服务端任务总数。
    private func loadingSnapshot(total: UInt64) -> HostSignal {
        .snapshot(HostSnapshot(
            info: HostInfo(serviceName: "t", serviceVersion: "1", protocolVersion: 17, capabilities: []),
            tasksLoading: true,
            taskTotal: total,
            configRevision: 1
        ))
    }

    @Test func defaultSnapshotIsACompleteTaskList() {
        let s = store()
        s.apply(snapshot([task("a", .paused)]))
        #expect(!s.state.tasksLoading)
        #expect(s.state.taskTotal == 0)
    }

    /// 加载态快照：空占位不是完整列表（`tasksLoading`），带总数供进度文案；连接仍视为在线。
    @Test func loadingSnapshotMarksTheTaskListIncompleteAndCarriesTheTotal() {
        let s = store()
        s.apply(loadingSnapshot(total: 230_000))
        let st = s.state
        #expect(st.tasksLoading)
        #expect(st.taskTotal == 230_000)
        #expect(st.tasks.isEmpty)
        #expect(st.connection == .live)
    }

    /// 载入完成的完整快照整表替换占位并清除加载态；分页期间到达、载入后回放的事件不丢、不重复。
    @Test func completedSnapshotAfterLoadingKeepsReplayedChangesWithoutLossOrDuplication() {
        let s = store()
        s.apply(loadingSnapshot(total: 3))
        // 完整快照 = 载入时刻的表（页取自 base 之后某时刻的状态）。
        s.apply(snapshot([task("a", .downloading), task("b", .paused), task("c", .pending)]))
        #expect(!s.state.tasksLoading)
        #expect(s.state.taskTotal == 0)
        #expect(s.state.tasks.map(\.taskId) == ["a", "b", "c"])

        // 缓冲帧按游标回放：已翻页之后才发生的变更（更新 / 新增 / 删除）。
        s.apply(.event(.taskChanged(task("b", .downloading))))
        s.apply(.event(.taskChanged(task("d", .pending))))
        s.apply(.event(.taskChanged(task("a", .completed))))
        s.apply(.event(.taskDeleted(taskId: "c")))
        // 同一帧被回放两次（整行写入幂等）：既不丢也不重复。
        s.apply(.event(.taskChanged(task("d", .pending))))
        s.flush()

        let tasks = s.state.tasks
        #expect(tasks.map(\.taskId) == ["a", "b", "d"])
        #expect(Set(tasks.map(\.taskId)).count == tasks.count)
        #expect(s.state.task("a")?.status == .completed)
        #expect(s.state.task("b")?.status == .downloading)
        #expect(s.state.task("c") == nil)
        #expect(!s.state.tasksLoading)
    }

    /// 重同步 / 整表重载再次进入加载态：旧任务表被清空但这不是「任务都被删了」——
    /// 速度曲线保留，完整快照到达后仍存在的任务继续接着画。
    @Test func reloadingKeepsTaskSpeedHistoryUntilTheCompleteSnapshotArrives() {
        let s = store()
        s.apply(snapshot([task("a", .downloading), task("gone", .downloading)]))
        s.apply(progress("a", .downloading, speed: 100))
        s.apply(progress("gone", .downloading, speed: 50))
        s.flush()
        #expect(s.state.taskSpeedHistory["a"] != nil)

        s.apply(loadingSnapshot(total: 2))
        #expect(s.state.tasksLoading && s.state.tasks.isEmpty)
        #expect(s.state.taskSpeedHistory["a"] != nil, "an empty placeholder is not a deletion")
        #expect(s.state.taskSpeedHistory["gone"] != nil)

        s.apply(snapshot([task("a", .downloading)]))
        #expect(!s.state.tasksLoading)
        #expect(s.state.taskSpeedHistory["a"] != nil)
        #expect(s.state.taskSpeedHistory["gone"] == nil, "the complete list decides what was deleted")
    }

    /// 载入期间断线：仍是加载态（半份列表不会因此变成完整列表），只读。
    @Test func staleWhileLoadingStaysIncomplete() {
        let s = store()
        s.apply(loadingSnapshot(total: 9))
        s.apply(.stale)
        #expect(s.state.isReadOnly)
        #expect(s.state.tasksLoading)
        #expect(s.state.taskTotal == 9)
    }

    // MARK: 通用分区 / 通知通道

    private struct Gateway: Decodable, Equatable { var takeoverEnabled: Bool }

    private func json(_ text: String) -> Data { Data(text.utf8) }

    @Test func snapshotSectionsAreDecodableAndSectionChangedReplacesThemImmediately() {
        let s = store()
        s.apply(.snapshot(HostSnapshot(
            info: HostInfo(serviceName: "t", serviceVersion: "1", protocolVersion: 7, capabilities: []),
            sections: [HostSection.agentGateway: json(#"{"takeoverEnabled":false}"#)]
        )))
        #expect(s.state.section(HostSection.agentGateway, as: Gateway.self) == Gateway(takeoverEnabled: false))
        #expect(s.state.section(HostSection.agentShell, as: Gateway.self) == nil, "missing section")

        // 结构性：不经 flush 立即可见。
        s.apply(.event(.sectionChanged(name: HostSection.agentGateway, json: json(#"{"takeoverEnabled":true}"#))))
        #expect(s.state.section(HostSection.agentGateway, as: Gateway.self) == Gateway(takeoverEnabled: true))

        // 解码失败（形状不符）不崩溃，返回 nil。
        s.apply(.event(.sectionChanged(name: HostSection.agentGateway, json: json("[1,2]"))))
        #expect(s.state.section(HostSection.agentGateway, as: Gateway.self) == nil)

        // 重同步快照整表替换分区。
        s.apply(.snapshot(HostSnapshot(
            info: HostInfo(serviceName: "t", serviceVersion: "1", protocolVersion: 7, capabilities: []),
            sections: [HostSection.agentShell: json("{}")]
        )))
        #expect(s.state.sections.keys.sorted() == [HostSection.agentShell])
    }

    @Test func noticesAreLoggedWithMonotonicIdsAndBoundedToTheLastFifty() {
        let s = store()
        s.apply(snapshot([]))
        let before = s.state.sections
        for i in 1...(HostStore.noticeLimit + 7) {
            s.apply(.event(.notice(name: HostNoticeName.captureTasksStarted, json: json("[\"t\(i)\"]"))))
        }
        #expect(s.notices.count == HostStore.noticeLimit)
        #expect(s.notices.first?.id == 8)
        #expect(s.notices.last?.id == HostStore.noticeLimit + 7)
        #expect(zip(s.notices, s.notices.dropFirst()).allSatisfy { $0.id + 1 == $1.id })
        #expect(s.notices.last?.decode([String].self) == ["t\(HostStore.noticeLimit + 7)"])
        #expect(s.notices.last?.name == "captureTasksStarted")
        #expect(s.state.sections == before, "notices never touch published state")
    }

    // MARK: 会话信号流结束（与 Android `HostStoreTest` 同组）

    private final class Scripted: HostSession, @unchecked Sendable {
        let signals: AsyncStream<HostSignal>
        init(_ signals: AsyncStream<HostSignal>) { self.signals = signals }
        func call(_: String, params _: Data?) async throws(HostError) -> Data { Data("null".utf8) }
        func close() {}
        func categorySaveDir(fileName _: String, url _: String) -> String? { nil }
        func createTask(_: CreateTaskRequest) async throws(HostError) -> String { "" }
        func recordFlv(_: CreateTaskRequest) async throws(HostError) -> String { throw HostError(.unsupported) }
        func redownloadTask(_: String, request _: CreateTaskRequest) async throws(HostError) -> String { "" }
        func pause(_: String) async throws(HostError) {}
        func resume(_: String) async throws(HostError) {}
        func delete(_: String, deleteFiles _: Bool) async throws(HostError) {}
        func pauseMany(_: [String]) async throws(HostError) {}
        func resumeMany(_: [String]) async throws(HostError) {}
        func deleteMany(_: [String], deleteFiles _: Bool) async throws(HostError) {}
        func pauseAll() async throws(HostError) {}
        func resumeAll() async throws(HostError) {}
        func rename(_: String, fileName _: String) async throws(HostError) {}
        func changeUrl(_: String, url _: String) async throws(HostError) {}
        func rescan() async throws(HostError) {}
        func moveToQueue(_: String, queueId _: String) async throws(HostError) {}
        func boost(_: String) async throws(HostError) {}
        func resolveSelection(_: String, outcome _: SelectionOutcome) async throws(HostError) {}
        func patchConfig(expectedRevision _: UInt64, values _: [String: String]) async throws(HostError) {}
        func refreshRssSource(_: String) async throws(HostError) {}
        func setRssSourceEnabled(_: String, enabled _: Bool) async throws(HostError) {}
    }

    private func finished(_ signals: [HostSignal]) -> AsyncStream<HostSignal> {
        AsyncStream { continuation in
            for signal in signals { continuation.yield(signal) }
            continuation.finish()
        }
    }

    private func failure(_ s: HostStore) async -> HostError? {
        for _ in 0..<200 {
            if case let .failed(error) = s.state.connection { return error }
            try? await Task.sleep(for: .milliseconds(5))
        }
        return nil
    }

    @Test func signalStreamEndingWithoutFatalSurfacesAFailureInsteadOfFreezingOnLoading() async {
        let s = store()
        s.attach(Scripted(finished([loadingSnapshot(total: 1)])))
        defer { s.detach() }
        #expect(await failure(s)?.code == .unavailable)
    }

    @Test func fatalBeforeStreamEndKeepsTheRealReason() async {
        let s = store()
        let fatal = HostError(.unauthorized, message: "revoked")
        s.attach(Scripted(finished([snapshot([]), .fatal(fatal)])))
        defer { s.detach() }
        #expect(await failure(s) == fatal)
        try? await Task.sleep(for: .milliseconds(50))
        #expect(s.state.connection == .failed(fatal))
    }

    @Test func detachDoesNotReportTheCancelledStreamAsFailure() async {
        let s = store()
        let (stream, continuation) = AsyncStream<HostSignal>.makeStream()
        continuation.yield(snapshot([]))
        s.attach(Scripted(stream))
        for _ in 0..<200 where s.state.connection != .live {
            try? await Task.sleep(for: .milliseconds(5))
        }
        s.detach()
        continuation.finish()
        try? await Task.sleep(for: .milliseconds(50))
        #expect(s.state.connection == .live)
    }
}
