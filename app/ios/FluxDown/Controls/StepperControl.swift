import NativeShell
import ShellKit
import UIKit

/// `fluxdown.stepper`：`UIStepper`。按住时连续增减，每一步发 `change`，松手发 `end`。
/// 数值的文字与读屏由界面负责。
final class StepperControl: ControlComponent {
    let view: UIView
    private let control = UIStepper()
    private let context: NshComponentContext
    private var enabled = true
    private var hasRange = true
    private var value = 0.0

    init(_ context: NshComponentContext) {
        self.context = context
        view = ControlBox(control) { context.setSize($0) }
        // 界面在外层合成一个可上下调整的项，里面的两个按钮不再单独读。
        control.accessibilityElementsHidden = true
        control.addAction(UIAction { [unowned self] _ in emit("change") }, for: .valueChanged)
        control.addAction(
            UIAction { [unowned self] _ in emit("end") },
            for: [.touchUpInside, .touchUpOutside, .touchCancel]
        )
    }

    func set(_ name: String, _ value: JSONValue) {
        switch name {
        case "value":
            guard !control.isTracking else { return }
            self.value = value.doubleValue ?? 0
            control.value = self.value
        case "range":
            setRange(min: value["min"]?.doubleValue ?? 0, max: value["max"]?.doubleValue, step: value["step"]?.doubleValue ?? 1)
        case "enabled": enabled = value.boolValue ?? true
        default: break
        }
        control.isEnabled = enabled && hasRange
        // 停用的 `UIStepper` 看上去和能用时一样，这里照停用的 `UISwitch` 变淡。
        control.alpha = control.isEnabled ? 1 : 0.5
    }

    /// `UIStepper` 不接受下限不小于上限，中途也不行，所以先放开上限。
    private func setRange(min: Double, max: Double?, step: Double) {
        let max = max ?? .greatestFiniteMagnitude
        hasRange = min < max
        control.maximumValue = .greatestFiniteMagnitude
        control.minimumValue = min
        if hasRange { control.maximumValue = max }
        control.stepValue = step > 0 ? step : 1
        // 数值可能先于范围送到，那时已被默认的 0–100 截断。
        if !control.isTracking { control.value = value }
    }

    private func emit(_ event: String) {
        context.emit(event, ["value": control.value])
    }
}
