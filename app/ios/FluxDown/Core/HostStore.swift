import Foundation
import Security
import ShellKit

/// 已保存的远端主机：名册在 `UserDefaults`，凭据在钥匙串。键与服务名沿用旧版，覆盖安装后主机不丢。
final class HostStore {
    private let defaults: UserDefaults
    private(set) var roster: HostRoster
    /// 主机增删改，或切换了当前主机。
    let changed = Channel<HostRoster>()

    init(defaults: UserDefaults) {
        self.defaults = defaults
        do {
            roster = try HostRoster(
                listData: defaults.data(forKey: HostRoster.listKey),
                currentRemote: defaults.string(forKey: HostRoster.currentKey)
            )
        } catch {
            ShellLog.app.failure("read the saved hosts", error)
            roster = HostRoster()
        }
    }

    /// 访问密钥或配对得到的设备凭据。只在外壳内使用，不交给 TSX，不写日志。
    func credential(_ id: String) throws(BridgeFailure) -> String {
        guard let key = try HostKeychain.get(id) else {
            throw BridgeFailure(.unauthorized, "the access key is not on this device")
        }
        return key
    }

    func add(
        name: String, endpoint: String, accessKey: String, linkFingerprint: String?
    ) throws(BridgeFailure) -> SavedHost {
        var next = roster
        let host = next.add(name: name, endpoint: endpoint, linkFingerprint: linkFingerprint)
        try HostKeychain.set(accessKey, for: host.id)
        try save(next)
        return host
    }

    func update(_ id: String, name: String?, endpoint: String?, accessKey: String?) throws(BridgeFailure) -> SavedHost {
        var next = roster
        let host = try next.update(id, name: name, endpoint: endpoint)
        if let accessKey { try HostKeychain.set(accessKey, for: id) }
        try save(next)
        return host
    }

    /// 先删凭据再删名册：凭据删不掉时主机仍在列表里，用户可以重试。
    func remove(_ id: String) throws(BridgeFailure) {
        var next = roster
        _ = try next.remove(id)
        try HostKeychain.delete(id)
        try save(next)
    }

    func setCurrent(_ id: String) throws(BridgeFailure) {
        var next = roster
        try next.setCurrent(id)
        try save(next)
    }

    private func save(_ next: HostRoster) throws(BridgeFailure) {
        guard next != roster else { return }
        let list: Data
        do { list = try next.encodedList() } catch { throw BridgeFailure.wrap(error) }
        defaults.set(list, forKey: HostRoster.listKey)
        defaults.set(next.currentRemote, forKey: HostRoster.currentKey)
        roster = next
        changed.send(next)
    }
}

/// 主机凭据：通用密码项，账户 = 主机 id，不随备份迁移到新设备。
private enum HostKeychain {
    private static let service = "com.fluxdown.app.host-access-key"

    private static func query(_ id: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: id,
        ]
    }

    static func set(_ secret: String, for id: String) throws(BridgeFailure) {
        try delete(id)
        var item = query(id)
        item[kSecValueData as String] = Data(secret.utf8)
        item[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        try check(SecItemAdd(item as CFDictionary, nil))
    }

    static func get(_ id: String) throws(BridgeFailure) -> String? {
        var item = query(id)
        item[kSecReturnData as String] = true
        item[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(item as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        try check(status)
        return (result as? Data).map { String(decoding: $0, as: UTF8.self) }
    }

    static func delete(_ id: String) throws(BridgeFailure) {
        let status = SecItemDelete(query(id) as CFDictionary)
        if status != errSecItemNotFound { try check(status) }
    }

    private static func check(_ status: OSStatus) throws(BridgeFailure) {
        guard status != errSecSuccess else { return }
        let reason = SecCopyErrorMessageString(status, nil) as String? ?? "OSStatus \(status)"
        throw BridgeFailure(.internal, "keychain: \(reason)")
    }
}
