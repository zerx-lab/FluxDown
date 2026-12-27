import ShellKit

/// 本设备偏好与应用内语言（CONTRACT §3.4）。`prefs.changed` 由 `Shell` 统一发出。
final class PrefsDomain: ShellDomain {
    private let shell: Shell

    init(_ shell: Shell) { self.shell = shell }

    func register(_ calls: CallTable) {
        let prefs = shell.prefs

        calls.on(.prefsSet) { request in
            try prefs.set(request.arguments.object("values"))
            return .null
        }
        calls.on(.localeSet) { request in
            try prefs.set([DevicePrefs.localeKey: JSONValue(optional: request.arguments.optionalString("tag"))])
            return .null
        }
    }
}
