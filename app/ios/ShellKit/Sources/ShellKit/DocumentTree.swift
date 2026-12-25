import Foundation

/// 文稿目录内的操作失败的原因。
public enum DocumentError: Error, Equatable, Sendable {
    /// 不在文稿目录内：别处的路径、含 `..`，或经符号链接指向外面。
    case outside
    case missing
    /// 要的是文件夹，给的是文件。
    case notDirectory
    case nameInvalid
    case nameTooLong
    /// 已有同名文件。
    case nameTaken
    /// 其余系统错误（errno）。
    case system(Int32)
}

/// 应用文稿目录：iOS 上唯一能保存下载、也能在「文件」应用里看到的位置。
///
/// 覆盖安装后容器路径会变，旧记录里的路径先换算到当前容器再使用（规则同 `native/ios_documents.rs`）。
/// 会读写磁盘的方法不要在主线程调用。
public struct DocumentTree: Sendable {
    public struct Entry: Equatable, Sendable {
        /// 当前容器内的路径。
        public let path: String
        public let isDirectory: Bool
        public let isReadable: Bool
    }

    public struct Directory: Equatable, Sendable {
        public let name: String
        public let path: String
    }

    public struct Listing: Equatable, Sendable {
        /// 实际列出的目录；要的目录不存在时是最近的上级。
        public let path: String
        /// 文稿目录本身没有上级。
        public let parent: String?
        public let directories: [Directory]
    }

    public struct Space: Equatable, Sendable {
        public let free: Int64
        public let total: Int64
    }

    /// APFS 的文件名上限，按 UTF-16 单元计。
    private static let maxNameLength = 255

    public let root: String
    private let rootParts: [String]

    /// - Parameter root: 文稿目录的绝对路径。返回的路径都沿用它的写法。
    public init(root: String) {
        guard let parts = Self.parts(root), !parts.isEmpty else {
            preconditionFailure("the documents directory must be an absolute path")
        }
        self.root = root
        rootParts = parts
    }

    // MARK: - 路径规则（不读磁盘）

    /// 换算到当前容器并规范化；不在文稿目录内时为 nil。不检查是否存在，也不解析符号链接。
    public func resolve(_ path: String) -> String? { relative(path).map(join) }

    /// 「文件」应用里显示这个目录的地址。
    public static func filesAppURL(directory: String) -> URL? {
        directory.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed)
            .flatMap { URL(string: "shareddocuments://\($0)") }
    }

    /// 去掉首尾空白并校验单个文件名。
    public static func validName(_ name: String) throws(DocumentError) -> String {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name != ".", name != "..", !name.utf8.contains(where: { $0 == slash || $0 == 0 }) else {
            throw .nameInvalid
        }
        guard name.utf16.count <= maxNameLength else { throw .nameTooLong }
        return name
    }

    private static let slash = UInt8(ascii: "/")

    /// 绝对路径的各段；相对路径、含 `..` 或空字符时为 nil。
    ///
    /// 按字节切分：`/` 后面跟组合符号时，两者在 Swift 里是同一个 `Character`，按字符切会漏掉分隔。
    private static func parts(_ path: String) -> [String]? {
        guard path.utf8.first == slash, !path.utf8.contains(0) else { return nil }
        var parts = path.utf8.split(separator: slash).map { String(Substring($0)) }
        guard !parts.contains("..") else { return nil }
        parts.removeAll { $0 == "." }
        // 同一个 `/var` 有两种写法。
        if parts.count > 1, parts[0] == "private", parts[1] == "var" { parts.removeFirst() }
        return parts
    }

    /// 相对文稿目录的各段。
    private func relative(_ path: String) -> ArraySlice<String>? {
        guard let parts = Self.parts(path) else { return nil }
        if parts.starts(with: rootParts) { return parts.dropFirst(rootParts.count) }
        // …/Containers/Data/Application/<容器 UUID>/Documents/…
        let container = rootParts.count - 2
        guard container >= 3, parts.count >= rootParts.count,
            rootParts[(container - 3)..<container] == ["Containers", "Data", "Application"],
            UUID(uuidString: rootParts[container]) != nil, rootParts[container + 1] == "Documents",
            parts[..<container] == rootParts[..<container],
            UUID(uuidString: parts[container]) != nil, parts[container + 1] == "Documents"
        else { return nil }
        return parts.dropFirst(rootParts.count)
    }

    private func join(_ relative: ArraySlice<String>) -> String {
        relative.isEmpty ? root : "\(root)/\(relative.joined(separator: "/"))"
    }

    // MARK: - 磁盘

    /// 已存在的文件或文件夹。
    public func entry(_ path: String) throws -> Entry {
        guard let path = resolve(path) else { throw DocumentError.outside }
        guard let isDirectory = try Self.isDirectory(path) else { throw DocumentError.missing }
        try requireInside(path)
        return Entry(path: path, isDirectory: isDirectory, isReadable: access(path, R_OK) == 0)
    }

    /// 列出直接下级文件夹，不含隐藏的和指向外面的。
    public func list(_ path: String) throws -> Listing {
        guard var relative = relative(path) else { throw DocumentError.outside }
        while try Self.isDirectory(join(relative)) != true {
            guard !relative.isEmpty else { throw DocumentError.missing }
            relative.removeLast()
        }
        let directory = join(relative)
        try requireInside(directory)

        let keys: Set<URLResourceKey> = [.isDirectoryKey, .isSymbolicLinkKey]
        // 目录本身是符号链接时，按链接的路径列不出来。
        let children = try FileManager.default.contentsOfDirectory(
            at: URL(filePath: try Self.realPath(directory), directoryHint: .isDirectory),
            includingPropertiesForKeys: Array(keys), options: .skipsHiddenFiles
        )
        var directories: [Directory] = []
        for child in children {
            let values = try child.resourceValues(forKeys: keys)
            let name = child.lastPathComponent
            let path = "\(directory)/\(name)"
            if values.isSymbolicLink == true {
                guard try Self.isDirectory(path) == true, try isInside(path) else { continue }
            } else if values.isDirectory != true {
                continue
            }
            directories.append(Directory(name: name, path: path))
        }
        directories.sort { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        return Listing(
            path: directory, parent: relative.isEmpty ? nil : join(relative.dropLast()), directories: directories
        )
    }

    /// 新建文件夹并返回路径；已有同名文件夹直接使用。
    public func createDirectory(in parent: String, name: String) throws -> String {
        let name = try Self.validName(name)
        let base = try entry(parent)
        guard base.isDirectory else { throw DocumentError.notDirectory }
        let path = "\(base.path)/\(name)"
        if mkdir(path, 0o755) == 0 { return path }
        switch errno {
        case EEXIST:
            guard try Self.isDirectory(path) == true else { throw DocumentError.nameTaken }
            try requireInside(path)
            return path
        case ENAMETOOLONG: throw DocumentError.nameTooLong
        case let code: throw DocumentError.system(code)
        }
    }

    /// 能否把文件保存到这个目录：实际写一个探针文件。目录还不存在时在最近的上级里写，不留下新目录。
    public func isWritable(_ path: String) throws -> Bool {
        guard let relative = relative(path) else { return false }
        guard relative.allSatisfy({ $0.utf16.count <= Self.maxNameLength }), join(relative).utf8.count < Int(PATH_MAX)
        else { return false }
        var directory = root
        for part in relative {
            let next = "\(directory)/\(part)"
            guard let isDirectory = try Self.isDirectory(next) else { break }
            guard isDirectory else { return false }
            directory = next
        }
        guard try isInside(directory) else { return false }

        let probe = "\(directory)/.fluxdown-write-\(UUID().uuidString)"
        let file = open(probe, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0o600)
        guard file >= 0 else {
            switch errno {
            // 空间不足由剩余空间表达，不算只读。
            case ENOSPC, EDQUOT: return true
            case EACCES, EPERM, EROFS, ENOENT: return false
            case let code: throw DocumentError.system(code)
            }
        }
        close(file)
        guard unlink(probe) == 0 else { throw DocumentError.system(errno) }
        return true
    }

    /// 文稿目录所在卷的空间。剩余空间包含系统会为用户下载腾出的部分。
    public func space() throws -> Space {
        let values = try URL(filePath: root, directoryHint: .isDirectory).resourceValues(forKeys: [
            .volumeAvailableCapacityForImportantUsageKey, .volumeAvailableCapacityKey, .volumeTotalCapacityKey,
        ])
        guard let available = values.volumeAvailableCapacity, let total = values.volumeTotalCapacity else {
            throw CocoaError(.fileReadUnknown)
        }
        // 系统算不出可腾出的空间时给 0，此时以实际空闲为准。
        return Space(
            free: max(values.volumeAvailableCapacityForImportantUsage ?? 0, Int64(available)), total: Int64(total)
        )
    }

    /// 跟随符号链接；不存在时为 nil。
    private static func isDirectory(_ path: String) throws -> Bool? {
        var info = stat()
        if stat(path, &info) == 0 { return info.st_mode & S_IFMT == S_IFDIR }
        switch errno {
        case ENOENT, ENOTDIR, ENAMETOOLONG: return nil
        case let code: throw DocumentError.system(code)
        }
    }

    private func requireInside(_ path: String) throws {
        guard try isInside(path) else { throw DocumentError.outside }
    }

    /// 解析符号链接后仍在文稿目录内。路径必须存在。
    private func isInside(_ path: String) throws -> Bool {
        guard let real = Self.parts(try Self.realPath(path)), let realRoot = Self.parts(try Self.realPath(root)) else {
            return false
        }
        return real.starts(with: realRoot)
    }

    private static func realPath(_ path: String) throws -> String {
        guard let real = realpath(path, nil) else {
            throw errno == ENOENT ? DocumentError.missing : DocumentError.system(errno)
        }
        defer { free(real) }
        return String(cString: real)
    }
}
