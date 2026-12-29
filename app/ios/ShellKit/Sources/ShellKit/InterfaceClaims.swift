/// 哪些界面要求占用某项资源（屏幕常亮、局域网浏览）。
///
/// 要求留到界面撤回或消失为止；提出要求的界面看不见时不占用，重新看见后自动恢复，界面不必再说一次。
public struct InterfaceClaims<Interface: Hashable> {
    private var claimants: Set<Interface> = []

    public init() {}

    public mutating func set(_ interface: Interface, _ claims: Bool) {
        if claims { claimants.insert(interface) } else { claimants.remove(interface) }
    }

    /// 现在该不该占用。
    public func isActive(visible: some Sequence<Interface>) -> Bool {
        visible.contains(where: claimants.contains)
    }
}
