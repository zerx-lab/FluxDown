/// 等待确认的唤起，合并规则同 Android `CaptureQueue`。
///
/// 每个界面同时只处理一个，`finish` 之后才轮到下一个；一个窗口没处理完，不妨碍交给另一个窗口。
/// 只合并还没有交给界面的相邻请求，不改动用户正在编辑的那一个。
public struct CaptureQueue: Sendable {
    public enum Next: Equatable, Sendable {
        /// 没有可交出的：队列空，或这个界面还在处理上一个。
        case idle
        /// 队首仍可能与接下来的唤起合并，到时再问。
        case wait(until: ContinuousClock.Instant)
        case deliver(CaptureRequest)
    }

    /// 浏览器批量下载逐条唤起：安静这么久就开始确认，整批再长也不超过上限。
    static let quiet = Duration.seconds(1)
    static let longest = Duration.seconds(3)

    /// 已交给界面、还没有收到 `capture.done` 的请求。
    private var open: [ObjectIdentifier: CaptureRequest] = [:]
    private var pending: [CaptureRequest] = []
    private var firstOffer = ContinuousClock.now
    private var lastOffer = ContinuousClock.now

    public init() {}

    public mutating func offer(_ request: CaptureRequest, at now: ContinuousClock.Instant) {
        if pending.isEmpty { firstOffer = now }
        lastOffer = now
        if let last = pending.last, last.canMerge(request) {
            pending[pending.count - 1].merge(request)
        } else {
            pending.append(request)
        }
    }

    /// 取出下一个交给 `interface`。
    public mutating func next(for interface: ObjectIdentifier, at now: ContinuousClock.Instant) -> Next {
        guard open[interface] == nil, let head = pending.first else { return .idle }
        if pending.count == 1, head.isMergeable {
            let ready = min(lastOffer + Self.quiet, firstOffer + Self.longest)
            if now < ready { return .wait(until: ready) }
        }
        pending.removeFirst()
        open[interface] = head
        return .deliver(head)
    }

    /// `id` 不是 `interface` 正在处理的请求时返回 nil。
    public mutating func finish(_ id: String, by interface: ObjectIdentifier) -> CaptureRequest? {
        guard let finished = open[interface], finished.id == id else { return nil }
        open[interface] = nil
        return finished
    }

    /// 界面关闭或重新载入：它没处理完的请求回到队首，等下一个界面接手。
    public mutating func release(_ interface: ObjectIdentifier) {
        if let request = open.removeValue(forKey: interface) { pending.insert(request, at: 0) }
    }
}
