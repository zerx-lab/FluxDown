import NativeShell
import ShellKit
import UIKit

/// `fluxdown.slider`：`UISlider`。只认 0 到 1 的位置，取值范围、步长、对数刻度与读屏由界面负责。
final class SliderControl: ControlComponent {
    let view: UIView
    private let control = UISlider()
    private let context: NshComponentContext

    init(_ context: NshComponentContext) {
        self.context = context
        view = ControlBox(control, fillsWidth: true) { context.setSize($0) }
        control.addAction(UIAction { [unowned self] _ in emit("change") }, for: .valueChanged)
        control.addAction(
            UIAction { [unowned self] _ in emit("end") },
            for: [.touchUpInside, .touchUpOutside, .touchCancel]
        )
    }

    func set(_ name: String, _ value: JSONValue) {
        switch name {
        case "position":
            // 界面送回的值比手指慢一步，拖动时照用会来回跳；松手后界面还会再送一次。
            guard !control.isTracking else { return }
            control.setValue(Float(value.doubleValue ?? 0), animated: view.window != nil)
        case "enabled": control.isEnabled = value.boolValue ?? true
        case "tint": control.minimumTrackTintColor = UIColor(value)
        default: break
        }
    }

    private func emit(_ event: String) {
        context.emit(event, ["position": Double(control.value)])
    }
}
