package com.fluxdown.core.browser

/**
 * 插件脚本 `matches` / `excludeMatches` 里的一条，语义与 `app/scripts/sniffer/match-pattern.ts` 一致。脚本的运行时
 * 自己也判断，但插件源码能跳出包装函数，不能靠它：注入范围交给 WebView 按 [originRules] 限制，脚本的调用由外壳
 * 再核对一次。
 */
class MatchPattern private constructor(
    /** `*`（http 与 https）、`http`、`https`、`file`、`ftp` 或 `<all_urls>`。 */
    private val scheme: String,
    /** 小写，不含 `*.`、末尾的点和 IPv6 的方括号；null 是任意主机。 */
    private val host: String?,
    private val subdomains: Boolean,
    /** null 是任意端口。 */
    private val port: Int?,
    private val path: String,
) {
    /** 对一个网站的所有地址都成立。 */
    val coversEveryPath: Boolean get() = path == "/*"

    fun matches(url: String): Boolean = matchesOrigin(url) && glob(path, pathOf(url))

    /** 只比协议、主机与端口。 */
    fun matchesOrigin(url: String): Boolean {
        val origin = BrowserLinks.originOf(url) ?: return false
        val actualScheme = origin.substringBefore(':')
        if (scheme != ALL_URLS && scheme != "*" && scheme != actualScheme) return false
        if (host != null) {
            val actual = BrowserLinks.hostOf(url)?.removeSuffix(".") ?: return false
            if (actual != host && !(subdomains && actual.endsWith(".$host"))) return false
        }
        if (port == null) return true
        val authority = origin.substringAfter("://")
        val written = if (authority.startsWith("[")) authority.substringAfter(']') else authority.dropWhile { it != ':' }
        return port == (written.removePrefix(":").ifEmpty { if (actualScheme == "http") "80" else "443" }.toIntOrNull())
    }

    /** WebView 的来源规则；写不成的为空，不放宽。没写端口的规则在 WebView 里只匹配默认端口。 */
    private fun rules(): List<String> {
        if (scheme == ALL_URLS) return listOf(ANY_ORIGIN)
        if (scheme == "file" || scheme == "ftp") return emptyList()
        val name = host ?: return listOf(ANY_ORIGIN)
        val numeric = name.substringAfterLast('.').all(Char::isDigit)
        val written = when {
            ':' in name -> "[$name]".takeIf(IPV6::matches)
            numeric -> name.takeIf(::isIpv4)
            else -> name.takeIf(DOMAIN::matches)
        } ?: return emptyList()
        val suffix = if (port == null) "" else ":$port"
        val hosts = if (subdomains && !numeric && ':' !in name) listOf(written, "*.$written") else listOf(written)
        val schemes = if (scheme == "*") listOf("http", "https") else listOf(scheme)
        return schemes.flatMap { each -> hosts.map { "$each://$it$suffix" } }
    }

    companion object {
        const val ANY_ORIGIN = "*"
        private const val ALL_URLS = "<all_urls>"
        private val PATTERN =
            Regex("""(\*|https?|file|ftp)://(\*|(?:\*\.)?[^/*:\[\]]+|\[[0-9a-fA-F:.]+])?(?::(\*|\d{1,5}))?(/.*)""")
        private val DOMAIN = Regex("[a-z0-9_-]+(\\.[a-z0-9_-]+)*")
        private val IPV6 = Regex("\\[[0-9a-f]{0,4}(:[0-9a-f]{0,4}){2,7}]")

        fun parse(pattern: String): MatchPattern? {
            if (pattern == ALL_URLS) return MatchPattern(ALL_URLS, null, false, null, "/*")
            val (scheme, authority, port, path) = PATTERN.matchEntire(pattern)?.destructured ?: return null
            // 只有 file 可以不写主机。
            if (authority.isEmpty() && scheme != "file") return null
            val subdomains = authority.startsWith("*.")
            val host = authority.removePrefix("*.").removeSurrounding("[", "]").removeSuffix(".").lowercase()
            val number = when (port) {
                "", "*" -> null
                else -> port.toInt().takeIf { it in 1..65_535 } ?: return null
            }
            return MatchPattern(scheme, host.takeUnless { it == "*" || it.isEmpty() }, subdomains, number, path)
        }

        /** [patterns] 合起来的注入范围；有一条不限网站就只是 `*`。 */
        fun originRules(patterns: List<String>): Set<String> = merge(patterns.map { parse(it)?.rules().orEmpty() })

        fun merge(rules: List<Collection<String>>): Set<String> {
            val all = rules.flatMapTo(LinkedHashSet()) { it }
            return if (ANY_ORIGIN in all) setOf(ANY_ORIGIN) else all
        }

        private fun isIpv4(host: String): Boolean = host.split('.').let { parts ->
            parts.size == 4 && parts.all { it.length in 1..3 && it.all(Char::isDigit) && it.toInt() <= 255 }
        }

        private fun pathOf(url: String): String {
            val start = url.indexOf("://") + 3
            val end = url.indexOfAny(charArrayOf('/', '?', '#', '\\'), start).takeIf { it >= 0 } ?: url.length
            val rest = url.substring(end).substringBefore('#').removeSuffix("?")
            return if (rest.startsWith("/")) rest else "/$rest"
        }

        /** `*` 匹配任意一段；不用正则，再多的 `*` 也不会回溯爆炸。 */
        private fun glob(pattern: String, text: String): Boolean {
            val parts = pattern.split('*')
            if (parts.size == 1) return pattern == text
            val first = parts.first()
            val last = parts.last()
            if (text.length < first.length + last.length || !text.startsWith(first) || !text.endsWith(last)) return false
            var at = first.length
            val end = text.length - last.length
            for (part in parts.subList(1, parts.size - 1)) {
                val found = text.indexOf(part, at)
                if (found < 0 || found + part.length > end) return false
                at = found + part.length
            }
            return true
        }
    }
}
