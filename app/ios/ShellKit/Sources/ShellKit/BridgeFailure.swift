import Foundation

/// 一次桥接调用的失败（CONTRACT §3）。`jsonText` 是交给 TSX 的错误消息文本：
/// `{"code":…,"message":…,"text":…,"data":{"reason":…,"retryable":…,…}}`；`text` 与 `data` 没有就不写。
public struct BridgeFailure: Error, Equatable, Sendable {
    /// 协议 `ApplicationErrorCode` 的拼写，加外壳自有的 `permissionDenied`、`ioError`。
    public enum Code: String, CaseIterable, Sendable {
        case protocolIncompatible
        case unauthorized
        case invalidArgument
        case notFound
        case conflict
        case unavailable
        case timeout
        case cancelled
        case unsupported
        case `internal`
        case permissionDenied
        case ioError
    }

    /// Rust 核心给出的附加信息；TSX 据 `reason` 选文案、据 `retryable` 决定是否给重试入口。
    public struct Detail: Equatable, Sendable {
        public let reason: String?
        public let retryable: Bool
        /// 请求确定没有送到主机（协议的 `dispatchNotDelivered`）：重发不会重复。
        public let isUndelivered: Bool
        /// 协议的 `RpcErrorData`，原样交给 TSX：它还要看 `field` 等外壳不读的字段。
        private let protocolData: JSONValue?

        public init(reason: String?, retryable: Bool, isUndelivered: Bool = false) {
            self.reason = reason
            self.retryable = retryable
            self.isUndelivered = isUndelivered
            protocolData = nil
        }

        /// - Parameter json: Rust `InvokeError` 的 `data`。
        public init(protocolJSON json: String) throws {
            let data = try JSONValue(json: Data(json.utf8))
            reason = data["reason"]?.stringValue
            retryable = data["retryable"]?.boolValue ?? false
            isUndelivered = data["dispatchNotDelivered"]?.boolValue ?? false
            protocolData = data
        }

        fileprivate var json: JSONValue {
            if let protocolData { return protocolData }
            var fields: [String: JSONValue] = ["reason": JSONValue(optional: reason), "retryable": .bool(retryable)]
            if isUndelivered { fields["dispatchNotDelivered"] = true }
            return .object(fields)
        }
    }

    public var code: Code
    /// 给开发者看的英文说明或原文，界面从不显示。里面可能有文件名、路径与主机地址，日志里只能标为隐私。
    public var message: String
    /// 可以直接显示的完整句子。只在比错误码知道得更多时才有；没有时界面按 `code` 说明。
    public var text: String?
    public var detail: Detail?
    /// 来自系统错误时，各层的错误域与错误码。
    private var systemCodes: String?

    /// 要带 `text` 时用 `ShellTexts.failure`。
    public init(_ code: Code, _ message: String, text: String? = nil, detail: Detail? = nil) {
        self.code = code
        self.message = message
        self.text = text
        self.detail = detail
    }

    public static let cancelled = BridgeFailure(.cancelled, "cancelled by the user")

    public static func unsupported(_ call: String) -> BridgeFailure {
        BridgeFailure(.unsupported, "\(call) is not available on iOS")
    }

    public static func invalid(_ message: String) -> BridgeFailure {
        BridgeFailure(.invalidArgument, message)
    }

    public var json: JSONValue { .object(fields) }

    /// 一次处理多个文件时其中一个的失败：同样的形状，加上文件名。
    public func json(name: String) -> JSONValue {
        .object(fields.merging(["name": .string(name)]) { _, new in new })
    }

    private var fields: [String: JSONValue] {
        var fields: [String: JSONValue] = ["code": .string(code.rawValue), "message": .string(message)]
        if let text { fields["text"] = .string(text) }
        if let detail { fields["data"] = detail.json }
        return fields
    }

    /// 失败里可以公开的全部内容：错误码、协议的 `reason`、系统错误的域与编号。公开的日志会附进诊断报告，
    /// 而报告承诺不含链接、文件名、主机地址和账户信息。
    public var publicSummary: String {
        [code.rawValue, detail?.reason, systemCodes].compactMap(\.self).joined(separator: " ")
    }

    public var jsonText: String {
        do {
            return try json.jsonText()
        } catch {
            // 只含字符串与布尔，编码不会失败；保留错误码，让 TSX 仍能识别。
            return "{\"code\":\"\(code.rawValue)\",\"message\":\"\"}"
        }
    }

    /// 归一任意错误：文件系统错误按含义映射，其余作为 `internal`。
    public static func wrap(_ error: any Error) -> BridgeFailure {
        switch error {
        case let failure as BridgeFailure:
            return failure
        case is CancellationError, CocoaError.userCancelled:
            return .cancelled
        default:
            var failure = system(error)
            failure.systemCodes = trace(error)
            return failure
        }
    }

    private static func system(_ error: any Error) -> BridgeFailure {
        switch error {
        case _ where isOutOfSpace(error):
            BridgeFailure(.ioError, trace(error), text: CocoaError(.fileWriteOutOfSpace).localizedDescription)
        case let cocoa as CocoaError:
            BridgeFailure(code(for: cocoa), trace(cocoa), text: cocoa.localizedDescription)
        case let posix as POSIXError:
            BridgeFailure(code(for: posix.code), posix.localizedDescription)
        default:
            BridgeFailure(.internal, (error as NSError).localizedDescription)
        }
    }

    /// 空间不足常常包在笼统的「无法保存」里面，要逐层看。
    static func isOutOfSpace(_ error: any Error) -> Bool {
        layers(of: error).contains { layer in
            switch layer.domain {
            case NSCocoaErrorDomain: layer.code == CocoaError.Code.fileWriteOutOfSpace.rawValue
            case NSPOSIXErrorDomain: layer.code == Int(ENOSPC) || layer.code == Int(EDQUOT)
            default: false
            }
        }
    }

    /// 各层的错误域与错误码，由外到内。
    private static func trace(_ error: any Error) -> String {
        layers(of: error).map { "\($0.domain) \($0.code)" }.joined(separator: " <- ")
    }

    private static func layers(of error: any Error) -> some Sequence<NSError> {
        sequence(first: error as NSError) { $0.underlyingErrors.first.map { $0 as NSError } }
    }

    private static func code(for error: CocoaError) -> Code {
        switch error.code {
        case .fileNoSuchFile, .fileReadNoSuchFile: .notFound
        case .fileReadNoPermission, .fileWriteNoPermission, .fileWriteVolumeReadOnly: .permissionDenied
        case .fileWriteFileExists: .conflict
        default: .ioError
        }
    }

    private static func code(for error: POSIXErrorCode) -> Code {
        switch error {
        case .ENOENT: .notFound
        case .EACCES, .EPERM, .EROFS: .permissionDenied
        case .EEXIST: .conflict
        default: .ioError
        }
    }
}

extension ShellTexts {
    /// 带说明的失败：界面显示词条，日志记词条键与 `cause`。
    public func failure(
        _ code: BridgeFailure.Code, _ key: TextKey, _ args: [String: String] = [:],
        cause: String? = nil, detail: BridgeFailure.Detail? = nil
    ) -> BridgeFailure {
        let message = cause.map { "\(key.rawValue): \($0)" } ?? key.rawValue
        return BridgeFailure(code, message, text: self(key, args), detail: detail)
    }

    /// 由已有的错误得到的失败，原因留在 `message`。空间不足总是照实说明，其余显示 `key`；不给 `key` 时同 `wrap`。
    public func failure(_ error: any Error, _ key: TextKey? = nil, _ args: [String: String] = [:]) -> BridgeFailure {
        var failure = BridgeFailure.wrap(error)
        if BridgeFailure.isOutOfSpace(error) {
            failure.text = self(.appStorageFull)
        } else if let key {
            failure.text = self(key, args)
        }
        return failure
    }
}
