import Foundation

/// 远端主机的日志导出地址 `GET <host>/api/web/logs/export`。
///
/// `agent.diagnostics.exportLogs` 会写主机上的任意路径，服务器模式的网关拒绝它，远端只能走 HTTP。
public enum LogExportEndpoint {
    static let path = "/api/web/logs/export"

    /// 已保存的主机地址（`host[:port]`、`http(s)://…`、`ws(s)://…[/base][/rpc]`）→ 导出地址；
    /// 保留反向代理子路径，丢弃 `/rpc`、查询串与片段。
    public static func url(for endpoint: String) -> URL? {
        var text = endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
        if !text.contains("://") { text = "http://" + text }
        guard var parts = URLComponents(string: text), parts.host?.isEmpty == false else { return nil }
        switch parts.scheme?.lowercased() {
        case "ws", "http": parts.scheme = "http"
        case "wss", "https": parts.scheme = "https"
        default: return nil
        }
        var base = parts.path
        while base.hasSuffix("/") { base.removeLast() }
        if base.hasSuffix("/rpc") { base.removeLast(4) }
        parts.path = base + path
        parts.query = nil
        parts.fragment = nil
        return parts.url
    }

    /// 请求带着访问密钥，只跟随同一主机名内的跳转，且不能从加密退到明文。
    public static func allowsRedirect(from old: URL, to new: URL) -> Bool {
        guard let host = old.host(), let target = new.host(), host.lowercased() == target.lowercased() else { return false }
        return switch (old.scheme?.lowercased(), new.scheme?.lowercased()) {
        case (_, "https"): true
        case ("http", "http"): old.port ?? 80 == new.port ?? 80
        default: false
        }
    }
}
