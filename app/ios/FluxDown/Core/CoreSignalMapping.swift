import CoreBindings
import ShellKit

extension HostSession {
    /// 下一条外壳关心的信号，其余的就地丢弃；nil = 会话结束。
    ///
    /// 快照可能有 10 万条任务：取值与转换都不占主线程。
    @concurrent
    nonisolated func nextCoreSignal() async -> CoreSignal? {
        while let dto = await nextSignal() {
            if let signal = CoreSignal(dto) { return signal }
        }
        return nil
    }
}

extension CoreSignal {
    nonisolated init?(_ dto: HostSignalDto) {
        switch dto {
        case let .snapshot(snapshot): self = .snapshot(CoreSnapshot(snapshot))
        case let .event(event): self.init(event)
        case .stale: self = .stale
        case .fatal: self = .fatal
        }
    }

    private nonisolated init?(_ event: HostEventDto) {
        switch event {
        case let .taskChanged(task):
            self = .task(CoreTask(task))
        case let .taskDeleted(taskId):
            self = .taskDeleted(taskId)
        case let .taskProgress(taskId, status, downloaded, total, bps, _, fileName, errorMessage, _, _):
            self = .progress(
                CoreProgress(
                    taskId: taskId, status: TaskStatus(wire: status), downloaded: downloaded, total: total, bps: bps,
                    fileName: fileName, errorMessage: errorMessage
                )
            )
        case let .taskRuntimeChanged(runtime):
            // 采样很频繁，只有点播带分片计数，其余就地丢弃。计数不必靠缺失来清除：任务离开传输状态时投影已丢掉它。
            guard let count = runtime.hlsFragments else { return nil }
            self = .fragments(taskId: runtime.taskId, HlsFragments(written: count.written, total: count.total))
        case let .runtimeStatsChanged(stats):
            self = .stats(CoreStats(stats))
        case let .selectionPending(request):
            self = .selectionPending(CoreSelection(request))
        case let .selectionResolved(requestId):
            self = .selectionResolved(requestId)
        case let .configChanged(values, _):
            self = .config(values)
        case let .queuesChanged(queues):
            self = .queues(queues.map(\.queueId))
        case let .cloudDevicesChanged(devices):
            self = .cloudDevices(devices.map(CoreDevice.init))
        case let .linkedDevicesChanged(devices):
            self = .linkDevices(devices.compactMap(CoreDevice.init))
        case let .sectionChanged(name, json):
            self = .section(name: name, json: json)
        case .queuePositionsChanged, .queueOrderChanged, .groupsChanged, .fileMissingChanged, .priorityTaskChanged,
            .daemonConnectionChanged, .rssSourcesChanged, .categoriesChanged, .notice:
            return nil
        }
    }
}

extension CoreSnapshot {
    fileprivate nonisolated init(_ dto: HostSnapshotDto) {
        var fragments: [String: HlsFragments] = [:]
        for runtime in dto.runtime {
            guard let count = runtime.hlsFragments else { continue }
            fragments[runtime.taskId] = HlsFragments(written: count.written, total: count.total)
        }
        self.init(
            isLoading: dto.tasksLoading, tasks: dto.tasks.map { CoreTask($0, fragments: fragments[$0.taskId]) },
            stats: CoreStats(dto.stats),
            selections: dto.pendingSelections.map(CoreSelection.init), config: dto.config,
            queueIds: dto.queues.map(\.queueId), cloudDevices: dto.cloudDevices.map(CoreDevice.init),
            linkDevices: dto.linkDevices.compactMap(CoreDevice.init), sections: dto.sections
        )
    }
}

extension CoreTask {
    fileprivate nonisolated init(_ dto: TaskDto, fragments: HlsFragments? = nil) {
        self.init(
            id: dto.taskId, fileName: dto.fileName, saveDir: dto.saveDir, status: TaskStatus(wire: dto.status),
            downloaded: dto.downloadedBytes, total: dto.totalBytes, errorMessage: dto.errorMessage,
            createdAt: dto.createdAt, completedAt: dto.completedAt, fragments: fragments
        )
    }
}

extension CoreStats {
    fileprivate nonisolated init(_ dto: RuntimeStatsDto) {
        self.init(
            active: Int(dto.activeTasks), pending: Int(dto.pendingTasks), retryPending: Int(dto.retryPendingTasks),
            downBps: dto.totalDownloadBps
        )
    }
}

extension CoreSelection {
    fileprivate nonisolated init(_ dto: SelectionRequestDto) {
        let kind: Kind = switch dto.kind {
        case .bt: .torrent
        case let .fileExists(fileName, _, _, _, _, _, _): .fileExists(fileName: fileName)
        case .variant, .plugin: .plugin
        case .hls: .other
        }
        self.init(
            requestId: dto.requestId, taskId: dto.taskId, kind: kind, defaultOutcome: JSONValue(dto.defaultChoice)
        )
    }
}

extension JSONValue {
    /// 协议 `SelectionOutcome` 的写法（`native/protocol`）。
    fileprivate nonisolated init(_ dto: SelectionOutcomeDto) {
        self = switch dto {
        case let .hls(index): ["kind": "hls", "index": .int(Int64(index))]
        // 默认答复不改保存目录与名称，协议里这两项可省略。
        case let .bt(indices, _, _): ["kind": "bt", "indices": .array(indices.map { .int(Int64($0)) })]
        case let .variant(index): ["kind": "variant", "index": .int(Int64(index))]
        case let .fileExists(action): ["kind": "fileExists", "action": .string(Self.name(of: action))]
        case let .plugin(identity, remember):
            ["kind": "plugin", "identity": .string(identity), "remember": .bool(remember)]
        case .cancelled: ["kind": "cancelled"]
        }
    }

    private nonisolated static func name(of action: FileExistsActionDto) -> String {
        switch action {
        case .rename: "rename"
        case .overwrite: "overwrite"
        case .skip: "skip"
        }
    }
}

extension CoreDevice {
    fileprivate nonisolated init(_ dto: CloudDeviceDto) {
        self.init(id: dto.deviceId, isCurrent: dto.isCurrent)
    }

    /// 已撤销配对的设备不能下发，直接剔除。
    fileprivate nonisolated init?(_ dto: LinkDeviceDto) {
        guard !dto.revoked else { return nil }
        self.init(id: dto.fingerprint)
    }
}
