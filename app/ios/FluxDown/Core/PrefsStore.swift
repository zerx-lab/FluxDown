import Foundation
import ShellKit

/// 本设备偏好，落盘在 `UserDefaults`，键名与旧版相同。
final class PrefsStore {
    private let defaults: UserDefaults
    private(set) var current: DevicePrefs
    let changed = Channel<DevicePrefs>()

    init(defaults: UserDefaults) {
        self.defaults = defaults
        current = DevicePrefs(stored: defaults.dictionaryRepresentation())
    }

    /// 整批写入；`null` 删除该键。有一项不合格就都不写。
    func set(_ changes: [String: JSONValue]) throws(BridgeFailure) {
        try DevicePrefs.validate(changes)
        for (key, value) in changes {
            if value.isNull { defaults.removeObject(forKey: key) } else { defaults.set(value.foundation, forKey: key) }
        }
        let next = DevicePrefs(stored: defaults.dictionaryRepresentation())
        guard next != current else { return }
        current = next
        changed.send(next)
    }
}
