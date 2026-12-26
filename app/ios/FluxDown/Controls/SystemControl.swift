import NativeShell
import ShellKit
import UIKit

/// 注册给界面的系统控件（CONTRACT §3.12）。名字随 `host.params.controls` 告诉界面，没有列出的由界面自绘。
enum SystemControl: String, CaseIterable {
    case `switch`
    case segmented
    case slider
    case stepper
    case time

    /// 界面创建组件时用的名字。
    var component: String { "fluxdown.\(rawValue)" }

    func make(_ context: NshComponentContext) -> any NshComponent {
        switch self {
        case .switch: SwitchControl(context)
        case .segmented: SegmentedControl(context)
        case .slider: SliderControl(context)
        case .stepper: StepperControl(context)
        case .time: TimeControl(context)
        }
    }
}

/// 系统控件组件。值由界面说了算：用户操作后控件已经显示新值，界面处理完事件再用 `show` 命令送回此刻的值，
/// 没有采纳（先弹确认、保存失败）时控件由此回到原处。
protocol ControlComponent: NshComponent {
    /// 属性被去掉时 `value` 为 `.null`。
    func set(_ name: String, _ value: JSONValue)
}

extension ControlComponent {
    func setProp(_ name: String, _ value: Any?) {
        set(name, JSONValue(value) ?? .null)
    }

    /// `show` 的参数与属性同名，照属性处理。
    func command(_ name: String, _ args: Any?) {
        guard name == "show", let values = args as? [String: Any] else { return }
        for (name, value) in values { setProp(name, value) }
    }
}

/// 装着一个系统控件的容器：控件按自身高度居中，容器里都是它的触控区。
final class ControlBox: UIView {
    private let control: UIControl
    /// 宽度占满容器；否则用控件自己的宽度。
    private let fillsWidth: Bool
    private let onSize: (CGSize) -> Void
    private var controlSize = CGSize.zero

    init(_ control: UIControl, fillsWidth: Bool = false, onSize: @escaping (CGSize) -> Void) {
        self.control = control
        self.fillsWidth = fillsWidth
        self.onSize = onSize
        super.init(frame: .zero)
        addSubview(control)
        measure()
    }

    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("not used") }

    /// 控件自身的大小变了（换了文字或字号）时重报；界面没有写明宽高时用它排版。
    func measure() {
        let size = control.systemLayoutSizeFitting(UIView.layoutFittingCompressedSize)
        guard size != controlSize else { return }
        controlSize = size
        onSize(size)
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        // NSH 把从右到左写在外面的容器上，子视图不会继承。
        let direction = superview?.semanticContentAttribute ?? .unspecified
        if control.semanticContentAttribute != direction { control.semanticContentAttribute = direction }
        measure()
        let width = fillsWidth ? bounds.width : controlSize.width
        control.frame = CGRect(
            x: ((bounds.width - width) / 2).rounded(), y: ((bounds.height - controlSize.height) / 2).rounded(),
            width: width, height: controlSize.height
        )
    }

    /// 落在控件外面的触点算作控件上最近的一点。
    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard super.hitTest(point, with: event) != nil else { return nil }
        let area = control.bounds.insetBy(dx: 1, dy: 1)
        let point = convert(point, to: control)
        let nearest = CGPoint(
            x: min(max(point.x, area.minX), area.maxX), y: min(max(point.y, area.minY), area.maxY)
        )
        return control.hitTest(nearest, with: event) ?? control
    }
}

extension UIColor {
    /// 界面的颜色令牌；不是颜色时为 nil，由系统决定。
    convenience init?(_ value: JSONValue) {
        guard let color = value.stringValue.flatMap(CSSColor.init) else { return nil }
        self.init(color)
    }

    convenience init(_ color: CSSColor) {
        self.init(
            red: CGFloat(color.red) / 255, green: CGFloat(color.green) / 255, blue: CGFloat(color.blue) / 255,
            alpha: CGFloat(color.alpha) / 255
        )
    }
}
