/// 一次桥接调用的参数对象。取值失败统一为 `invalidArgument`，消息只写字段名，不回显值。
public struct CallArguments: Equatable, Sendable {
    private let fields: [String: JSONValue]

    /// `nil` / `null` 视为空对象；其余非对象参数不合法。
    public init(_ value: JSONValue?) throws(BridgeFailure) {
        switch value {
        case nil, .null?: fields = [:]
        case let .object(fields)?: self.fields = fields
        default: throw .invalid("arguments must be an object")
        }
    }

    public subscript(key: String) -> JSONValue? { fields[key] }

    /// 必填字符串；空串也算缺失。
    public func string(_ key: String) throws(BridgeFailure) -> String {
        guard let value = fields[key]?.stringValue, !value.isEmpty else { throw .invalid("\(key) is required") }
        return value
    }

    /// 可选字符串：缺省 / `null` / 空串 → nil；类型不对则失败。
    public func optionalString(_ key: String) throws(BridgeFailure) -> String? {
        guard let value = fields[key], !value.isNull else { return nil }
        guard let text = value.stringValue else { throw .invalid("\(key) must be a string") }
        return text.isEmpty ? nil : text
    }

    /// 必填文本；允许空串（导出空文件）。
    public func text(_ key: String) throws(BridgeFailure) -> String {
        guard let value = fields[key]?.stringValue else { throw .invalid("\(key) is required") }
        return value
    }

    public func bool(_ key: String) throws(BridgeFailure) -> Bool {
        guard let value = fields[key]?.boolValue else { throw .invalid("\(key) must be a boolean") }
        return value
    }

    public func optionalBool(_ key: String) throws(BridgeFailure) -> Bool? {
        guard let value = fields[key], !value.isNull else { return nil }
        guard let flag = value.boolValue else { throw .invalid("\(key) must be a boolean") }
        return flag
    }

    public func strings(_ key: String) throws(BridgeFailure) -> [String] {
        guard let items = fields[key]?.arrayValue else { throw .invalid("\(key) must be an array") }
        var values: [String] = []
        values.reserveCapacity(items.count)
        for item in items {
            guard let value = item.stringValue else { throw .invalid("\(key) must contain strings") }
            values.append(value)
        }
        return values
    }

    public func object(_ key: String) throws(BridgeFailure) -> [String: JSONValue] {
        guard let value = fields[key]?.objectValue else { throw .invalid("\(key) must be an object") }
        return value
    }
}
