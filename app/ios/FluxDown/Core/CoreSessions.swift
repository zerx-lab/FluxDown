import CoreBindings
import Foundation
import ShellKit

/// TSX 打开的会话。每个归一个界面所有：主机的事件流原样转给它，界面没了会话就关。
/// 同一台主机的多个会话共用一条底层连接。
///
/// 连接结束后会话仍留着，由界面来关：批量导入的结果还会从旧的事件流送来，界面也还要用这个 id 确认。
final class CoreSessions {
    private struct Session {
        let link: HostLink
        let interface: NshHost
        let wire: WireStream
    }

    private let links: HostLinks
    private var sessions: [String: Session] = [:]

    init(links: HostLinks) { self.links = links }

    func open(_ hostId: String, for request: HostRequest) async throws(BridgeFailure) -> String {
        let link = try await links.acquire(hostId)
        guard request.isCurrent else {
            links.release(link)
            throw .cancelled
        }
        let id = UUID().uuidString.lowercased()
        let session = Session(link: link, interface: request.interface, wire: link.attachWire())
        sessions[id] = session
        Task { await pump(id, session) }
        return id
    }

    /// 会话所在主机的连接，可能已经结束。
    func link(_ sessionId: String) throws(BridgeFailure) -> HostLink {
        guard let session = sessions[sessionId] else {
            throw BridgeFailure(
                .unavailable, "session is closed", detail: .init(reason: nil, retryable: true, isUndelivered: true)
            )
        }
        return session.link
    }

    /// 重复关闭无害。
    func close(_ sessionId: String) {
        guard let session = sessions.removeValue(forKey: sessionId) else { return }
        session.wire.stop()
        links.release(session.link)
    }

    func closeAll(of interface: NshHost) {
        for (id, session) in sessions where session.interface === interface { close(id) }
    }

    private func pump(_ id: String, _ session: Session) async {
        while let batch = await session.wire.nextBatch() {
            // 界面不可见时不再取：积压由核心折叠成快照，恢复后一次补上。
            await session.interface.untilVisible()
            guard sessions[id] != nil else { return }
            session.interface.send(.wire, ["sessionId": .string(id), "batch": .string(batch)])
        }
        // 界面自己关闭的不用再通知它。
        guard sessions[id] != nil else { return }
        session.interface.send(.wireEnd, ["sessionId": .string(id)])
    }
}
