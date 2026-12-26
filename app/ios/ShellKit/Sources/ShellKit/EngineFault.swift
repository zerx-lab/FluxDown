/// 界面引擎（NSH）报告的错误是否已经让它停下。
///
/// 事件处理器里的异常与单次调用超时只报告、引擎继续跑；内存耗尽或超过配额会停掉引擎，画面留在原地但不再响应，
/// 外壳要重新载入界面。
public enum EngineFault {
    /// NSH 0.11 停机消息的固定片段。
    private static let markers = ["was stopped", "out of memory"]

    public static func isFatal(_ message: String) -> Bool {
        let text = message.lowercased()
        return markers.contains(where: text.contains)
    }

    /// 说明只由引擎写、只提到代码里的名字的异常。
    private static let engineErrors: Set<Substring> = ["TypeError", "ReferenceError", "RangeError", "InternalError"]

    /// 可以公开的部分。引擎自己的异常取首行；其余只取类型名：没人处理的调用失败也走这里，说明里可能有文件名与主机地址。
    public static func publicSummary(_ message: String) -> String {
        let text = message.lowercased()
        if let marker = markers.first(where: text.contains) { return marker }
        let line = message.prefix { !$0.isNewline }.prefix(200)
        guard let name = line.prefix(while: { $0 != ":" }).split(separator: " ").last else { return "unknown error" }
        if engineErrors.contains(name) { return String(line) }
        return name.hasSuffix("Error") && name.allSatisfy { $0.isASCII && $0.isLetter } ? String(name) : "unknown error"
    }
}

/// 自动重新载入的次数限制：短时间内反复停机说明重载救不回来，改由用户决定。
public struct ReloadBudget: Equatable, Sendable {
    static let limit = 2
    static let window: Duration = .seconds(60)

    private var recent: [ContinuousClock.Instant] = []

    public init() {}

    public mutating func allows(at now: ContinuousClock.Instant) -> Bool {
        recent.removeAll { now - $0 > Self.window }
        guard recent.count < Self.limit else { return false }
        recent.append(now)
        return true
    }
}
