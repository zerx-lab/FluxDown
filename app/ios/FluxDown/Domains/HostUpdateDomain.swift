import CoreBindings
import Foundation
import ShellKit

/// 协议版本不同、打不开会话的主机：只能更新它的连接（CONTRACT §3.2）。
final class HostUpdateDomain: ShellDomain {
    private struct Open {
        let link: HostUpdateLink
        let interface: NshHost
    }

    private let shell: Shell
    private var open: [String: Open] = [:]

    init(_ shell: Shell) { self.shell = shell }

    func register(_ calls: CallTable) {
        calls.on(.hostUpdateOpen) { [unowned self] request in
            try await connect(request.arguments.string("hostId"), for: request)
        }
        calls.on(.hostUpdateCheck) { [unowned self] request in
            let channel = try request.arguments.optionalString("channel")
            return try await status(request) { try await $0.check(channel: channel) }
        }
        calls.on(.hostUpdateInstall) { [unowned self] request in try await status(request) { try await $0.install() } }
        calls.on(.hostUpdateCancel) { [unowned self] request in try await status(request) { try await $0.cancel() } }
        calls.on(.hostUpdateClose) { [unowned self] request in
            close(try request.arguments.string("linkId"))
            return .null
        }
    }

    func interfaceDidReset(_ interface: NshHost) {
        for (id, item) in open where item.interface === interface { close(id) }
    }

    private func connect(_ hostId: String, for request: HostRequest) async throws -> JSONValue {
        let link = try await shell.links.openHostUpdate(hostId)
        guard request.isCurrent else {
            link.disconnect()
            throw BridgeFailure.cancelled
        }
        let interface = request.interface
        let id = UUID().uuidString.lowercased()
        open[id] = Open(link: link, interface: interface)
        Task { await forward(link, id, to: interface) }
        return [
            "linkId": .string(id),
            "hostVersion": .string(link.host().serviceVersion),
            "hostIsNewer": .bool(link.hostIsNewer()),
        ]
    }

    private func close(_ id: String) { open.removeValue(forKey: id)?.link.disconnect() }

    private func forward(_ link: HostUpdateLink, _ id: String, to interface: NshHost) async {
        while let text = await link.nextStatus() {
            guard open[id] != nil else { return }
            do {
                interface.send(.hostUpdateStatus, ["linkId": .string(id), "status": try JSONValue(json: Data(text.utf8))])
            } catch {
                ShellLog.core.failure("read the host update status", error)
            }
        }
        // 主机重启或断开。界面主动关闭的不再通知。
        guard open.removeValue(forKey: id) != nil else { return }
        interface.send(.hostUpdateClosed, ["linkId": .string(id)])
    }

    private func status(
        _ request: HostRequest, _ command: (HostUpdateLink) async throws -> String
    ) async throws -> JSONValue {
        guard let item = open[try request.arguments.string("linkId")] else {
            throw BridgeFailure(.unavailable, "the update link is closed")
        }
        do {
            return try JSONValue(json: Data(try await command(item.link).utf8))
        } catch {
            throw BridgeFailure(core: error)
        }
    }
}
