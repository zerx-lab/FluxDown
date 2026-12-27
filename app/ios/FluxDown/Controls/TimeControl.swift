import NativeShell
import ShellKit
import UIKit

/// `fluxdown.time`：compact 样式的 `UIDatePicker`，选一天里的某一分钟。
///
/// 按 24 小时制显示，与界面其他地方写时刻的方式一致。
final class TimeControl: ControlComponent {
    let view: UIView
    private let control = UIDatePicker()

    init(_ context: NshComponentContext) {
        var locale = Locale.Components(locale: .current)
        locale.hourCycle = .zeroToTwentyThree
        control.locale = Locale(components: locale)
        // 只取时分，用没有夏令时的时区，每一分钟都存在。
        control.timeZone = .gmt
        control.datePickerMode = .time
        control.preferredDatePickerStyle = .compact
        view = ControlBox(control) { context.setSize($0) }
        control.addAction(
            UIAction { [unowned control] _ in
                let seconds = Int(control.date.timeIntervalSinceReferenceDate)
                context.emit("change", ["minutes": (seconds % Self.day + Self.day) % Self.day / 60])
            },
            for: .valueChanged
        )
    }

    private static let day = 24 * 60 * 60

    func set(_ name: String, _ value: JSONValue) {
        switch name {
        case "minutes":
            let date = Date(timeIntervalSinceReferenceDate: (value.doubleValue ?? 0) * 60)
            // 值没变时不碰它：另一个滚轮可能还在转。
            if control.date != date { control.setDate(date, animated: view.window != nil) }
        case "tint": control.tintColor = UIColor(value)
        default: break
        }
    }
}
