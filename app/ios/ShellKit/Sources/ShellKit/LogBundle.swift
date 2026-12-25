import Foundation

/// 引擎打不开时的日志包：直接读磁盘上的日志文件，逐行脱敏后打成 zip。
///
/// 引擎正常时由它自己打包，不走这里。
public enum LogBundle {
    /// 一个日志目录，以及它的文件在包里放在哪个目录下。
    public struct Source: Sendable {
        public var name: String
        public var directory: URL

        public init(name: String, directory: URL) {
            self.name = name
            self.directory = directory
        }
    }

    /// 每个日志目录最多读这么多，从最新的文件算起。
    public static let maxSourceBytes = 8 * 1024 * 1024
    static let maxFiles = 5

    /// 写出 `archive`，已有的会被替换。
    ///
    /// 读不了的日志在包里留下原因，不影响其余部分；只有写不出包才抛出错误。
    /// - Parameter report: 外壳的诊断文本，已经脱敏。
    public static func write(
        _ sources: [Source], report: String, to archive: URL, maxSourceBytes: Int = maxSourceBytes
    ) throws {
        let files = FileManager.default
        let staging = archive.deletingPathExtension()
        try files.createDirectory(at: staging, withIntermediateDirectories: true)
        let result = Result {
            try Data(report.utf8).write(to: staging.appendingPathComponent("diagnostics.txt"))
            for source in sources {
                try copy(source, to: staging.appendingPathComponent(source.name, isDirectory: true), limit: maxSourceBytes)
            }
            try zip(staging, to: archive)
        }
        try files.removeItem(at: staging)
        try result.get()
    }

    /// `x.log`，以及轮转出来的 `x.log.1`。
    static func isLog(_ name: String) -> Bool {
        if name.hasSuffix(".log") { return true }
        guard let range = name.range(of: ".log.", options: .backwards) else { return false }
        let suffix = name[range.upperBound...]
        return !suffix.isEmpty && suffix.utf8.allSatisfy { (48 ... 57).contains($0) }
    }

    /// 截去开头时，不完整的第一行整行丢掉：它可能只剩下密钥，前面的字段名已经被截走，认不出来。
    static func redacted(_ tail: Data, omitted: Int) -> Data {
        var output = Data()
        output.reserveCapacity(tail.count)
        var rest = tail[...]
        if omitted > 0 {
            output.append(contentsOf: "[truncated: first \(omitted) bytes omitted]\n".utf8)
            rest = rest.firstIndex(of: newline).map { rest[($0 + 1)...] } ?? rest[rest.endIndex...]
        }
        while !rest.isEmpty {
            let end = rest.firstIndex(of: newline) ?? rest.endIndex
            autoreleasepool {
                output.append(contentsOf: DiagnosticReport.redact(String(decoding: rest[..<end], as: UTF8.self)).utf8)
            }
            output.append(newline)
            rest = end < rest.endIndex ? rest[(end + 1)...] : rest[end...]
        }
        return output
    }

    private static let newline = UInt8(ascii: "\n")

    private static func copy(_ source: Source, to directory: URL, limit: Int) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let logs: [URL]
        do {
            logs = try newestLogs(in: source.directory)
        } catch {
            let reason = DiagnosticReport.redact("unavailable: \(error.localizedDescription)")
            return try Data(reason.utf8).write(to: directory.appendingPathComponent("unavailable.txt"))
        }
        var remaining = limit
        for log in logs where remaining > 0 {
            let content: Data
            do {
                let (tail, omitted) = try readTail(log, limit: remaining)
                remaining -= tail.count
                content = redacted(tail, omitted: omitted)
            } catch {
                content = Data(DiagnosticReport.redact("unavailable: \(error.localizedDescription)").utf8)
            }
            try content.write(to: directory.appendingPathComponent(log.lastPathComponent))
        }
    }

    private static func newestLogs(in directory: URL) throws -> [URL] {
        let keys: Set<URLResourceKey> = [.isRegularFileKey, .contentModificationDateKey]
        return try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: Array(keys))
            .filter { isLog($0.lastPathComponent) }
            .compactMap { url -> (url: URL, modified: Date)? in
                let values = try url.resourceValues(forKeys: keys)
                guard values.isRegularFile == true else { return nil }
                return (url, values.contentModificationDate ?? .distantPast)
            }
            .sorted { $0.modified > $1.modified }
            .prefix(maxFiles)
            .map(\.url)
    }

    private static func readTail(_ file: URL, limit: Int) throws -> (tail: Data, omitted: Int) {
        let handle = try FileHandle(forReadingFrom: file)
        defer { try? handle.close() }
        let size = Int(try handle.seekToEnd())
        let omitted = max(0, size - limit)
        try handle.seek(toOffset: UInt64(omitted))
        return (try handle.read(upToCount: limit) ?? Data(), omitted)
    }

    /// 系统为上传目录准备的 zip；它只在回调期间有效，所以要移走。
    private static func zip(_ directory: URL, to archive: URL) throws {
        var coordination: NSError?
        var result: Result<Void, any Error>?
        NSFileCoordinator().coordinate(readingItemAt: directory, options: .forUploading, error: &coordination) { zipped in
            result = Result {
                let files = FileManager.default
                if files.fileExists(atPath: archive.path) { try files.removeItem(at: archive) }
                try files.moveItem(at: zipped, to: archive)
            }
        }
        if let coordination { throw coordination }
        guard let result else { throw CocoaError(.fileWriteUnknown) }
        try result.get()
    }
}
