#if FULL_FLAVOR
    import Foundation
    import ObjectiveC
    import ShellKit
    import UIKit
    import UniformTypeIdentifiers
    import os

    /// 种子文件的暂存：文件选择器与其他应用交来的共用一份，界面只拿到令牌。
    ///
    /// 选中时读取并校验一次，内容放在临时目录；提交成功、放弃或界面关闭后立即删除。一个令牌至多建一次任务。
    final class TorrentInbox {
        /// 系统交来的一个文件。
        struct Document: Sendable {
            let url: URL
            /// 系统放进应用收件箱的副本，读完就删；否则是用户的原文件，不能动。
            let isCopy: Bool
        }

        private struct Entry {
            let name: String
            let content: Result<URL, BridgeFailure>
            /// 选中它的界面；其他应用交来的没有。
            let owner: ObjectIdentifier?
            /// 提交期间被放弃：这次失败后不再保留。
            var isAbandoned = false
        }

        private struct Submission {
            enum Outcome {
                case created(String)
                /// 已经发出但没有收到答复：任务可能已建，不能重发。
                case unconfirmed(BridgeFailure)
                case failed(BridgeFailure)
            }

            let name: String
            let outcome: Outcome
        }

        private struct Options {
            let saveDir: String
            let queueId: String
            let startPaused: Bool
        }

        private let shell: Shell
        /// 每次启动用新目录，清理残留时不会碰到这次收到的文件。
        private let directory = TorrentFile.root.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        private var entries: [String: Entry] = [:]
        private var submissions: [String: Task<Submission, Never>] = [:]

        init(_ shell: Shell) {
            self.shell = shell
            let current = directory
            Task {
                do {
                    try await TorrentFile.removeLeftovers(except: current)
                } catch {
                    ShellLog.app.failure("remove old torrent files", error)
                }
            }
        }

        // MARK: - 收入

        /// 其他应用交来的文件：返回可用的令牌，以及第一个不可用文件的原因。
        func receive(_ documents: [Document]) async -> (tokens: [TorrentToken], failure: BridgeFailure?) {
            let results = await read(documents)
            let failure = results.lazy.compactMap { result -> BridgeFailure? in
                if case let .failure(failure) = result.content { failure } else { nil }
            }.first
            let usable = results.filter { if case .success = $0.content { true } else { false } }
            return (usable.map { add($0, owner: nil) }, failure)
        }

        /// 打开文件选择器。不可用的文件也给令牌，提交时逐个报告原因；没有一个可用时直接抛出原因。
        func pick(for request: HostRequest) async throws -> [TorrentToken] {
            let urls = try await TorrentPicker.pick(from: request.presenter())
            let results = await read(urls.map { Document(url: $0, isCopy: false) })
            var failure: BridgeFailure?
            var isUsable = false
            for result in results {
                switch result.content {
                case .success: isUsable = true
                case let .failure(reason): failure = failure ?? reason
                }
            }
            if !isUsable, let failure { throw failure }
            guard request.isCurrent else {
                for result in results { delete(result.content) }
                throw BridgeFailure.cancelled
            }
            return results.map { add($0, owner: ObjectIdentifier(request.interface)) }
        }

        private struct Received {
            let name: String
            let size: Int64
            let content: Result<URL, BridgeFailure>
        }

        private func read(_ documents: [Document]) async -> [Received] {
            var results: [Received] = []
            for document in documents {
                let name = document.url.lastPathComponent
                switch await TorrentFile.stash(document, in: directory) {
                case let .stored(file, size):
                    results.append(Received(name: name, size: size, content: .success(file)))
                case let .rejected(issue, size):
                    results.append(Received(name: name, size: size, content: .failure(failure(issue, name: name))))
                }
            }
            return results
        }

        private func failure(_ issue: TorrentFile.Issue, name: String) -> BridgeFailure {
            let texts = shell.texts
            return switch issue {
            case let .unreadable(error): texts.failure(error, .torrentImportReadFailed, ["name": name])
            case .empty: texts.failure(.invalidArgument, .torrentImportEmpty, ["name": name])
            case .tooLarge: texts.failure(.invalidArgument, .torrentImportTooLarge, ["name": name])
            case .notTorrent: texts.failure(.invalidArgument, .torrentImportNotTorrent, ["name": name])
            }
        }

        private func add(_ received: Received, owner: ObjectIdentifier?) -> TorrentToken {
            let token = UUID().uuidString.lowercased()
            entries[token] = Entry(name: received.name, content: received.content, owner: owner)
            return TorrentToken(token: token, name: received.name, size: received.size)
        }

        // MARK: - 放弃

        func discard(_ tokens: [String]) {
            for token in tokens {
                if submissions[token] == nil { remove(token) } else { entries[token]?.isAbandoned = true }
            }
        }

        /// 界面关闭或重新载入：它选中的文件不会再有人提交。
        func discardAll(of interface: NshHost) {
            let owner = ObjectIdentifier(interface)
            discard(entries.filter { $0.value.owner == owner }.map(\.key))
        }

        private func remove(_ token: String) {
            if let entry = entries.removeValue(forKey: token) { delete(entry.content) }
        }

        private func delete(_ content: Result<URL, BridgeFailure>) {
            guard case let .success(file) = content else { return }
            Task {
                do {
                    try await TorrentFile.delete(file)
                } catch {
                    ShellLog.app.failure("delete a torrent file", error)
                }
            }
        }

        // MARK: - 提交

        /// `files.submitTorrents`：逐个提交，单个失败不影响其余，成功的不回滚。界面中途关闭也会做完。
        func submit(_ arguments: CallArguments) async throws -> JSONValue {
            let tokens = try arguments.strings("tokens")
            let options = Options(
                saveDir: try arguments.optionalString("saveDir")?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "",
                queueId: try arguments.optionalString("queueId") ?? "",
                startPaused: try arguments.optionalBool("startPaused") ?? false
            )
            let hostId = try shell.sessions.link(arguments.string("sessionId")).hostId
            // 自己持有连接：界面关闭会话时，剩下的文件仍能提交完。
            return try await shell.links.withLink(hostId) { link in
                var created: [JSONValue] = []
                var failed: [JSONValue] = []
                var seen = Set<String>()
                for token in tokens where seen.insert(token).inserted {
                    let submission = await submit(token, to: link, options)
                    switch submission.outcome {
                    case let .created(taskId):
                        created.append(.string(taskId))
                    case var .unconfirmed(failure):
                        failure.text = shell.texts(.torrentImportUnconfirmed)
                        failed.append(Self.report(submission.name, failure))
                    case let .failed(failure):
                        failed.append(Self.report(submission.name, failure))
                    }
                }
                return ["created": .array(created), "failed": .array(failed)]
            }
        }

        private static func report(_ name: String, _ failure: BridgeFailure) -> JSONValue {
            ShellLog.app.failure("submit a torrent file", failure, level: .default)
            return failure.json(name: name)
        }

        /// 重复提交得到第一次的结果；只有确定没有建成时才允许重试。
        private func submit(_ token: String, to link: HostLink, _ options: Options) async -> Submission {
            if let running = submissions[token] { return await running.value }
            let task = Task { await attempt(token, to: link, options) }
            submissions[token] = task
            let submission = await task.value
            if case .failed = submission.outcome {
                submissions[token] = nil
                if entries[token]?.isAbandoned == true { remove(token) }
            } else {
                remove(token)
            }
            return submission
        }

        private func attempt(_ token: String, to link: HostLink, _ options: Options) async -> Submission {
            guard let entry = entries[token] else {
                return Submission(name: "", outcome: .failed(shell.texts.failure(.notFound, .appTorrentExpired)))
            }
            let file: URL
            switch entry.content {
            case let .success(url): file = url
            case let .failure(reason): return Submission(name: entry.name, outcome: .failed(reason))
            }
            let content: String
            do {
                content = try await TorrentFile.base64(file)
            } catch {
                // 系统可能清理了临时目录。
                return Submission(name: entry.name, outcome: .failed(shell.texts.failure(error, .appTorrentExpired)))
            }
            let params: JSONValue = [
                "request": [
                    "url": "",
                    "saveDir": .string(options.saveDir),
                    "queueId": .string(options.queueId),
                    "torrentB64": .string(content),
                    "startPaused": .bool(options.startPaused),
                ],
                "unattended": false,
            ]
            do throws(BridgeFailure) {
                let result = try await link.invoke("daemon.task.create", params)
                guard let taskId = result["taskId"]?.stringValue else {
                    // 主机接受了请求，只是回执读不出任务号。
                    let failure = BridgeFailure(.internal, "daemon.task.create returned no task id")
                    return Submission(name: entry.name, outcome: .unconfirmed(failure))
                }
                return Submission(name: entry.name, outcome: .created(taskId))
            } catch {
                let isUncertain = CaptureDelivery.isUploadUncertain(error)
                return Submission(name: entry.name, outcome: isUncertain ? .unconfirmed(error) : .failed(error))
            }
        }
    }

    /// 种子文件的读取与粗校验，都不在主线程上做。
    private nonisolated enum TorrentFile {
        enum Issue: Error {
            case unreadable(any Error)
            case empty
            case tooLarge
            /// 不是 bencode 字典，或没有 `info` 键（登录页、误选文件）。
            case notTorrent
        }

        enum Stashed {
            case stored(URL, size: Int64)
            case rejected(Issue, size: Int64)
        }

        /// 与主机的种子上限一致（`REQUEST_BODY_LIMIT`）。
        static let maxBytes = 4 * 1024 * 1024

        static var root: URL { FileManager.default.temporaryDirectory.appending(path: "torrent-inbox", directoryHint: .isDirectory) }

        @concurrent
        static func removeLeftovers(except current: URL) async throws {
            let files = FileManager.default
            guard files.fileExists(atPath: root.path) else { return }
            for item in try files.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)
            where item.lastPathComponent != current.lastPathComponent {
                try files.removeItem(at: item)
            }
        }

        @concurrent
        static func delete(_ file: URL) async throws { try FileManager.default.removeItem(at: file) }

        @concurrent
        static func base64(_ file: URL) async throws -> String { try Data(contentsOf: file).base64EncodedString() }

        @concurrent
        static func stash(_ document: TorrentInbox.Document, in directory: URL) async -> Stashed {
            defer { if document.isCopy { removeCopy(document.url) } }
            let data: Data
            do {
                data = try read(document.url)
            } catch {
                ShellLog.app.failure("read a torrent file", error)
                return .rejected(.unreadable(error), size: 0)
            }
            let size = Int64(data.count)
            if let issue = validate(data) { return .rejected(issue, size: size) }
            let file = directory.appending(path: UUID().uuidString, directoryHint: .notDirectory)
            do {
                try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                try data.write(to: file, options: .atomic)
            } catch {
                ShellLog.app.failure("store a torrent file", error)
                return .rejected(.unreadable(error), size: size)
            }
            return .stored(file, size: size)
        }

        private static func validate(_ data: Data) -> Issue? {
            if data.isEmpty { return .empty }
            if data.count > maxBytes { return .tooLarge }
            guard data.first == UInt8(ascii: "d"), data.range(of: Data("4:info".utf8)) != nil else { return .notTorrent }
            return nil
        }

        /// 至多读上限加一字节，足以判定「过大」。协调读取会先把 iCloud 里的文件下载下来。
        private static func read(_ url: URL) throws -> Data {
            let isScoped = url.startAccessingSecurityScopedResource()
            defer { if isScoped { url.stopAccessingSecurityScopedResource() } }
            var result: Result<Data, any Error> = .failure(CocoaError(.fileReadUnknown))
            var failure: NSError?
            NSFileCoordinator().coordinate(readingItemAt: url, options: .withoutChanges, error: &failure) { actual in
                result = Result {
                    let handle = try FileHandle(forReadingFrom: actual)
                    defer { try? handle.close() }
                    return try handle.read(upToCount: maxBytes + 1) ?? Data()
                }
            }
            if let failure { throw failure }
            return try result.get()
        }

        /// 只删系统收件箱里的副本。
        private static func removeCopy(_ url: URL) {
            guard url.deletingLastPathComponent().lastPathComponent.hasSuffix("Inbox") else { return }
            do {
                try FileManager.default.removeItem(at: url)
            } catch {
                ShellLog.app.failure("remove the received copy of a torrent file", error)
            }
        }
    }

    /// 系统文件选择器。
    private final class TorrentPicker: NSObject, UIDocumentPickerDelegate {
        private var continuation: CheckedContinuation<[URL], any Error>?

        private init(_ continuation: CheckedContinuation<[URL], any Error>) { self.continuation = continuation }

        /// 窗口随选择器一起关闭时没有回调，按取消处理。
        deinit { continuation?.resume(throwing: BridgeFailure.cancelled) }

        static func pick(from presenter: UIViewController) async throws -> [URL] {
            let type = UTType("org.bittorrent.torrent") ?? UTType(filenameExtension: "torrent", conformingTo: .data) ?? .data
            return try await withCheckedThrowingContinuation { continuation in
                let picker = UIDocumentPickerViewController(forOpeningContentTypes: [type])
                let delegate = TorrentPicker(continuation)
                picker.allowsMultipleSelection = true
                picker.delegate = delegate
                // 选择器不持有代理，让两者同寿命。
                objc_setAssociatedObject(picker, &associationKey, delegate, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
                presenter.present(picker, animated: true)
            }
        }

        private static var associationKey: UInt8 = 0

        func documentPicker(_: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
            finish(urls.isEmpty ? .failure(BridgeFailure.cancelled) : .success(urls))
        }

        func documentPickerWasCancelled(_: UIDocumentPickerViewController) { finish(.failure(BridgeFailure.cancelled)) }

        private func finish(_ result: Result<[URL], any Error>) {
            continuation?.resume(with: result)
            continuation = nil
        }
    }
#endif
