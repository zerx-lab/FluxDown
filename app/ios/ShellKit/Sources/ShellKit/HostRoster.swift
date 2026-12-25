import Foundation

/// 已保存的远端主机。字段与旧版 `hosts.remotes` 的 JSON 相同；凭据在钥匙串，不在这里。
public struct SavedHost: Codable, Equatable, Sendable {
    public var id: String
    public var name: String
    public var endpoint: String
    /// 非空 = 经局域网配对添加，凭据是设备控制凭据，指纹是主机的链路身份；旧数据没有这个字段。
    public var linkFingerprint: String?

    public init(id: String, name: String, endpoint: String, linkFingerprint: String? = nil) {
        self.id = id
        self.name = name
        self.endpoint = endpoint
        self.linkFingerprint = linkFingerprint
    }

    public var json: JSONValue {
        [
            "id": .string(id), "name": .string(name), "endpoint": .string(endpoint),
            "linkFingerprint": JSONValue(optional: linkFingerprint),
        ]
    }
}

/// 主机名册：列表与当前主机。落盘键与旧版一致，覆盖安装后直接可用。
public struct HostRoster: Equatable, Sendable {
    public static let localId = "local"
    /// `UserDefaults`：`[SavedHost]` 的 JSON 数据。
    public static let listKey = "hosts.remotes"
    /// `UserDefaults`：当前远端主机的 id；没有 = 当前是本机。
    public static let currentKey = "hosts.lastRemote"

    public private(set) var hosts: [SavedHost]
    public private(set) var currentId: String

    /// - Throws: 整段数据不是 JSON 数组。单个条目损坏只跳过该条，不连累其余主机。
    public init(listData: Data?, currentRemote: String?) throws {
        hosts = try listData.map { try JSONDecoder().decode([Lossy].self, from: $0).compactMap(\.host) } ?? []
        currentId = Self.localId
        if let currentRemote, host(currentRemote) != nil { currentId = currentRemote }
    }

    public init() {
        hosts = []
        currentId = Self.localId
    }

    private struct Lossy: Decodable {
        var host: SavedHost?
        init(from decoder: any Decoder) throws { host = try? SavedHost(from: decoder) }
    }

    public func encodedList() throws -> Data { try JSONEncoder().encode(hosts) }

    /// 写回 `currentKey` 的值；本机为 nil。
    public var currentRemote: String? { currentId == Self.localId ? nil : currentId }

    public func host(_ id: String) -> SavedHost? { hosts.first { $0.id == id } }

    public func contains(_ id: String) -> Bool { id == Self.localId || host(id) != nil }

    /// 新增主机；同一链路指纹已保存过时原位更新地址（名称沿用用户已有的），不会多出一台。
    public mutating func add(name: String, endpoint: String, linkFingerprint: String?) -> SavedHost {
        if let linkFingerprint, let index = hosts.firstIndex(where: { $0.linkFingerprint == linkFingerprint }) {
            hosts[index].endpoint = endpoint
            return hosts[index]
        }
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let host = SavedHost(
            id: UUID().uuidString.lowercased(), name: trimmed.isEmpty ? Self.displayName(for: endpoint) : trimmed,
            endpoint: endpoint, linkFingerprint: linkFingerprint
        )
        hosts.append(host)
        return host
    }

    public mutating func update(_ id: String, name: String?, endpoint: String?) throws(BridgeFailure) -> SavedHost {
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { throw BridgeFailure(.notFound, "host not found") }
        if let name = name?.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty { hosts[index].name = name }
        if let endpoint { hosts[index].endpoint = endpoint }
        return hosts[index]
    }

    /// 移除当前主机后回到本机。
    public mutating func remove(_ id: String) throws(BridgeFailure) -> SavedHost {
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { throw BridgeFailure(.notFound, "host not found") }
        if currentId == id { currentId = Self.localId }
        return hosts.remove(at: index)
    }

    public mutating func setCurrent(_ id: String) throws(BridgeFailure) {
        guard contains(id) else { throw BridgeFailure(.notFound, "host not found") }
        currentId = id
    }

    /// `hosts.list` 的返回与 `hosts.changed` 的载荷。
    public var json: JSONValue {
        ["hosts": .array(hosts.map(\.json)), "currentId": .string(currentId)]
    }

    /// 没有取名时用地址里的主机名。
    static func displayName(for endpoint: String) -> String {
        let text = endpoint.contains("://") ? endpoint : "http://\(endpoint)"
        guard let host = URLComponents(string: text)?.host, !host.isEmpty else { return endpoint }
        return host.trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
    }
}
