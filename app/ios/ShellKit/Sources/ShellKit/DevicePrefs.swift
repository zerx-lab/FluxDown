import Foundation

/// 本设备偏好的键、默认值与外壳要读的几项（CONTRACT §3.4）。
///
/// 落盘在 `UserDefaults.standard`，键名与旧版相同；TSX 看到的是全量快照。
public struct DevicePrefs: Equatable, Sendable {
    public private(set) var values: [String: JSONValue]

    /// 桥接只读写这些前缀：`hosts.*` 等外壳自有数据与系统写入的键不给 TSX，也不许它改。
    static let prefixes = ["appearance.", "ui.", "mobile."]

    public static let localeKey = "mobile.locale"

    /// - Parameter stored: `UserDefaults` 里属于本应用的全部键值。
    public init(stored: [String: Any]) {
        values = [:]
        for (key, any) in stored where Self.isExposed(key) {
            values[key] = Self.exposed(any)
        }
    }

    public static func isExposed(_ key: String) -> Bool { prefixes.contains(where: key.hasPrefix) }

    /// 旧版的数组值（`ui.downloads.collapsed_groups`）按 `ui.*` 的约定转成 JSON 文本；其它类型不外传。
    private static func exposed(_ any: Any) -> JSONValue? {
        guard let value = JSONValue(any) else { return nil }
        switch value {
        case .null: return nil
        case .array, .object: return (try? value.jsonText()).map(JSONValue.string)
        default: return value
        }
    }

    /// 校验 `prefs.set` 的参数。整批先校验再写，一项不合格就都不写。
    public static func validate(_ changes: [String: JSONValue]) throws(BridgeFailure) {
        for (key, value) in changes {
            guard isExposed(key) else { throw .invalid("preference key is not writable: \(key)") }
            switch value {
            case .array, .object: throw .invalid("preference \(key) must be a string, number, boolean or null")
            default: break
            }
        }
    }

    public var json: JSONValue { .object(values) }

    // MARK: - 外壳读取的偏好

    /// 离开应用时继续下载。
    public var continuesInBackground: Bool { bool("mobile.bg_continue", default: true) }
    public var notifiesFailure: Bool { bool("mobile.notify_on_fail", default: true) }
    /// 完成通知附「打开」「分享」。
    public var showsNotificationActions: Bool { bool("mobile.notify_actions", default: true) }
    /// 应用内选定的语言；nil = 跟随系统。
    public var locale: String? { string(Self.localeKey) }
    public var themeMode: ThemeMode { string("appearance.theme_mode").flatMap(ThemeMode.init) ?? .system }

    public var format: ShellFormat {
        ShellFormat(
            sizeUnits: string("appearance.file_size_units").flatMap(ShellFormat.SizeUnits.init) ?? .legacy,
            speedUnit: string("mobile.speed_unit").flatMap(ShellFormat.SpeedUnit.init) ?? .bytes
        )
    }

    public enum ThemeMode: String, Sendable { case system, light, dark }

    private func bool(_ key: String, default fallback: Bool) -> Bool { values[key]?.boolValue ?? fallback }

    private func string(_ key: String) -> String? {
        values[key]?.stringValue.flatMap { $0.isEmpty ? nil : $0 }
    }
}
