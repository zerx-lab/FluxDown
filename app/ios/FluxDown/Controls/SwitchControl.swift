import NativeShell
import ShellKit
import UIKit

/// `fluxdown.switch`：`UISwitch`。读屏由外面的开关行负责（名称、状态与说明合成一项），这里不重复。
final class SwitchControl: ControlComponent {
    let view: UIView
    private let control = UISwitch()

    init(_ context: NshComponentContext) {
        view = ControlBox(control) { context.setSize($0) }
        control.addAction(
            UIAction { [unowned control] _ in context.emit("change", ["checked": control.isOn]) },
            for: .valueChanged
        )
    }

    func set(_ name: String, _ value: JSONValue) {
        switch name {
        case "checked": control.setOn(value.boolValue ?? false, animated: view.window != nil)
        case "enabled": control.isEnabled = value.boolValue ?? true
        case "tint": control.onTintColor = UIColor(value)
        default: break
        }
    }
}
