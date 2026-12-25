/// 一个点播任务的进度：已写入的分片数，加上当前分片的估计份额。
///
/// 网速慢而分片大时，分片数可能几分钟不变，系统会当作停滞而结束续跑。主机报的已下载字节也只在
/// 分片落盘时才变，所以用速度乘以采样间隔还原片内收到的字节。
///
/// 只要有字节到达就前进；只增不减，也不会越过下一个分片。
struct FragmentMeter: Equatable, Sendable {
    /// 一个分片折合的进度单位。
    static let unit: Int64 = 1_000_000
    /// 当前分片最多算到这个份额，其余等它真正写入。
    private static let shareLimit = 0.95
    /// 份额到这里之前与字节成正比，之后越走越慢：分片可能比平均大，几个分片也可能同时在下载。
    private static let linearShare = 0.8
    /// 还没有写完过分片时，收到这么多字节算走完上限的一半。
    private static let firstFragmentHalf = 4.0 * 1024 * 1024
    /// 两次采样最多按这么多秒计；更久说明应用挂起过。
    private static let longestGap: Int64 = 3

    private(set) var completed: Int64
    private var written: Int64
    private var count: Int64
    /// 自上一个分片写入以来收到的字节。
    private var received = 0.0
    private var sampledAt: Int64?

    var total: Int64 { count * Self.unit }

    init(_ fragments: HlsFragments) {
        written = fragments.written
        count = fragments.total
        completed = fragments.written * Self.unit
    }

    mutating func update(_ fragments: HlsFragments) {
        count = max(fragments.total, written)
        guard fragments.written > written else { return }
        written = fragments.written
        received = 0
        completed = max(completed, written * Self.unit)
    }

    /// - Parameters:
    ///   - stored: 已写入分片的总字节数，用来求平均大小。
    ///   - now: Unix 秒。间隔按整秒计，零头会算进下一次。
    mutating func receive(bps: Int64, stored: Int64, now: Int64) {
        let elapsed = min(max(0, now - (sampledAt ?? now)), Self.longestGap)
        sampledAt = now
        guard bps > 0, elapsed > 0, written < count else { return }
        received += Double(bps) * Double(elapsed)
        let base = written * Self.unit
        let estimate = base + Int64(share(stored: stored) * Double(Self.unit))
        let limit = base + Int64(Self.shareLimit * Double(Self.unit))
        completed = max(completed, min(max(estimate, completed + 1), limit))
    }

    mutating func finish() {
        written = count
        completed = total
    }

    private func share(stored: Int64) -> Double {
        guard written > 0, stored > 0 else {
            return Self.shareLimit * received / (received + Self.firstFragmentHalf)
        }
        let share = received / (Double(stored) / Double(written))
        guard share > Self.linearShare else { return share }
        let rest = Self.shareLimit - Self.linearShare
        let excess = share - Self.linearShare
        return Self.linearShare + rest * excess / (excess + rest)
    }
}
