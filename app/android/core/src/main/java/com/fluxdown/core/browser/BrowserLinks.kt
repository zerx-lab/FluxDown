package com.fluxdown.core.browser

import com.fluxdown.core.capture.ExternalIntake

/** 网页要打开的地址由谁处理。 */
enum class LinkKind {
    /** 网页自己加载；`blob:`、`data:` 等也由 WebView 按同源规则处理。 */
    Page,

    /** 交给新建下载。 */
    Download,

    /** 其他应用的地址，先问用户。 */
    External,

    /** 指向本机内容或浏览器内部，不处理。 */
    Blocked,
}

/** 引擎取不到的下载。 */
enum class DownloadRefusal {
    /** 网页在内存里生成的内容，离开这个页面就不存在。 */
    InMemory,

    /** 只能用提交表单的方式取得，重新请求拿不到同一个文件。 */
    PostOnly,
}

object BrowserLinks {
    private val PAGE = setOf("http", "https", "about", "javascript", "blob", "data")
    private val DOWNLOAD = setOf("magnet", "ed2k", "ftp", "fluxdown")
    private val LOCAL = setOf("file", "content", "android.resource", "filesystem", "view-source", "devtools", "chrome")
    private val SAVEABLE = setOf("http", "https", "ftp", "magnet", "ed2k")

    fun kindOf(url: String): LinkKind = when (val scheme = schemeOf(url)) {
        null -> LinkKind.Blocked
        in PAGE -> LinkKind.Page
        in DOWNLOAD -> LinkKind.Download
        in LOCAL -> LinkKind.Blocked
        else -> if (scheme.startsWith("chrome-")) LinkKind.Blocked else LinkKind.External
    }

    /** 地址栏与新标签页只能打开网页；其他协议走各自的处理。 */
    fun isWebPage(url: String): Boolean = isBounded(url) && isHttp(url)

    fun isHttp(url: String): Boolean = schemeOf(url).let { it == "http" || it == "https" }

    /** 网页给出的地址能否交给下载；不能时（图片内容、脚本等）为 null。 */
    fun saveable(url: String?): String? = url?.takeIf { isBounded(it) && schemeOf(it) in SAVEABLE }

    fun refusal(url: String, method: String?): DownloadRefusal? = when {
        schemeOf(url) !in SAVEABLE -> DownloadRefusal.InMemory
        method != null && !method.equals("GET", ignoreCase = true) -> DownloadRefusal.PostOnly
        else -> null
    }

    /** `scheme://host[:port]`；不是 http(s) 时为 null。 */
    fun originOf(url: String): String? {
        if (!isHttp(url)) return null
        val start = url.indexOf("://") + 3
        if (start < 3) return null
        val end = url.indexOfAny(charArrayOf('/', '?', '#', '\\'), start).takeIf { it >= 0 } ?: url.length
        val authority = url.substring(start, end).substringAfterLast('@')
        return if (authority.isEmpty()) null else "${schemeOf(url)}://${authority.lowercase()}"
    }

    fun isBlob(url: String): Boolean = schemeOf(url) == "blob"

    /** 生成 `blob:` 地址的网页的来源；沙盒里的网页没有来源，是 `null` 这个词。 */
    fun blobOriginOf(url: String): String? {
        if (!isBlob(url)) return null
        val inner = url.substringAfter(':')
        return if (inner.startsWith("null/")) "null" else originOf(inner)
    }

    /** 小写主机名，不含端口与 IPv6 的方括号；不是 http(s) 时为 null。 */
    fun hostOf(url: String): String? {
        val authority = originOf(url)?.substringAfter("://") ?: return null
        val host = if (authority.startsWith("[")) authority.substring(1).substringBefore(']') else authority.substringBefore(':')
        return host.ifEmpty { null }
    }

    private fun isBounded(url: String): Boolean =
        url.length <= ExternalIntake.MAX_URL_LEN && url.none { it.isISOControl() }

    private fun schemeOf(url: String): String? {
        val end = url.indexOf(':')
        if (end <= 0 || !url[0].isAsciiLetter()) return null
        for (index in 1 until end) {
            val char = url[index]
            if (!char.isAsciiLetter() && char !in '0'..'9' && char != '+' && char != '-' && char != '.') return null
        }
        return url.substring(0, end).lowercase()
    }

    private fun Char.isAsciiLetter() = this in 'a'..'z' || this in 'A'..'Z'
}
