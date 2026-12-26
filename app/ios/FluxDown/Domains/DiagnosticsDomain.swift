import Foundation
import Network
import OSLog
import ShellKit
import UIKit
import UserNotifications

/// 这台设备的状态与日志导出（CONTRACT §3.10 `diagnostics.*`）。主机的检查项由界面用协议方法运行。
final class DiagnosticsDomain: ShellDomain {
    /// 本机引擎还在启动时最多等这么久。
    private static let engineTimeout = Duration.seconds(5)
    /// 导出日志时多等一会儿：引擎自己打的包更全。
    private static let exportEngineTimeout = Duration.seconds(15)

    private let shell: Shell
    private let localNetwork: LocalNetworkPermission
    private let documents = DocumentTree(root: LocalPaths.documents.path)
    private var isExporting = false

    init(_ shell: Shell) {
        self.shell = shell
        localNetwork = LocalNetworkPermission(shell.lifecycle)
    }

    func register(_ calls: CallTable) {
        calls.on(.diagnosticsCollect) { [unowned self] _ in
            let facts = await facts()
            let report = await report(facts)
            let device = facts.map { ($0.key, JSONValue.string($0.value)) }
            return ["device": .object(Dictionary(device, uniquingKeysWith: { _, last in last })), "report": .string(report)]
        }
        calls.on(.diagnosticsExportLogs) { [unowned self] request in ["completed": .bool(try await exportLogs(request))] }
    }

    // MARK: - 设备状态

    /// 键与取值见 CONTRACT §3.10 的表；取不到的不列。
    private func facts() async -> [(key: String, value: String)] {
        // 几项探测各要等几秒，同时进行。
        let saveDirectory = saveDirectory
        async let storage = DeviceProbe.storage(saveDirectory)
        async let path = DeviceProbe.networkPath()
        async let engine = engineState()
        async let localNetwork = localNetwork.status()
        let notifications = await UNUserNotificationCenter.current().notificationSettings().authorizationStatus

        var facts: [(key: String, value: String)] = [
            ("app", Bundle.main.bundleIdentifier ?? ""),
            ("appVersion", AppInfo.version),
            ("model", DeviceProbe.model),
            ("os", UIDevice.current.systemVersion),
            ("abi", DeviceProbe.architecture),
            ("notifications", [.authorized, .provisional, .ephemeral].contains(notifications) ? "enabled" : "disabled"),
            ("powerSave", String(ProcessInfo.processInfo.isLowPowerModeEnabled)),
        ]
        switch UIApplication.shared.backgroundRefreshStatus {
        case .available: facts.append(("backgroundRefresh", "enabled"))
        case .denied: facts.append(("backgroundRefresh", "disabled"))
        case .restricted: facts.append(("backgroundRefresh", "restricted"))
        @unknown default: break
        }
        let disk = await storage
        facts.append(("storageDir", saveDirectory))
        facts.append(("storageWritable", String(disk.isWritable)))
        if let free = disk.freeBytes { facts.append(("storageFreeBytes", String(free))) }
        if let path = await path {
            facts.append(("network", Self.name(path)))
            if path.status == .satisfied {
                facts.append(("metered", String(path.isExpensive)))
                facts.append(("dataSaver", String(path.isConstrained)))
                facts.append(("vpn", String(Self.usesVPN(path))))
                facts.append(("ipv4", String(path.supportsIPv4)))
                facts.append(("ipv6", String(path.supportsIPv6)))
            }
        }
        facts.append(("localNetwork", await localNetwork.rawValue))
        facts.append(("engine", await engine))
        return facts
    }

    private func report(_ facts: [(key: String, value: String)]) async -> String {
        DiagnosticReport.text(facts: facts + extraFacts, log: await DeviceProbe.shellLog())
    }

    /// 只写进报告、供开发者看的几项。
    private var extraFacts: [(key: String, value: String)] {
        [
            ("appBuild", Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? ""),
            ("flavor", AppInfo.flavor),
            ("continueInBackground", String(shell.prefs.current.continuesInBackground)),
            ("thermalState", Self.name(ProcessInfo.processInfo.thermalState)),
        ]
    }

    /// 本机任务的保存目录；没有设置或已不在应用内时是默认目录。
    private var saveDirectory: String {
        let configured = shell.links.local?.projection.config["default_save_dir"] ?? ""
        return documents.resolve(configured) ?? documents.root
    }

    /// 没在运行就启动一次：失败的原因正是诊断要看的。
    private func engineState() async -> String {
        let (states, continuation) = AsyncStream.makeStream(of: String.self)
        Task {
            do {
                let isLive = try await shell.links.withLink(HostRoster.localId) { $0.projection.isLive }
                continuation.yield(isLive ? "live" : "stale")
            } catch {
                continuation.yield("failed:\(BridgeFailure.wrap(error).code.rawValue)")
            }
        }
        let timeout = Task {
            try await Task.sleep(for: Self.engineTimeout)
            continuation.yield("connecting")
        }
        defer { timeout.cancel() }
        for await state in states { return state }
        return "connecting"
    }

    private static func name(_ state: ProcessInfo.ThermalState) -> String {
        switch state {
        case .nominal: "nominal"
        case .fair: "fair"
        case .serious: "serious"
        case .critical: "critical"
        @unknown default: "unknown"
        }
    }

    /// 系统把首选接口排在最前；VPN 以虚拟接口出现。
    private static func usesVPN(_ path: NWPath) -> Bool {
        guard let name = path.availableInterfaces.first?.name else { return false }
        return ["utun", "ipsec", "ppp"].contains(where: name.hasPrefix)
    }

    private static func name(_ path: NWPath) -> String {
        guard path.status == .satisfied else { return "none" }
        if path.usesInterfaceType(.wifi) { return "wifi" }
        if path.usesInterfaceType(.cellular) { return "cellular" }
        return path.usesInterfaceType(.wiredEthernet) ? "wired" : "other"
    }

    // MARK: - 日志导出

    /// 主机给出的日志已经脱敏。返回用户有没有选分享目标。
    ///
    /// 本机引擎打不开时界面没有会话可给，`sessionId` 为 null 即本机。
    private func exportLogs(_ request: HostRequest) async throws -> Bool {
        let sessionId = try request.arguments.optionalString("sessionId")
        let hostId = try sessionId.map { id throws(BridgeFailure) in try shell.sessions.link(id).hostId } ?? HostRoster.localId
        guard !isExporting else { throw BridgeFailure(.conflict, "a log export is already running") }
        isExporting = true
        defer { isExporting = false }

        let archive = try await LogArchiveFile.create()
        let result: Result<Bool, any Error>
        do {
            result = .success(try await share(hostId, archive, request))
        } catch {
            result = .failure(error)
        }
        await LogArchiveFile.remove()
        return try result.get()
    }

    private func share(_ hostId: String, _ archive: URL, _ request: HostRequest) async throws -> Bool {
        if hostId == HostRoster.localId {
            try await exportLocal(to: archive)
        } else {
            try await download(hostId, to: archive)
        }
        guard await LogArchiveFile.exists(archive) else {
            throw shell.texts.failure(.ioError, .logExportFailed, cause: "the archive was not written")
        }
        // 打包可能要几分钟，用户也许已经离开；回来后再打开面板。
        await request.interface.untilVisible()
        guard request.isCurrent else { throw BridgeFailure.cancelled }
        return await SharePanel.share([archive], from: try request.presenter())
    }

    /// 由引擎打包。引擎打不开时正需要它的日志：改为直接读磁盘上的文件。
    private func exportLocal(to archive: URL) async throws {
        do throws(BridgeFailure) {
            let link = try await localEngine()
            defer { shell.links.release(link) }
            _ = try await link.invoke("agent.diagnostics.exportLogs", ["targetPath": .string(archive.path)])
        } catch {
            guard error.code != .cancelled else { throw error }
            // 改读磁盘上的日志文件。
            ShellLog.app.failure("log export by the engine", error)
            try await LogArchiveFile.writeFromDisk(archive, report: await report(await facts()))
        }
    }

    /// 本机引擎的连接，没在运行就启动；超时按打不开处理。用完必须 `release`。
    private func localEngine() async throws(BridgeFailure) -> HostLink {
        let links = shell.links
        let (results, continuation) = AsyncStream.makeStream(of: Result<HostLink, BridgeFailure>.self)
        Task {
            let result: Result<HostLink, BridgeFailure>
            do throws(BridgeFailure) {
                result = .success(try await links.acquire(HostRoster.localId))
            } catch {
                result = .failure(error)
            }
            // 已经不等了，拿到的连接没有人会还。
            if case .terminated = continuation.yield(result), case let .success(link) = result { links.release(link) }
        }
        let timeout = Task {
            do { try await Task.sleep(for: Self.exportEngineTimeout) } catch { return }
            continuation.yield(.failure(BridgeFailure(.timeout, "the local engine did not start in time")))
            continuation.finish()
        }
        defer { timeout.cancel() }
        for await result in results { return try result.get() }
        throw BridgeFailure.cancelled
    }

    private func download(_ hostId: String, to archive: URL) async throws {
        guard let host = shell.hosts.roster.host(hostId) else { throw BridgeFailure(.notFound, "host not found") }
        guard let url = LogExportEndpoint.url(for: host.endpoint) else { throw BridgeFailure.invalid("invalid host address") }
        let key = try shell.hosts.credential(hostId)
        do {
            try await LogDownload.run(url, accessKey: key, to: archive)
        } catch LogDownload.Failure.rejected {
            throw BridgeFailure(.unauthorized, "the host rejected the access key")
        } catch LogDownload.Failure.cleartextBlocked {
            let detail = BridgeFailure.Detail(reason: "cleartextBlocked", retryable: false)
            throw shell.texts.failure(.unavailable, .mobileLogExportCleartext, detail: detail)
        } catch let LogDownload.Failure.unavailable(message, retryable) {
            let detail = BridgeFailure.Detail(reason: nil, retryable: retryable)
            throw shell.texts.failure(.unavailable, .logExportFailed, cause: message, detail: detail)
        }
    }
}

// MARK: - 探测

private nonisolated enum DeviceProbe {
    /// 机型标识，如 `iPhone18,1`。
    static var model: String {
        var system = utsname()
        uname(&system)
        return withUnsafeBytes(of: system.machine) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
    }

    static var architecture: String {
        #if arch(arm64)
            "arm64"
        #else
            "x86_64"
        #endif
    }

    /// 在目录里真实写一次。
    @concurrent
    static func storage(_ path: String) async -> (isWritable: Bool, freeBytes: Int64?) {
        let directory = URL(fileURLWithPath: path, isDirectory: true)
        let probe = directory.appendingPathComponent(".fluxdown-probe-\(UUID().uuidString)")
        var isWritable = true
        do {
            try Data("ok".utf8).write(to: probe)
            try FileManager.default.removeItem(at: probe)
        } catch {
            isWritable = false
            ShellLog.app.failure("storage probe", error)
        }
        do {
            let values = try directory.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey])
            return (isWritable, values.volumeAvailableCapacityForImportantUsage)
        } catch {
            ShellLog.app.failure("read the storage capacity", error)
            return (isWritable, nil)
        }
    }

    /// 当前网络；系统 2 秒内没有回答 → nil。
    @concurrent
    static func networkPath() async -> NWPath? {
        await withTaskGroup(of: NWPath?.self) { group in
            group.addTask {
                for await path in NWPathMonitor() { return path }
                return nil
            }
            group.addTask {
                // 只会因为另一边先有结果而取消，两种结局都是 nil。
                do { try await Task.sleep(for: .seconds(2)) } catch { return nil }
                return nil
            }
            let first = await group.next()
            group.cancelAll()
            return first ?? nil
        }
    }

    /// 本次运行最近一小时的外壳日志，最多 200 条。标为隐私的内容系统已经去掉。
    @concurrent
    static func shellLog() async -> [String] {
        do {
            let store = try OSLogStore(scope: .currentProcessIdentifier)
            let subsystem = Bundle.main.bundleIdentifier ?? "com.fluxdown.app"
            let entries = try store.getEntries(
                at: store.position(date: .now.addingTimeInterval(-3600)),
                matching: NSPredicate(format: "subsystem == %@", subsystem)
            )
            let lines = entries.lazy.compactMap { $0 as? OSLogEntryLog }.filter { $0.level.rawValue >= OSLogEntryLog.Level.notice.rawValue }
                .map { "\($0.date.ISO8601Format()) \($0.category) \($0.composedMessage)" }
            return Array(lines).suffix(200)
        } catch {
            return ["unavailable: \(BridgeFailure.wrap(error).publicSummary)"]
        }
    }
}

// MARK: - 日志文件

/// 导出用的临时文件。同时只有一次导出，所以整个目录归它。
private nonisolated enum LogArchiveFile {
    private static var directory: URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("fluxdown-log-export", isDirectory: true)
    }

    /// 建好空目录，返回要写的文件地址。上次导出中途被系统结束时会留下文件，先清掉。
    @concurrent
    static func create() async throws -> URL {
        let files = FileManager.default
        if files.fileExists(atPath: directory.path) { try files.removeItem(at: directory) }
        try files.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory.appendingPathComponent("fluxdown-logs.zip")
    }

    /// 引擎日志的位置见 `native/mobile/src/local.rs`：agent 与下载引擎各一个目录。
    @concurrent
    static func writeFromDisk(_ archive: URL, report: String) async throws {
        let data = LocalPaths.data
        try LogBundle.write(
            [
                .init(name: "agent", directory: data.appendingPathComponent("agent/logs", isDirectory: true)),
                .init(name: "engine", directory: data.appendingPathComponent("logs", isDirectory: true)),
            ],
            report: report, to: archive
        )
    }

    @concurrent
    static func exists(_ archive: URL) async -> Bool { FileManager.default.fileExists(atPath: archive.path) }

    @concurrent
    static func remove() async {
        do {
            try FileManager.default.removeItem(at: directory)
        } catch {
            ShellLog.app.failure("remove the exported logs", error)
        }
    }
}
