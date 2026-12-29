package com.fluxdown.core.diag

/**
 * 外壳自己的日志在导出时逐行脱敏。引擎日志由主机按 `native/logfile/src/sanitize.rs` 处理；
 * 这里与 Android 上引擎的落盘规则一致，网址整个去掉，不只去掉查询。
 */
object LogRedactor {
    private val RULES: List<Pair<Regex, String>> = listOf(
        Regex("""(?i)ed2k://\|file\|[^|\r\n]*\|[0-9]+\|[0-9a-f]{32}[^\s<>"\\]*""") to "[URL_REDACTED]",
        Regex("""(?i)(?:(?:https?|ftps?|wss?|ed2k)://|magnet:\?)[^\s<>"\\]+""") to "[URL_REDACTED]",
        Regex("""(?i)((?:set-)?cookie\b[^:=\r\n]*[:=]\s*)[^\r\n]+""") to "$1[REDACTED]",
        Regex("""(?i)(authorization\b[^:=\r\n]*[:=]\s*)[^\r\n]+""") to "$1[REDACTED]",
        Regex("""(?i)(\bbearer\s+)[^\s"']+""") to "$1[REDACTED]",
        Regex(
            """(?i)([\w.-]*(?:token|secret|password|passwd|credential|access_?key|api_?key|proxy_?username)[\w.-]*["']?\s*[:=]\s*)""" +
                """(?:"[^"]*"|'[^']*'|[^\s,;&}\])]+)""",
        ) to "$1[REDACTED]",
    )

    fun redact(line: String): String = RULES.fold(line) { text, (pattern, replacement) -> pattern.replace(text, replacement) }
}
