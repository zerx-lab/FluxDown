/// 组件 `fluxdown.paste` 的外观（CONTRACT §3.6）。没给或不合格的属性为 nil，由系统决定。
public struct PasteButtonStyle: Equatable, Sendable {
    public enum Display: String, Sendable {
        /// 图标加文字。
        case full
        case icon
    }

    public private(set) var background: CSSColor?
    public private(set) var foreground: CSSColor?
    public private(set) var radius: Double?
    public private(set) var display = Display.full

    public init() {}

    /// NSH 一次只送一个属性，次序不定；属性被去掉时值为 `.null`。不认识的属性忽略。
    public mutating func set(_ name: String, _ value: JSONValue) {
        switch name {
        case "background": background = value.stringValue.flatMap(CSSColor.init)
        case "foreground": foreground = value.stringValue.flatMap(CSSColor.init)
        case "radius": radius = value.doubleValue.flatMap { $0 >= 0 ? $0 : nil }
        case "display": display = value.stringValue.flatMap(Display.init) ?? .full
        default: break
        }
    }
}

/// 粘贴进来的一项：同一内容可能既有文字也有链接。
public struct PastedItem: Equatable, Sendable {
    public var text: String?
    public var link: String?

    public init(text: String?, link: String?) {
        self.text = text
        self.link = link
    }

    /// 按次序每项一行，文字优先，没有文字才用链接；都没有 → nil。
    public static func joined(_ items: [PastedItem]) -> String? {
        let lines = items.compactMap { item in [item.text, item.link].lazy.compactMap(\.self).first { !isBlank($0) } }
        return lines.isEmpty ? nil : lines.joined(separator: "\n")
    }

    private static func isBlank(_ text: String) -> Bool { text.allSatisfy(\.isWhitespace) }
}
