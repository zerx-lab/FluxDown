import Foundation
import ShellKit

/// 本机保存目录的检查，会访问磁盘。
nonisolated enum SaveDirectory {
    @concurrent
    static func check(_ path: String, trusted: [String]) async -> (path: String, state: CaptureRequest.SaveDirState) {
        let resolved = resolve(path)
        let state = CaptureSaveDir.state(
            resolved, container: resolve(LocalPaths.documents.path), trusted: trusted.map(resolve)
        )
        switch state {
        case .ready: return create(resolved) ? (resolved, .ready) : (path, .unwritable)
        case .unwritable: return (path, .unwritable)
        case .none, .confirm: return (resolved, state)
        }
    }

    @concurrent
    static func isWritable(_ path: String) async -> Bool { create(path) }

    /// 相对路径保持原样，随后按「不在文稿目录内」拒绝。
    private static func resolve(_ path: String) -> String {
        let path = path.trimmingCharacters(in: .whitespaces)
        guard path.hasPrefix("/") else { return path }
        return URL(filePath: path, directoryHint: .isDirectory).resolvingSymlinksInPath().standardizedFileURL.path
    }

    private static func create(_ path: String) -> Bool {
        do {
            try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: true)
        } catch {
            ShellLog.app.failure("create the save directory", error)
            return false
        }
        return FileManager.default.isWritableFile(atPath: path)
    }
}
