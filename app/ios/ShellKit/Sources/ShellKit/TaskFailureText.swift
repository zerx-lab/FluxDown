import Foundation

/// 任务的失败信息 → 给人看的一句原因。归类规则与 `app/src/features/task/failure.ts` 的 `explainFailure`
/// 相同，改动需两边同步；共用用例在同目录的 `__tests__/failure-cases.json`。
///
/// 通知没有「复制诊断信息」，所以认不出的错误在两种版本里都只说原因不明，不显示主机的原文。
public enum TaskFailureText {
    /// - Parameter includesPlugins: 商店版不提插件，插件给出的说明也不显示。
    public static func reason(_ errorMessage: String, includesPlugins: Bool, texts: ShellTexts) -> String {
        let raw = errorMessage.trimmingCharacters(in: .whitespacesAndNewlines)
        let message = netTag.removingFirst(in: raw).trimmingCharacters(in: .whitespacesAndNewlines)
        if let key = known(message) { return texts(key) }
        if message.hasPrefix(pluginPrefix) {
            let line = firstLine(message.dropFirst(pluginPrefix.count))
            if let fetching = pluginFetch.lastGroup(in: line) {
                let (cause, status) = diagnose(fetching)
                if let cause { return texts(cause, ["status": status.map(String.init) ?? ""]) }
            }
            guard includesPlugins else { return texts(.appFailUnknown) }
            let words = pluginWrap.removingFirst(in: line).trimmingCharacters(in: .whitespacesAndNewlines).prefix(200)
            return words.isEmpty ? texts(.appFailUnknown) : String(words)
        }
        let (cause, status) = diagnose(raw)
        return texts(cause ?? .appFailUnknown, ["status": status.map(String.init) ?? ""])
    }

    // MARK: - 引擎的固定消息

    /// 镜像 `native/engine/src/{http_exchange,error,downloader}.rs` 与 `native/protocol/src/daemon.rs` 的常量。
    private static let fixed: [String: TextKey] = [
        "This link only accepts POST requests (HTTP 405); start the download from the browser": .taskErrorPostOnlyEndpoint,
        "This task was started by a browser POST request and cannot be resumed; start it again from the browser":
            .taskErrorPostOnlyResume,
        "This task was started from a browser-only link (blob:/data:) and cannot be resumed; start it again from the browser":
            .taskErrorBrowserOnlyResume,
        "The downloaded file was moved or deleted before archiving": .taskErrorBrowserHandoffSourceMissing,
        "the server did not return a complete HTML page; nothing was saved": .taskErrorHtmlChanged,
        "download address changed; the existing partial file was kept because the new source could not be verified":
            .taskErrorUnverifiedSource,
        "replacement URL did not return an HLS playlist or a recognizable file": .taskErrorHlsReplacementInvalid,
        "replacement HLS playlist exceeds 16 MiB": .taskErrorHlsReplacementTooLarge,
    ]
    private static let unexpectedHtmlPrefix = "server returned HTML page (Content-Type: "
    private static let pluginPrefix = "[插件]"
    /// 引擎在插件的说明前面加的插件标识与错误类型，见 `resolve.rs` 与 `plugin/runtime.rs`。
    private static let pluginWrap = Pattern(#"^(?:\S+@\S+: )?(?:(?:插件运行时错误|Error): )*"#)
    /// 插件替网页发的请求没有成功，冒号后面是主机写的原因（`plugin/bridge.rs`），不是插件作者的话。
    private static let pluginFetch = Pattern(#"fetch 失败: (.*)"#)

    private static func known(_ message: String) -> TextKey? {
        message.hasPrefix(unexpectedHtmlPrefix) ? .taskErrorUnexpectedHtml : fixed[message]
    }

    private static func firstLine(_ text: Substring) -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return String(trimmed.prefix { !$0.isNewline })
    }

    // MARK: - 归类

    /// 依次看主机附加的 `[net:…]` 标签、服务器答复的状态码，都没有才按关键词判断；判断不出时原因为 nil。
    private static func diagnose(_ message: String) -> (cause: TextKey?, status: Int?) {
        if message.hasPrefix(notRecorded) { return (.appFailUnrecorded, nil) }
        if let code = netTag.lastGroup(in: message) { return (netCauses[code] ?? .appFailNetwork, nil) }
        // 网址里的数字与单词不是错误的一部分。
        let text = links.removingAll(in: message)
        // 试过几种请求时，以最后一次的答复为准。
        if let status = httpStatus.lastGroup(in: text).flatMap({ Int($0) }) {
            return (text.contains("bot-challenge") ? .appFailChallenge : cause(ofHTTP: status), status)
        }
        if let status = ftpReply.lastGroup(in: text).flatMap({ Int($0) }), let cause = ftpCauses[status] {
            return (cause, status)
        }
        return (keywords.first { $0.pattern.matches(text) }?.cause, nil)
    }

    /// 成品已经落盘，只是没写进主机的数据库；后面跟着数据库的错误，里面的「timed out」不是网络问题。
    private static let notRecorded = "the finished download could not be recorded: "

    /// 取值见 `native/engine/src/net_failure.rs`，只增不改；没有列出的都是连不上。
    private static let netCauses: [String: TextKey] = [
        "dns": .appFailDns, "tls": .appFailTls, "reset": .appFailCut, "interrupted": .appFailCut,
        "timeout": .appFailStalled, "stalled": .appFailStalled,
    ]

    private static func cause(ofHTTP status: Int) -> TextKey {
        switch status {
        case 404, 410: .appFailGone
        case 429, 503: .appFailBusy
        // 407 来自代理，不是网站。
        case 407: .appFailNetwork
        case 408, 500...: .appFailServer
        default: .appFailRefused
        }
    }

    private static let ftpCauses: [Int: TextKey] = [421: .appFailBusy, 530: .appFailLogin, 550: .appFailGone]

    private static let netTag = Pattern(#"\s*\[net:([^\]]*)\]"#)
    private static let links = Pattern(#"\S*://\S*"#)
    private static let httpStatus = Pattern(
        #"(?:\b(?:HTTP|http)\b[^0-9:]{0,40}|\bGET=|(?:^|: )(?=[0-9]{3} [A-Z][a-z]))([45][0-9]{2})\b"#
    )
    private static let ftpReply = Pattern(#"(?i)invalid response: \[([0-9]{3})\]"#)

    /// 旧主机没有标签，本机读写与内容错误也没有，只能看措辞。
    private static let keywords: [(cause: TextKey, pattern: Pattern)] = [
        (
            .appFailSpace,
            Pattern(
                #"(?i)no space left|disk (?:is )?full|insufficient disk space|not enough space|quota exceeded|os error (?:28|112)\b|磁盘空间不足"#
            )
        ),
        // 「os error 5」在 Windows 上是拒绝访问，在其他系统上是读写出错；安卓写作「I/O error」。
        (
            .appFailPermission,
            Pattern(
                #"(?i)permission denied|operation not permitted|access is denied|read-only|os error (?:13|30)\b|(?<!(?:i/o|input/output) error \()os error 5\b"#
            )
        ),
        // 107 没有标签时是存储卡的文件系统断开，不是网络断开；启动 ffmpeg 失败的 2 是缺少程序，与保存位置无关。
        (.appFailStorage, Pattern(#"(?is)^(?!.*failed to run ).*\bos error (?:2|5|19|107)\b"#)),
        (.appFailChecksum, Pattern(#"(?i)checksum mismatch"#)),
        (.appFailTouched, Pattern(#"(?i)changed while the file was being hashed"#)),
        (.appFailChanged, Pattern(#"(?i)file changed on server|larger true size"#)),
        (.appFailNoSource, Pattern(#"(?i)no sources found|no peers"#)),
        (
            .appFailTls,
            Pattern(#"(?i)\btls\b|\bssl\b|peer certificate|certificate (?:has|verify)|handshake ?failure"#)
        ),
        (.appFailDns, Pattern(#"(?i)\bdns\b|failed to lookup|name resolution|resolve host"#)),
        (.appFailStalled, Pattern(#"(?i)\bstalled\b|timed? ?out|took too long"#)),
        (
            .appFailCut,
            Pattern(
                #"(?i)connection (?:was )?(?:reset|closed|aborted)|broken pipe|unexpected (?:eof|end of file)|incomplete ?message|\btruncated\b"#
            )
        ),
        (
            .appFailNetwork,
            Pattern(#"(?i)\bconnect|\bnetwork\b|unreachable|could be reached|error sending request"#)
        ),
    ]
}

/// 与 JavaScript 含义相同的正则：`\b` 只认 ASCII 字母、数字与下划线，否则「DNS解析失败」里的 DNS 不算一个词。
private struct Pattern: Sendable {
    private static let wordBoundary = "(?:(?<![A-Za-z0-9_])(?=[A-Za-z0-9_])|(?<=[A-Za-z0-9_])(?![A-Za-z0-9_]))"
    private let expression: NSRegularExpression

    init(_ pattern: String) {
        let pattern = pattern.replacingOccurrences(of: #"\b"#, with: Self.wordBoundary)
        do {
            expression = try NSRegularExpression(pattern: pattern)
        } catch {
            // 只用于本文件里写死的规则，单测会逐条用到。
            preconditionFailure("invalid pattern: \(error)")
        }
    }

    func matches(_ text: String) -> Bool {
        expression.firstMatch(in: text, range: Self.whole(text)) != nil
    }

    /// 最后一处匹配的第一个分组。
    func lastGroup(in text: String) -> String? {
        guard let match = expression.matches(in: text, range: Self.whole(text)).last else { return nil }
        return Range(match.range(at: 1), in: text).map { String(text[$0]) }
    }

    func removingFirst(in text: String) -> String {
        guard let match = expression.firstMatch(in: text, range: Self.whole(text)),
            let range = Range(match.range, in: text)
        else { return text }
        return text.replacingCharacters(in: range, with: "")
    }

    func removingAll(in text: String) -> String {
        expression.stringByReplacingMatches(in: text, range: Self.whole(text), withTemplate: "")
    }

    private static func whole(_ text: String) -> NSRange { NSRange(text.startIndex..., in: text) }
}
