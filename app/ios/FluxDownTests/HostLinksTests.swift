import Darwin
import Foundation
import ShellKit
import Testing

@testable import FluxDown

struct HostLinksTests {
    /// 主机还在连接时移除它：等待中的会话立即得到「没有这台主机」，不等连接超时，也不当成用户取消。
    @Test func removingAHostSettlesItsPendingConnection() async throws {
        // 只监听、不应答：连接停在握手上。
        let server = socket(AF_INET, SOCK_STREAM, 0)
        defer { close(server) }
        var address = sockaddr_in()
        address.sin_family = sa_family_t(AF_INET)
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        var size = socklen_t(MemoryLayout<sockaddr_in>.size)
        let isListening = withUnsafeMutablePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(server, $0, size) == 0 && listen(server, 1) == 0 && getsockname(server, $0, &size) == 0
            }
        }
        try #require(isListening)

        let suite = "test.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let hosts = HostStore(defaults: defaults)
        let links = HostLinks(core: CoreClient(), hosts: hosts, lifecycle: AppLifecycle())
        let host = try hosts.add(
            name: "NAS", endpoint: "http://127.0.0.1:\(UInt16(bigEndian: address.sin_port))",
            accessKey: "key", linkFingerprint: nil
        )

        let pending = Task { try await links.acquire(host.id) }
        await Task.yield()
        try hosts.remove(host.id)
        links.drop(host.id)

        let failure = await #expect(throws: BridgeFailure.self) { _ = try await pending.value }
        #expect(failure?.code == .notFound)
    }
}
