import NativeShell
import ShellKit
import UIKit

/// `fluxdown.segmented`：`UISegmentedControl`，各段等宽。
///
/// 系统控件放不下文字时只会截断，所以用 `measure` 报告写全要多宽，由界面决定何时改用竖排。
final class SegmentedControl: ControlComponent {
    let view: UIView
    private let control = UISegmentedControl()
    private let box: ControlBox
    private let context: NshComponentContext
    private var titles: [String] = []
    private var selected = UISegmentedControl.noSegment
    private var reportedWidth: CGFloat = 0

    init(_ context: NshComponentContext) {
        self.context = context
        box = ControlBox(control, fillsWidth: true) { context.setSize($0) }
        view = box
        control.addAction(
            UIAction { [unowned control] _ in context.emit("change", ["selected": control.selectedSegmentIndex]) },
            for: .valueChanged
        )
    }

    func set(_ name: String, _ value: JSONValue) {
        switch name {
        case "titles":
            let titles = value.arrayValue?.compactMap(\.stringValue) ?? []
            guard titles != self.titles else { return }
            self.titles = titles
            control.removeAllSegments()
            for (index, title) in titles.enumerated() {
                control.insertSegment(withTitle: title, at: index, animated: false)
            }
            select(animated: false)
            report()
        case "selected":
            selected = value.intValue.map(Int.init) ?? UISegmentedControl.noSegment
            select(animated: view.window != nil)
        case "enabled":
            control.isEnabled = value.boolValue ?? true
        case "fontSize":
            guard let size = value.doubleValue else { return }
            // 粗细照系统缺省。
            control.setTitleTextAttributes([.font: UIFont.systemFont(ofSize: size)], for: .normal)
            control.setTitleTextAttributes([.font: UIFont.systemFont(ofSize: size, weight: .medium)], for: .selected)
            report()
        default:
            break
        }
    }

    private func select(animated: Bool) {
        let index = titles.indices.contains(selected) ? selected : UISegmentedControl.noSegment
        guard control.selectedSegmentIndex != index else { return }
        guard animated else {
            control.selectedSegmentIndex = index
            return
        }
        UIView.animate(withDuration: 0.25) { [control] in
            control.selectedSegmentIndex = index
            control.layoutIfNeeded()
        }
    }

    private func report() {
        box.measure()
        let width = control.intrinsicContentSize.width.rounded(.up)
        guard width != reportedWidth, !titles.isEmpty else { return }
        reportedWidth = width
        context.emit("measure", ["width": Double(width)])
    }
}
