import Foundation

/// 可以直接附在反馈里的诊断文本。
public enum DiagnosticReport {
    /// 每项一行 `键: 值`，后接外壳日志。每一行都脱敏，值里的换行变成空格。
    public static func text(facts: [(key: String, value: String)], log: [String]) -> String {
        let lines = facts.map { "\($0.key): \($0.value)" } + ["", "== shell log =="] + (log.isEmpty ? ["(empty)"] : log)
        return lines.map { redact($0.split(whereSeparator: \.isNewline).joined(separator: " ")) }.joined(separator: "\n") + "\n"
    }

    /// 与 Android 外壳的 `LogRedactor` 规则相同：网址整个去掉，不只去掉查询。
    static func redact(_ line: String) -> String {
        rules.reduce(line) { text, rule in
            text.replacingOccurrences(of: rule.pattern, with: rule.replacement, options: .regularExpression)
        }
    }

    private static let rules: [(pattern: String, replacement: String)] = [
        // 文件名里可以有空格，先于普通网址处理。
        (#"(?i)ed2k://\|file\|[^|\r\n]*\|[0-9]+\|[0-9a-f]{32}[^\s<>"\\]*"#, "[URL_REDACTED]"),
        (#"(?i)(?:\b[a-z][a-z0-9+.-]*://|magnet:\?)[^\s<>"\\]+"#, "[URL_REDACTED]"),
        (#"(?i)((?:set-)?cookie\b[^:=\r\n]*[:=]\s*)[^\r\n]+"#, "$1[REDACTED]"),
        (#"(?i)(authorization\b[^:=\r\n]*[:=]\s*)[^\r\n]+"#, "$1[REDACTED]"),
        (#"(?i)(\bbearer\s+)[^\s"']+"#, "$1[REDACTED]"),
        (
            #"(?i)([\w.-]*(?:token|secret|password|passwd|credential|access_?key|api_?key|proxy_?username)[\w.-]*["']?\s*[:=]\s*)"#
                + #"(?:"[^"]*"|'[^']*'|[^\s,;&}\])]+)"#,
            "$1[REDACTED]"
        ),
    ]
}
