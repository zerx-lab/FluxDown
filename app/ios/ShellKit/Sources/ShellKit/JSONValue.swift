import Foundation

/// 可跨并发域传递的 JSON 值。桥接参数、返回值与偏好都用它，不在各处散落 `Any`。
public enum JSONValue: Equatable, Sendable {
    case null
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    /// 从 Foundation JSON 对象转换；不是 JSON 类型（`Date`、`Data` 等）时返回 nil。
    public init?(_ any: Any?) {
        guard let any else {
            self = .null
            return
        }
        switch any {
        case let value as JSONValue:
            self = value
        case is NSNull:
            self = .null
        case let value as NSNumber:
            self = Self.number(value)
        case let value as String:
            self = .string(value)
        case let value as [Any]:
            var items: [JSONValue] = []
            items.reserveCapacity(value.count)
            for element in value {
                guard let item = JSONValue(element) else { return nil }
                items.append(item)
            }
            self = .array(items)
        case let value as [String: Any]:
            var fields: [String: JSONValue] = [:]
            fields.reserveCapacity(value.count)
            for (key, element) in value {
                guard let item = JSONValue(element) else { return nil }
                fields[key] = item
            }
            self = .object(fields)
        default:
            return nil
        }
    }

    /// 解析 JSON 文本；顶层允许是标量。
    public init(json data: Data) throws {
        let object = try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
        guard let value = JSONValue(object) else {
            throw CocoaError(.propertyListReadCorrupt)
        }
        self = value
    }

    /// `true` / `1` 在 Foundation 里都是 `NSNumber`，靠 CoreFoundation 类型区分。
    private static func number(_ value: NSNumber) -> JSONValue {
        if CFGetTypeID(value) == CFBooleanGetTypeID() { return .bool(value.boolValue) }
        if CFNumberIsFloatType(value) {
            let double = value.doubleValue
            if double.rounded() == double, abs(double) < 9_007_199_254_740_992 { return .int(Int64(double)) }
            return .double(double)
        }
        return .int(value.int64Value)
    }

    /// Foundation JSON 对象（交给 `NshAppView` 或 `JSONSerialization`）。
    public var foundation: Any {
        switch self {
        case .null: NSNull()
        case let .bool(value): value
        case let .int(value): value
        case let .double(value): value
        case let .string(value): value
        case let .array(items): items.map(\.foundation)
        case let .object(fields): fields.mapValues(\.foundation)
        }
    }

    /// 紧凑 JSON 文本；键按字典序，便于比较与测试。
    public func jsonText() throws -> String {
        let data = try JSONSerialization.data(
            withJSONObject: foundation, options: [.fragmentsAllowed, .sortedKeys, .withoutEscapingSlashes]
        )
        return String(decoding: data, as: UTF8.self)
    }

    public subscript(key: String) -> JSONValue? {
        if case let .object(fields) = self { fields[key] } else { nil }
    }

    public var stringValue: String? {
        if case let .string(value) = self { value } else { nil }
    }

    public var boolValue: Bool? {
        if case let .bool(value) = self { value } else { nil }
    }

    public var intValue: Int64? {
        switch self {
        case let .int(value): value
        case let .double(value) where value.rounded() == value && abs(value) < 9_007_199_254_740_992: Int64(value)
        default: nil
        }
    }

    /// 整数或有限的小数。
    public var doubleValue: Double? {
        switch self {
        case let .int(value): Double(value)
        case let .double(value) where value.isFinite: value
        default: nil
        }
    }

    public var arrayValue: [JSONValue]? {
        if case let .array(items) = self { items } else { nil }
    }

    public var objectValue: [String: JSONValue]? {
        if case let .object(fields) = self { fields } else { nil }
    }

    public var isNull: Bool { self == .null }
}

extension JSONValue: ExpressibleByStringLiteral, ExpressibleByBooleanLiteral, ExpressibleByIntegerLiteral,
    ExpressibleByArrayLiteral, ExpressibleByDictionaryLiteral, ExpressibleByNilLiteral
{
    public init(stringLiteral value: String) { self = .string(value) }
    public init(booleanLiteral value: Bool) { self = .bool(value) }
    public init(integerLiteral value: Int64) { self = .int(value) }
    public init(arrayLiteral elements: JSONValue...) { self = .array(elements) }
    public init(dictionaryLiteral elements: (String, JSONValue)...) {
        self = .object(Dictionary(elements, uniquingKeysWith: { _, last in last }))
    }
    public init(nilLiteral _: ()) { self = .null }

    /// 可选字符串：nil → `null`。
    public init(optional value: String?) {
        self = value.map(JSONValue.string) ?? .null
    }

    /// 可选整数：nil → `null`。
    public init(optional value: Int64?) {
        self = value.map(JSONValue.int) ?? .null
    }
}
