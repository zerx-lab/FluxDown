import Foundation
import ShellKit

/// 主机名册（CONTRACT §3.3）。
final class HostsDomain: ShellDomain {
    private let shell: Shell

    init(_ shell: Shell) {
        self.shell = shell
        shell.hosts.changed.observe { [interfaces = shell.interfaces] roster in
            interfaces.send(.hostsChanged, roster.json)
        }
    }

    func register(_ calls: CallTable) {
        let hosts = shell.hosts
        let links = shell.links

        calls.on(.hostsList) { _ in hosts.roster.json }

        // 先真实连接再保存：地址、密钥、协议不对时，名册不变，原因直接交给界面。
        // 协议版本不同的主机要先存下来才能更新它，界面这时以 `verify: false` 再调一次。
        calls.on(.hostsAdd) { request in
            let endpoint = try Self.trimmed(request.arguments.string("endpoint"), "endpoint")
            let accessKey = try Self.trimmed(request.arguments.string("accessKey"), "accessKey")
            let fingerprint = try request.arguments.optionalString("linkFingerprint")
            let name = try request.arguments.optionalString("name") ?? ""
            if try request.arguments.optionalBool("verify") != false {
                try await links.verify(endpoint: endpoint, accessKey: accessKey)
            }
            let host = try hosts.add(
                name: name, endpoint: endpoint, accessKey: accessKey, linkFingerprint: fingerprint
            )
            // 重新配对会原位更新已有的主机，旧连接还拿着旧凭据。
            links.drop(host.id)
            return ["host": host.json]
        }

        // 不带 `verify` 时不要求主机在线：关机时也能改地址或密钥。带上时先真实连接，失败则名册不变。
        calls.on(.hostsUpdate) { request in
            let id = try request.arguments.string("id")
            let endpoint = try request.arguments.optionalString("endpoint").map { try Self.trimmed($0, "endpoint") }
            let accessKey = try request.arguments.optionalString("accessKey").map { try Self.trimmed($0, "accessKey") }
            if try request.arguments.optionalBool("verify") == true {
                guard let saved = hosts.roster.host(id) else { throw BridgeFailure(.notFound, "the host is not saved") }
                let key = try accessKey ?? hosts.credential(id)
                try await links.verify(endpoint: endpoint ?? saved.endpoint, accessKey: key)
            }
            let host = try hosts.update(
                id, name: request.arguments.optionalString("name"), endpoint: endpoint, accessKey: accessKey
            )
            if endpoint != nil || accessKey != nil { links.drop(id) }
            return ["host": host.json]
        }

        calls.on(.hostsRemove) { [unowned self] request in
            let id = try request.arguments.string("id")
            let fingerprint = hosts.roster.host(id)?.linkFingerprint
            try hosts.remove(id)
            links.drop(id)
            if let fingerprint { unpair(fingerprint) }
            return .null
        }

        calls.on(.hostsSetCurrent) { request in
            try hosts.setCurrent(request.arguments.string("id"))
            return .null
        }
    }

    /// 解除与已移除主机的配对，让它不再信任这台手机。主机不在线时要到主机上手动解除。
    private func unpair(_ fingerprint: String) {
        let links = shell.links
        Task {
            do {
                try await links.withLink(HostRoster.localId) { link in
                    _ = try await link.invoke("agent.link.remove", ["fingerprint": .string(fingerprint)])
                }
            } catch {
                ShellLog.core.failure("unpair a removed host", error)
            }
        }
    }

    private static func trimmed(_ text: String, _ field: String) throws(BridgeFailure) -> String {
        let value = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else { throw .invalid("\(field) is required") }
        return value
    }
}
