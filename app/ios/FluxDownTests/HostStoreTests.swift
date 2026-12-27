import Foundation
import Security
import ShellKit
import Testing

@testable import FluxDown

struct HostStoreTests {
    /// 覆盖安装：旧版写下的名册与钥匙串项直接可用；移除主机时凭据一起删掉。
    @Test func legacyHostKeepsItsKey() throws {
        let id = UUID().uuidString.lowercased()
        let suite = "test.\(id)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        let item: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: "com.fluxdown.app.host-access-key",
            kSecAttrAccount: id,
        ]
        defer {
            SecItemDelete(item as CFDictionary)
            defaults.removePersistentDomain(forName: suite)
        }
        var added = item
        added[kSecValueData] = Data("old-key".utf8)
        added[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        try #require(SecItemAdd(added as CFDictionary, nil) == errSecSuccess)
        let list = #"[{"id":"\#(id)","name":"NAS","endpoint":"http://192.168.1.5:17800"}]"#
        defaults.set(Data(list.utf8), forKey: "hosts.remotes")
        defaults.set(id, forKey: "hosts.lastRemote")

        let store = HostStore(defaults: defaults)
        #expect(store.roster.currentId == id)
        #expect(try store.credential(id) == "old-key")

        _ = try store.update(id, name: nil, endpoint: nil, accessKey: "new-key")
        #expect(try store.credential(id) == "new-key")

        try store.remove(id)
        #expect(HostStore(defaults: defaults).roster.hosts.isEmpty)
        #expect(SecItemCopyMatching(item as CFDictionary, nil) == errSecItemNotFound)
    }
}
