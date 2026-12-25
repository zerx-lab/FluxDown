import Foundation

/// 用户选来导入的文本文件（`files.readText`）：限量读取与解码。
public enum ImportText {
    /// 契约 §3.5 的上限。
    public static let maxBytes = 4 * 1024 * 1024

    public enum Failure: Error, Equatable, Sendable {
        case tooLarge
        case notText
    }

    /// 至多读到上限再多一个字节，不会把大文件读进内存。
    public static func read(_ url: URL) throws -> String {
        let file = try FileHandle(forReadingFrom: url)
        // 只读句柄，关闭失败不影响已读到的内容。
        defer { try? file.close() }
        let data = try file.read(upToCount: maxBytes + 1) ?? Data()
        guard data.count <= maxBytes else { throw Failure.tooLarge }
        guard let text = decode(data) else { throw Failure.notText }
        return text
    }

    /// 按 BOM 识别 UTF-8 / UTF-16，没有 BOM 时要求是合法的 UTF-8；不是文本返回 nil，不猜其他编码。
    public static func decode(_ data: Data) -> String? {
        let text: String? = if data.starts(with: [0xEF, 0xBB, 0xBF]) {
            String(validating: data.dropFirst(3), as: UTF8.self)
        } else if data.starts(with: [0xFF, 0xFE]) {
            utf16(data.dropFirst(2), high: 1)
        } else if data.starts(with: [0xFE, 0xFF]) {
            utf16(data.dropFirst(2), high: 0)
        } else {
            String(validating: data, as: UTF8.self)
        }
        guard let text, !text.utf8.contains(0) else { return nil }
        return text
    }

    /// - Parameter high: 高位字节在每个单元里的位置。
    private static func utf16(_ data: Data, high: Int) -> String? {
        guard data.count.isMultiple(of: 2) else { return nil }
        let units = stride(from: data.startIndex, to: data.endIndex, by: 2).lazy.map { index in
            UInt16(data[index + high]) << 8 | UInt16(data[index + 1 - high])
        }
        return String(validating: units, as: UTF16.self)
    }
}
