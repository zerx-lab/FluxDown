import Foundation

/// `system.openUrl` 可以交给系统打开的地址。
public enum ExternalLink {
    /// 只收网页与邮件地址：其他协议可能启动任意应用，或绕回本应用。不合格 → nil。
    public static func url(_ text: String) -> URL? {
        guard let url = URL(string: text.trimmingCharacters(in: .whitespacesAndNewlines)) else { return nil }
        return switch url.scheme?.lowercased() {
        case "http", "https": url.host()?.isEmpty == false ? url : nil
        case "mailto": url
        default: nil
        }
    }
}
