/// 界面送来的颜色：CSS 十六进制 `#rgb`、`#rgba`、`#rrggbb`、`#rrggbbaa`。
public struct CSSColor: Equatable, Sendable {
    public var red, green, blue, alpha: UInt8

    public init?(_ text: String) {
        guard text.utf8.first == UInt8(ascii: "#") else { return nil }
        var digits: [UInt8] = []
        for scalar in text.unicodeScalars.dropFirst() {
            guard scalar.isASCII, let digit = Character(scalar).hexDigitValue else { return nil }
            digits.append(UInt8(digit))
        }
        let bytes: [UInt8]
        switch digits.count {
        case 3, 4: bytes = digits.map { $0 * 17 }
        case 6, 8: bytes = stride(from: 0, to: digits.count, by: 2).map { digits[$0] * 16 + digits[$0 + 1] }
        default: return nil
        }
        (red, green, blue) = (bytes[0], bytes[1], bytes[2])
        alpha = bytes.count == 4 ? bytes[3] : 255
    }
}
