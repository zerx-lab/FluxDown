/// 处理唤起前等主机连上：开始时与每次状态变化后，问一次下一步。
public struct CaptureHostWait: Sendable {
    public enum Connection: Equatable, Sendable {
        /// 还在建立首次连接。
        case opening
        case failed(BridgeFailure)
        case live
        /// 断线，核心正在按退避间隔重连。
        case reconnecting
        /// 会话已结束，不会恢复。
        case ended
    }

    public enum Step: Equatable, Sendable {
        case wait
        /// 立即重连，然后继续等。只出现一次，免得反复打断正在进行的尝试。
        case retry
        case ready
        /// 等待期间切换了主机。
        case switched
        case failed(BridgeFailure)
    }

    private var hasRetried = false

    public init() {}

    public mutating func next(_ connection: Connection, isCurrentHost: Bool, isExpired: Bool) -> Step {
        guard isCurrentHost else { return .switched }
        switch connection {
        case .live: return .ready
        case let .failed(failure): return .failed(failure)
        case .ended: return .failed(BridgeFailure(.unavailable, "the host session ended"))
        case .opening, .reconnecting: break
        }
        if isExpired { return .failed(BridgeFailure(.timeout, "no response from host")) }
        guard connection == .reconnecting, !hasRetried else { return .wait }
        hasRetried = true
        return .retry
    }
}
