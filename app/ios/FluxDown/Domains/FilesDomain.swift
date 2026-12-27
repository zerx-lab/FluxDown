import Foundation
import ObjectiveC
import QuickLook
import ShellKit
import UIKit
import UniformTypeIdentifiers

/// 文件与目录（CONTRACT §3.5）。种子的选择与提交在 `CaptureDomain`；`export.*` 是 Android 专有。
///
/// 路径规则与磁盘判断在 `DocumentTree`，这里负责系统界面与错误文案。
final class FilesDomain: ShellDomain {
    private let shell: Shell
    private let documents = DocumentTree(root: LocalPaths.documents.path)
    private let log = ShellLog.logger("files")

    init(_ shell: Shell) { self.shell = shell }

    func register(_ calls: CallTable) {
        let documents = documents

        calls.on(.filesOpen) { [unowned self] request in
            let entry = try await entry(at: request.arguments.string("path"))
            if entry.isDirectory {
                try await showInFiles(entry.path)
            } else {
                try requireReadable(entry)
                try request.presenter().present(FilePreview(URL(filePath: entry.path)), animated: true)
            }
            return .null
        }

        // 给的是文件时显示它所在的文件夹。
        calls.on(.filesOpenFolder) { [unowned self] request in
            let entry = try await entry(at: request.arguments.string("path"))
            try await showInFiles(entry.isDirectory ? entry.path : (entry.path as NSString).deletingLastPathComponent)
            return .null
        }

        calls.on(.filesShare) { [unowned self] request in
            let items: [Any]
            if let paths = request.arguments["paths"], !paths.isNull {
                items = try await shareableFiles(request.arguments.strings("paths"))
            } else {
                items = [try request.arguments.string("text")]
            }
            return ["completed": .bool(await SharePanel.share(items, from: try request.presenter()))]
        }

        calls.on(.filesCanOpen) { request in
            let path = try request.arguments.string("path")
            let entry = try await Self.onDisk { () throws -> DocumentTree.Entry? in
                do { return try documents.entry(path) } catch is DocumentError { return nil }
            }
            return [
                "file": .bool(entry.map { !$0.isDirectory && $0.isReadable } ?? false),
                "folder": .bool(entry != nil),
            ]
        }

        calls.on(.filesPickDirectory) { [unowned self] request in
            let initial = try request.arguments.optionalString("initial")
            // 起始位置只是方便用户：记录的目录已不可用时从文稿目录开始。
            let start = try await Self.onDisk { () throws -> String in
                guard let initial else { return documents.root }
                do { return try documents.list(initial).path } catch is DocumentError { return documents.root }
            }
            let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.folder])
            picker.directoryURL = URL(filePath: start, directoryHint: .isDirectory)
            guard let url = await PickerResult.pick(picker, from: try request.presenter()) else {
                throw BridgeFailure.cancelled
            }
            let entry = try await browsing { try documents.entry(url.path(percentEncoded: false)) }
            return ["path": .string(entry.path)]
        }

        calls.on(.filesListDirectories) { [unowned self] request in
            let path = try request.arguments.string("path")
            let listing = try await browsing { try documents.list(path) }
            return [
                "path": .string(listing.path),
                "parent": JSONValue(optional: listing.parent),
                "entries": .array(listing.directories.map { ["name": .string($0.name), "path": .string($0.path)] }),
                "access": "ok",
            ]
        }

        calls.on(.filesCreateDirectory) { [unowned self] request in
            let parent = try request.arguments.string("parent")
            let name = try request.arguments.text("name")
            let path = try await browsing(creating: name) { try documents.createDirectory(in: parent, name: name) }
            return ["path": .string(path)]
        }

        calls.on(.filesCheckDirectory) { [unowned self] request in
            let path = try request.arguments.string("path")
            let isInside = documents.resolve(path) != nil
            let (writable, space) = try await browsing {
                (try documents.isWritable(path), isInside ? try documents.space() : nil)
            }
            return [
                "writable": .bool(writable), "needsAccess": false, "removable": false,
                "freeBytes": JSONValue(optional: space?.free),
            ]
        }

        calls.on(.filesStorage) { [unowned self] _ in
            let space = try await browsing { try documents.space() }
            return [
                "defaultDir": .string(documents.root),
                "publicDir": nil,
                "volumes": [
                    [
                        "label": .string(UIDevice.current.localizedModel),
                        "path": .string(documents.root),
                        "removable": false,
                        "freeBytes": .int(space.free),
                        "totalBytes": .int(space.total),
                    ]
                ],
            ]
        }

        calls.on(.filesReadText) { [unowned self] request in
            let types = Self.contentTypes(try request.arguments.strings("mimeTypes"))
            let picker = UIDocumentPickerViewController(forOpeningContentTypes: types)
            guard let url = await PickerResult.pick(picker, from: try request.presenter()) else {
                throw BridgeFailure.cancelled
            }
            let name = url.lastPathComponent
            do {
                return ["name": .string(name), "text": .string(try await Self.readText(url))]
            } catch ImportText.Failure.tooLarge {
                throw shell.texts.failure(.invalidArgument, .appImportTooLarge, ["name": name])
            } catch ImportText.Failure.notText {
                throw shell.texts.failure(.invalidArgument, .appImportNotText, ["name": name])
            } catch {
                throw failure(error, .mobileOpenFileFailed)
            }
        }

        // 文件类型由扩展名决定，iOS 用不到 `mime`。
        calls.on(.filesExportText) { [unowned self] request in
            let text = try request.arguments.text("text")
            let requested = try request.arguments.string("name")
            do {
                let name = try DocumentTree.validName(requested)
                let file = try await Self.onDisk { try Self.writeTemporary(text, name: name) }
                let picked: URL?
                do {
                    let picker = UIDocumentPickerViewController(forExporting: [file], asCopy: true)
                    picked = await PickerResult.pick(picker, from: try request.presenter())
                } catch {
                    await removeTemporary(file)
                    throw error
                }
                await removeTemporary(file)
                return ["completed": .bool(picked != nil)]
            } catch {
                throw failure(error, .appFileSaveFailed, name: requested)
            }
        }
    }

    // MARK: - 打开

    private func entry(at path: String) async throws(BridgeFailure) -> DocumentTree.Entry {
        let documents = documents
        do {
            return try await Self.onDisk { try documents.entry(path) }
        } catch DocumentError.missing, DocumentError.outside {
            // 文稿目录之外的文件对应用来说同样不存在。
            throw shell.texts.failure(.notFound, .mobileFileNotFound)
        } catch {
            throw failure(error, .mobileOpenFileFailed)
        }
    }

    private func requireReadable(_ entry: DocumentTree.Entry) throws(BridgeFailure) {
        guard entry.isReadable else { throw shell.texts.failure(.permissionDenied, .mobileOpenFileFailed) }
    }

    /// 有一个不能分享就整体拒绝，写明是哪个文件。
    private func shareableFiles(_ paths: [String]) async throws -> [URL] {
        guard !paths.isEmpty else { throw BridgeFailure.invalid("paths must not be empty") }
        let documents = documents
        let results = try await Self.onDisk { paths.map { path in Swift.Result { try documents.entry(path) } } }
        return try zip(paths, results).map { path, result in
            let name = (path as NSString).lastPathComponent
            let entry: DocumentTree.Entry
            do {
                entry = try result.get()
            } catch DocumentError.missing, DocumentError.outside {
                throw shell.texts.failure(.notFound, .appShareFileMissing, ["name": name])
            } catch {
                throw failure(error, .offlineTorrentUnreadable, name: name)
            }
            guard !entry.isDirectory else {
                throw shell.texts.failure(.unsupported, .appShareFolder, ["name": name])
            }
            guard entry.isReadable else {
                throw shell.texts.failure(.permissionDenied, .offlineTorrentUnreadable, ["name": name])
            }
            return URL(filePath: entry.path)
        }
    }

    private func showInFiles(_ directory: String) async throws(BridgeFailure) {
        guard let url = DocumentTree.filesAppURL(directory: directory), await UIApplication.shared.open(url) else {
            throw shell.texts.failure(.unavailable, .appFilesAppUnavailable)
        }
    }

    // MARK: - 磁盘

    /// 在主线程之外执行。
    @concurrent
    private nonisolated static func onDisk<Value: Sendable>(
        _ work: @Sendable () throws -> Value
    ) async throws -> Value {
        try work()
    }

    /// 目录类操作：失败时给出目录的文案。`creating` 是正在新建的文件夹名。
    private func browsing<Value: Sendable>(
        creating name: String? = nil, _ work: @Sendable () throws -> Value
    ) async throws(BridgeFailure) -> Value {
        do {
            return try await Self.onDisk(work)
        } catch {
            throw failure(error, name == nil ? .mobileLocalFolderReadFailed : .mobileLocalFolderCreateFailed, name: name)
        }
    }

    /// - Parameter fallback: 没有更具体的说明时显示的文案。
    private func failure(_ error: any Error, _ fallback: TextKey, name: String? = nil) -> BridgeFailure {
        let texts = shell.texts
        let args = name.map { ["name": $0] } ?? [:]
        switch error {
        case let failure as BridgeFailure: return failure
        case DocumentError.outside: return texts.failure(.unsupported, .appFolderOutsideDocuments)
        case DocumentError.missing, DocumentError.notDirectory:
            return texts.failure(.notFound, .mobileLocalFolderReadFailed)
        case DocumentError.nameInvalid: return texts.failure(.invalidArgument, .mobileLocalFolderNameInvalid)
        case DocumentError.nameTooLong: return texts.failure(.invalidArgument, .mobileLocalFolderNameTooLong)
        case DocumentError.nameTaken: return texts.failure(.conflict, fallback, args)
        case let DocumentError.system(code):
            guard let known = POSIXErrorCode(rawValue: code) else {
                return texts.failure(.ioError, fallback, args, cause: "errno \(code)")
            }
            return texts.failure(POSIXError(known), fallback, args)
        default:
            var failure = texts.failure(error, fallback, args)
            if failure.code == .internal { failure.code = .ioError }
            return failure
        }
    }

    // MARK: - 导入与导出

    /// 认不出的类型放宽为任意文件，免得用户要选的文件是灰的；内容由读取时检查。
    private static func contentTypes(_ mimeTypes: [String]) -> [UTType] {
        var types: [UTType] = []
        for mime in mimeTypes {
            if mime == "text/*" {
                types.append(.text)
            } else if let type = UTType(mimeType: mime), !type.isDynamic {
                types.append(type)
            } else {
                return [.data]
            }
        }
        return types.isEmpty ? [.data] : types
    }

    /// 文件可能还在 iCloud 上：协调读取会先把它下载下来并一直阻塞，所以不占用并发线程池。
    private nonisolated static func readText(_ url: URL) async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                continuation.resume(with: Swift.Result { try coordinatedText(url) })
            }
        }
    }

    private nonisolated static func coordinatedText(_ url: URL) throws -> String {
        let isScoped = url.startAccessingSecurityScopedResource()
        defer { if isScoped { url.stopAccessingSecurityScopedResource() } }
        // 先看大小，过大的不必下载。
        if let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize, size > ImportText.maxBytes {
            throw ImportText.Failure.tooLarge
        }
        var coordinationError: NSError?
        var result: Swift.Result<String, any Error>?
        NSFileCoordinator().coordinate(readingItemAt: url, options: .withoutChanges, error: &coordinationError) { url in
            result = Swift.Result { try ImportText.read(url) }
        }
        guard let result else { throw coordinationError ?? CocoaError(.fileReadUnknown) }
        return try result.get()
    }

    /// 独占一个临时目录，导出的文件名才能与要求的一致。
    private nonisolated static func writeTemporary(_ text: String, name: String) throws -> URL {
        let files = FileManager.default
        let directory = files.temporaryDirectory
            .appending(path: "fluxdown-export-\(UUID().uuidString)", directoryHint: .isDirectory)
        try files.createDirectory(at: directory, withIntermediateDirectories: true)
        let file = directory.appending(path: name, directoryHint: .notDirectory)
        do {
            try Data(text.utf8).write(to: file)
        } catch {
            try files.removeItem(at: directory)
            throw error
        }
        return file
    }

    /// 清理失败不影响导出结果，系统会回收临时目录。
    private func removeTemporary(_ file: URL) async {
        do {
            try await Self.onDisk { try FileManager.default.removeItem(at: file.deletingLastPathComponent()) }
        } catch {
            log.failure("remove the export copy", error)
        }
    }
}

// MARK: - 系统界面

/// 快速查看一个文件。
private final class FilePreview: QLPreviewController, QLPreviewControllerDataSource {
    private let file: URL

    init(_ file: URL) {
        self.file = file
        super.init(nibName: nil, bundle: nil)
        dataSource = self
    }

    @available(*, unavailable)
    required init?(coder _: NSCoder) { nil }

    func numberOfPreviewItems(in _: QLPreviewController) -> Int { 1 }

    func previewController(_: QLPreviewController, previewItemAt _: Int) -> any QLPreviewItem { file as NSURL }
}

/// 等待文件选择器的结果。
///
/// 只由选择器持有：窗口被系统关掉时回调不会来，选择器释放即视为取消，等待不会悬空。
private final class PickerResult: NSObject, UIDocumentPickerDelegate {
    private static var key: UInt8 = 0

    private var continuation: CheckedContinuation<URL?, Never>?

    private init(_ continuation: CheckedContinuation<URL?, Never>) { self.continuation = continuation }

    /// 弹出选择器并等它关闭；取消时为 nil。
    static func pick(_ picker: UIDocumentPickerViewController, from presenter: UIViewController) async -> URL? {
        await withCheckedContinuation { continuation in
            let result = PickerResult(continuation)
            objc_setAssociatedObject(picker, &key, result, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
            picker.delegate = result
            presenter.present(picker, animated: true)
        }
    }

    private func resolve(_ url: URL?) {
        continuation?.resume(returning: url)
        continuation = nil
    }

    func documentPicker(_: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) { resolve(urls.first) }

    func documentPickerWasCancelled(_: UIDocumentPickerViewController) { resolve(nil) }

    deinit { continuation?.resume(returning: nil) }
}
