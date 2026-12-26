import Foundation

/// 交给界面确认的种子文件：内容留在外壳，TSX 只拿到令牌。
public struct TorrentToken: Equatable, Sendable {
    public var token: String
    public var name: String
    public var size: Int64

    public init(token: String, name: String, size: Int64) {
        self.token = token
        self.name = name
        self.size = size
    }

    public var json: JSONValue { ["token": .string(token), "name": .string(name), "size": .int(size)] }
}

/// 一条链接与来源给它的文件名。
public struct CaptureLink: Equatable, Sendable {
    public var url: String
    public var fileName: String?

    public init(_ url: String, fileName: String? = nil) {
        self.url = url
        self.fileName = fileName
    }

    /// iOS 的来源都不给大小。
    var json: JSONValue { ["url": .string(url), "fileName": JSONValue(optional: fileName), "size": nil] }
}

/// 应用外来的一次下载请求（CONTRACT §3.7）。
///
/// iOS 的来源只有两种：打开链接（`fluxdown://download?…`，以及应用登记的其他链接协议）与打开文件。
public struct CaptureRequest: Equatable, Sendable {
    public enum SaveDirState: String, Sendable { case none, ready, confirm, unwritable }

    /// 命中扩展名规则却没有自动下发的原因；原始值就是词条键（协议 `PendingCaptureDto.routingError`）。
    public enum RoutingError: String, Sendable {
        /// 请求带有不能发给其他设备的设置（Cookie、请求头等）。
        case contextRequired = "captureRoutingContextRequired"
        /// 命中的设备现在不可用。
        case targetUnavailable = "captureRoutingTargetUnavailable"
        /// 已尝试下发，并且确定没有送达。
        case dispatchFailed = "captureRoutingDispatchFailed"
    }

    public internal(set) var id: String
    public internal(set) var links: [CaptureLink] = []
    /// 认不出或这个版本不支持的原文，由界面说明并让用户修改；有它就没有 `links`。
    public internal(set) var text: String?
    public var saveDir: String?
    public var saveDirState = SaveDirState.none
    public internal(set) var referer: String?
    public internal(set) var cookies: String?
    public internal(set) var headers: [String: String] = [:]
    public internal(set) var torrents: [TorrentToken] = []
    /// 扩展名规则命中的设备（`link:<指纹>` / `cloud:<deviceId>`），界面据此预选「下载到」。
    public var suggestedTarget: String?
    public var routingError: RoutingError?
    /// 没能自动处理、退回确认的原因。
    public var failure: BridgeFailure?

    /// 协议的 `autoStart`：false = 来源要求先确认。
    var autoStart: Bool?
    /// 有重复、未知或无法归属到某条链接的字段：一律交给用户确认，不自动处理。
    var isAmbiguous = false

    private init(id: String) { self.id = id }

    public init(id: String = UUID().uuidString, torrents: [TorrentToken]) {
        self.id = id
        self.torrents = torrents
    }

    // MARK: - 解析

    /// 没有任何内容、只是把应用带到前台时返回 nil。
    ///
    /// - Parameter extraPrefixes: HTTP(S) 与 FTP 之外，这个版本还能下载的链接前缀，小写。
    ///   不在其中的协议不论直接打开还是夹在 `fluxdown://` 里，都原样放进 `text`。
    public static func parse(_ url: URL, extraPrefixes: [String], id: String = UUID().uuidString) -> CaptureRequest? {
        let syntax = DownloadLink(extraPrefixes: extraPrefixes)
        var request = CaptureRequest(id: id)
        if url.scheme?.lowercased() == "fluxdown" {
            guard request.parseEnvelope(url, syntax) else { return nil }
        } else {
            request.setLink(syntax.restored(url.absoluteString), fileName: nil, syntax)
        }
        if request.links.count > 1 {
            // 一份登录信息说不清属于哪条链接。
            if request.hasRequestContext { request.isAmbiguous = true }
        } else if request.hasRequestContext, request.links.first.flatMap({ DownloadLink.http($0.url) }) == nil {
            request.isAmbiguous = true
        }
        if request.links.contains(where: { $0.url.utf16.count > DownloadLink.maxLength }) { request.isAmbiguous = true }
        return request
    }

    /// 只有要用户修改的原文：与主机配置无关，不必等主机连上。
    public var isTextOnly: Bool { text != nil && links.isEmpty && torrents.isEmpty }

    var hasRequestContext: Bool { cookies != nil || referer != nil || !headers.isEmpty }

    private mutating func parseEnvelope(_ url: URL, _ syntax: DownloadLink) -> Bool {
        guard var components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return false }
        // 表单编码用 `+` 表示空格；字面加号写作 `%2B`。
        components.percentEncodedQuery = components.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%20")
        let query = components.queryItems ?? []
        guard let link = query.first(where: { $0.name == "url" })?.value, !LinkScanner.visible(link).isEmpty else { return false }

        if components.host?.lowercased() != "download" || components.user != nil || components.password != nil
            || components.port != nil || !["", "/"].contains(components.path) || components.fragment != nil
        {
            isAmbiguous = true
        }
        var fileName: String?
        var seen = Set<String>()
        for item in query {
            if !seen.insert(item.name == "dir" ? "saveDir" : item.name).inserted { isAmbiguous = true }
            if item.name == "filename" {
                fileName = item.value.flatMap { $0.isEmpty ? nil : $0 }
            } else {
                applyField(item.name, item.value ?? "")
            }
        }
        // 指定的目录就是最终目录，不能由引擎再按文件名追加子目录。
        if saveDir != nil, let name = fileName { fileName = name.split(whereSeparator: { "/\\".contains($0) }).last.map(String.init) }

        guard link.contains(where: \.isNewline) else {
            setLink(link, fileName: fileName, syntax)
            return true
        }
        // `url` 可以是换行分隔的完整 HTTP 链接，重复的只留一条；有一条不合格就整段交给用户，避免悄悄漏掉几条。
        var known = Set<String>()
        let lines = LinkScanner.visible(link).split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && known.insert($0).inserted }
        if !lines.isEmpty, lines.allSatisfy({ syntax.whole($0) != nil && DownloadLink.http($0) != nil }) {
            links = lines.map { CaptureLink($0, fileName: lines.count == 1 ? fileName : nil) }
            // 一个文件名说不清属于哪条链接。
            if lines.count > 1, fileName != nil { isAmbiguous = true }
        } else {
            text = link
            isAmbiguous = true
        }
        return true
    }

    private mutating func setLink(_ link: String, fileName: String?, _ syntax: DownloadLink) {
        if let whole = syntax.whole(link) {
            links = [CaptureLink(whole, fileName: fileName)]
        } else {
            text = link
            isAmbiguous = true
        }
    }

    private mutating func applyField(_ name: String, _ value: String) {
        let filled = value.isEmpty ? nil : value
        switch name {
        case "url": break
        case "dir", "saveDir": saveDir = filled
        case "cookies":
            cookies = filled
            if !Self.isHeaderValue(value) { isAmbiguous = true }
        case "referrer":
            referer = filled
            if !Self.isHeaderValue(value) { isAmbiguous = true }
        case "autoStart":
            if value == "0" || value == "1" { autoStart = value == "1" } else { isAmbiguous = true }
        case "headers":
            guard filled != nil else { return }
            if let decoded = try? JSONDecoder().decode([String: String].self, from: Data(value.utf8)),
               Set(decoded.keys.map { $0.lowercased() }).count == decoded.count,
               decoded.allSatisfy({ !$0.key.isEmpty && Self.isHeaderValue($0.key) && Self.isHeaderValue($0.value) })
            {
                headers = decoded
            } else {
                isAmbiguous = true
            }
        default: isAmbiguous = true
        }
    }

    /// 控制字符会改变请求头结构；制表符除外。
    private static func isHeaderValue(_ value: String) -> Bool {
        value.unicodeScalars.allSatisfy { $0 == "\t" || $0.properties.generalCategory != .control }
    }

    // MARK: - 合并

    var isMergeable: Bool { !links.isEmpty && torrents.isEmpty && failure == nil }

    /// 能否与 `next` 共用一张新建下载：链接不同，其余上下文（Cookie、请求头、目录、目标设备等）完全一致。
    func canMerge(_ next: CaptureRequest) -> Bool {
        guard isMergeable, next.isMergeable else { return false }
        var expected = next
        expected.id = id
        expected.links = links
        guard expected == self else { return false }
        let known = Set(links.map(\.url))
        return !next.links.contains { known.contains($0.url) }
    }

    mutating func merge(_ next: CaptureRequest) { links += next.links }

    // MARK: - 事件

    public var json: JSONValue {
        let userAgent = headers.first { $0.key.caseInsensitiveCompare("User-Agent") == .orderedSame }
        var others = headers
        if let userAgent { others[userAgent.key] = nil }
        return [
            "id": .string(id),
            "source": "url",
            "links": .array(links.map(\.json)),
            "text": JSONValue(optional: text),
            "saveDir": JSONValue(optional: saveDir),
            "saveDirState": .string(saveDirState.rawValue),
            "userAgent": JSONValue(optional: userAgent?.value),
            "referer": JSONValue(optional: referer),
            "cookies": JSONValue(optional: cookies),
            "headers": .object(others.mapValues(JSONValue.string)),
            "hlsHint": false,
            "torrentTokens": .array(torrents.map(\.json)),
            "suggestedTarget": JSONValue(optional: suggestedTarget),
            "routingError": JSONValue(optional: routingError?.rawValue),
            "failure": failure.map(\.json) ?? .null,
        ]
    }
}

/// 免打扰处理的结果（事件 `capture.settled`），供可见界面提示。
public struct CaptureSettlement: Equatable, Sendable {
    public enum Result: String, Sendable {
        case created, sent
        /// 无法确认是否送达：只提示，不再发 `capture`，避免用户重复下发。
        case uncertain
    }

    public var result: Result
    public var hostId: String
    public var taskId: String?
    public var target: String?

    public init(_ result: Result, hostId: String, taskId: String? = nil, target: String? = nil) {
        self.result = result
        self.hostId = hostId
        self.taskId = taskId
        self.target = target
    }

    public var json: JSONValue {
        [
            "result": .string(result.rawValue),
            "hostId": .string(hostId),
            "taskId": JSONValue(optional: taskId),
            "target": JSONValue(optional: target),
        ]
    }
}

/// 链接的最小识别：外壳只判断能不能自动处理，名称、大小与类型由 TSX 与引擎得出。
struct DownloadLink {
    /// 更长的链接不自动下载，与 Android 外壳一致；按 UTF-16 计。
    static let maxLength = 8192

    let extraPrefixes: [String]

    /// 整段文本恰好是一条完整链接时返回它，不含零宽字符；粘着别的文字、命令或别的链接时返回 nil。
    func whole(_ text: String) -> String? {
        let link = LinkScanner.visible(text)
        guard links(in: link) == [link] else { return nil }
        // 以竖线分隔字段的链接缺了结尾，多半是复制时截断了。
        let lower = link.lowercased()
        if let prefix = extraPrefixes.first(where: lower.hasPrefix), prefix.hasSuffix("://"),
           !lower.hasPrefix(prefix + "|file|") || !lower.hasSuffix("|/") { return nil }
        return link
    }

    /// 文字里的全部链接，按出现次序。
    func links(in text: String) -> [String] { LinkScanner(text, extraPrefixes: extraPrefixes).links() }

    /// 以竖线分隔字段的链接，经过系统的 `URL` 后竖线变成 `%7C`，引擎认不出；还原它。
    func restored(_ text: String) -> String {
        let lower = text.lowercased()
        guard extraPrefixes.contains(where: { lower.hasPrefix($0 + "%7c") }) else { return text }
        return text.replacingOccurrences(of: "%7C", with: "|", options: .caseInsensitive)
    }

    /// 语法完整的 HTTP(S) 链接。
    static func http(_ text: String) -> URLComponents? {
        guard !text.contains(where: { $0.isWhitespace || $0 == "\\" }),
              text.unicodeScalars.allSatisfy({ $0.properties.generalCategory != .control }),
              let parts = URLComponents(string: text), ["http", "https"].contains(parts.scheme?.lowercased()),
              parts.host?.isEmpty == false else { return nil }
        return parts
    }
}
