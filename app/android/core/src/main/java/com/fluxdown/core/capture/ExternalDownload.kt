package com.fluxdown.core.capture

import com.fluxdown.core.format.UrlText
import com.fluxdown.core.host.CreateTaskRequest
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.boolOrNull
import com.fluxdown.core.json.objOrNull
import com.fluxdown.core.json.stringOrNull
import com.fluxdown.core.store.HostState

/**
 * 外部唤起带来的一条下载请求：浏览器「外部下载器」（X / Via 等的 http(s) VIEW）、系统分享、`magnet:` / `ed2k://`
 * 链接、浏览器扩展的 `fluxdown://download` 协议。Cookie / 来源页 /
 * 请求头 / 建议文件名只属于 [url] 这一条链接。
 */
data class ExternalDownload(
    val url: String,
    val fileName: String = "",
    val cookies: String = "",
    val referrer: String = "",
    val headers: Map<String, String> = emptyMap(),
    val saveDir: String? = null,
    val autoStart: Boolean? = null,
    val hlsHint: Boolean = false,
    /** 有损坏、重复或未知的字段，或链接不完整：不发给其他设备，也不自动建任务。 */
    val hasUnusableRoutingContext: Boolean = false,
    val pageReferrerHint: Boolean = false,
    val fallbackUserAgentHint: Boolean = false,
    val contextUnknown: Boolean = false,
    /** 来源给出的不是完整链接（夹有空格或多余文字）：原文，由用户修改；[url] 只是其中第一个链接，可能为空。 */
    val editText: String? = null,
    /** 取自一段文字，而文字里还有没取走的链接、命令，或链接没有取全：由用户看着原文决定。 */
    val incomplete: Boolean = false,
    /** 来源已经知道的字节数，只用于显示。 */
    val size: Long? = null,
    /** 要用 POST 提交的 urlencoded 请求体；null 是普通的 GET。 */
    val form: String? = null,
    /** 与 [url] 分开的音轨，下载后合成一个文件；只有内置浏览器会给。 */
    val audioUrl: String? = null,
) {
    /** 不自动处理，先交给用户确认（契约 §3.7）。 */
    val needsReview: Boolean get() = hasUnusableRoutingContext || incomplete
}

/**
 * Intent 载荷 → [ExternalDownload]。只接收原始字符串（Android `Intent` 的读取在 `:app`）；
 * 本机沿用有界解析；任何丢失或有歧义的请求上下文都不能下发到其他设备。
 */
object ExternalIntake {
    const val MAX_URLS = 1000
    const val MAX_URL_LEN = 8192
    const val MAX_NAME_LEN = 512
    const val MAX_COOKIES_LEN = 65536
    const val MAX_REFERRER_LEN = 8192
    const val MAX_HEADERS = 60
    const val MAX_HEADER_KEY_LEN = 512
    const val MAX_HEADER_VALUE_LEN = 8192

    /** `headers` 是 JSON，截断会破坏结构，超限整体丢弃。 */
    const val MAX_HEADERS_JSON_LEN = 131072

    private const val PROTOCOL_PREFIX = "fluxdown://"

    private val ROUTING_FIELDS = setOf("url", "filename", "saveDir", "dir", "cookies", "referrer", "headers", "autoStart")
    private val ROUTING_HINT_FIELDS = setOf("pageReferrer", "fallbackUserAgent", "contextUnknown")

    /** `sftp://` 里的 `ftp://` 不算。 */
    private const val SCHEMES = """(?:magnet:\?|ed2k://|https?://|(?<![a-z0-9+.-])ftp://)"""
    private const val BLANKS = """\s\p{Z}\uFEFF"""

    /** 文字里的链接到这些字符为止；路径里的中文字不算。 */
    private const val STOPS = """<>"，。；：！？、“”‘’「」『』（）【】《》〈〉〔〕［］｛｝"""

    /** 链接末尾的这些字符属于句子。 */
    private const val SENTENCE_ENDS = ".,;:!?，。；：！？、"

    /** 成对包着链接的符号，如 Markdown 的 `**…**`。只有紧挨在链接前面时才算，网址自己也可以含有它们。 */
    private const val QUOTES = "'`*"

    private val linkStart = Regex(SCHEMES, RegexOption.IGNORE_CASE)

    /** 另一条链接的开头，包括外壳自己不取的迅雷链接；直接跟在逗号等后面就是连着写的。 */
    private val anyLink = Regex("$SCHEMES|thunder://", RegexOption.IGNORE_CASE)

    /** 主机名之后还有路径、查询或片段。 */
    private val authority = Regex("[a-z]+://[^/?#]+[/?#]", RegexOption.IGNORE_CASE)

    /** 大小（`1.2GB`）与版本号不是扩展名，所以数字开头的只认这几种。 */
    private const val SUFFIX = """\.(?:7z|3gpp?|3g2|3ds|[a-z][a-z0-9]{0,7})"""
    private val extension = Regex("""$SUFFIX(?=[?#]|\z)""", RegexOption.IGNORE_CASE)
    private val extensionInText = Regex("""$SUFFIX(?=[?#]|[.,;:!?)\]]*(?:[$BLANKS$STOPS]|\z))""", RegexOption.IGNORE_CASE)

    /** 任何一种网址的开头，包括外壳不取的；`url=https://…` 是参数的值，不算。 */
    private val anyAddress = Regex("""(?<![a-z0-9+.=&?-])(?:[a-z][a-z0-9+.-]*://|magnet:\?)""", RegexOption.IGNORE_CASE)

    /** 以下载命令开头的一行：Cookie、代理等都在命令里，只取网址会丢掉它们。 */
    private val command = Regex(
        """^[ \t]*(?:\$[ \t]+)?(?:curl|aria2c|wget)(?:\.exe)?(?=[ \t\\^]|$)""",
        setOf(RegexOption.IGNORE_CASE, RegexOption.MULTILINE),
    )

    /** 零宽字符与 BOM 看不见，也不属于链接。 */
    private val invisible = Regex("[\u200B\u200C\u200D\u2060\uFEFF]")

    /** 整段就是一条链接。 */
    private val wholeLink = Regex("$SCHEMES[^$BLANKS]+", RegexOption.IGNORE_CASE)

    /** ed2k 的文件名可以有空格和任何标点，按 `|` 分隔的字段识别。 */
    private val ed2kFile = Regex(
        """ed2k://\|file\|[^|\r\n]+\|\d+\|[0-9a-z]+\|(?:[a-z]=[^|\s]*\|)*/(?:\|sources,[^|\s]+\|/)?""",
        RegexOption.IGNORE_CASE,
    )

    /** 文件名里常见空格的链接。 */
    private val SPACED_PREFIXES = listOf("magnet:?", "ed2k://")

    /** 行首带名称的 magnet：只有名称里会有空格与中文标点，没有名称时后面的就是别的文字。 */
    private val namedMagnet = Regex("""magnet:\?(?:[^$BLANKS$STOPS]*&)?dn=""", RegexOption.IGNORE_CASE)
    private val laterLink = Regex("[$BLANKS](?:$SCHEMES|thunder://)", RegexOption.IGNORE_CASE)

    /**
     * VIEW 的 data：`fluxdown://download?url=…&filename=…&cookies=…&referrer=…&headers=<JSON>` 走协议解析；
     * 其余（http(s) 直链 / magnet / ed2k）原样作为链接，X 浏览器等经 extra 附带的 [userAgent] / [cookie] /
     * [referer] 随之带上；浏览器扩展的 Android Intent 另带建议文件名 [fileName]、[saveDir]、媒体标记
     * [hlsHint]、路由线索 [routingHintsJson] 与完整请求头 [headersJson]（[userAgent] 只在请求头里没有时补上）。
     * 只有协议的 `url` 能带多行，此时返回多条，其余字段相同。没有链接时为空；协议的 `url` 认不出链接时
     * 仍返回一条，原文在 [ExternalDownload.editText]。
     */
    fun fromView(
        data: String?,
        userAgent: String? = null,
        cookie: String? = null,
        referer: String? = null,
        fileName: String? = null,
        headersJson: String? = null,
        hlsHint: String? = null,
        routingHintsJson: String? = null,
        saveDir: String? = null,
    ): List<ExternalDownload> {
        val raw = data?.trim().orEmpty()
        if (raw.isEmpty()) return emptyList()
        if (raw.startsWith(PROTOCOL_PREFIX, ignoreCase = true)) {
            val hasViewExtras = userAgent != null || cookie != null || referer != null || fileName != null ||
                headersJson != null || hlsHint != null || routingHintsJson != null || saveDir != null
            return fromProtocol(raw, hasViewExtras)
        }
        val (headers, lossyHeaders) = decodeHeaderEnvelope(headersJson)
        val headerUa = headers.entries.firstOrNull { it.key.equals("User-Agent", ignoreCase = true) }?.value
        val ua = userAgent?.trim().orEmpty()
        val lossyUa = when {
            userAgent != null && !validHeaderValue(userAgent) -> true
            ua.isEmpty() -> false
            headerUa != null -> ua != headerUa
            headers.size >= MAX_HEADERS -> true
            else -> {
                headers["User-Agent"] = ua.take(MAX_HEADER_VALUE_LEN)
                ua.length > MAX_HEADER_VALUE_LEN
            }
        }
        var duplicateHint = false
        val hints = Json.parseOrNull(routingHintsJson?.takeIf { it.length <= 128 }) { duplicateHint = true }.objOrNull
        val validHints = !duplicateHint && hints != null &&
            hints.all { (key, value) -> key in ROUTING_HINT_FIELDS && value.boolOrNull != null }
        if (extractUrl(raw) == null) return emptyList()
        val request = normalize(
            raw, fileName.orEmpty(), cookie.orEmpty(), referer.orEmpty(), headers,
            saveDir = saveDir,
            lossy = lossyHeaders || lossyUa || (routingHintsJson != null && !validHints) ||
                (hlsHint != null && hlsHint != "0" && hlsHint != "1"),
        )
        return listOf(request.copy(
            // 捕获证据只对完整的原始 HTTP(S) 地址有效，不能转给提取或截短后的链接。
            hlsHint = hlsHint == "1" && request.url == raw &&
                (raw.startsWith("https://", true) || raw.startsWith("http://", true)),
            // A failed browser Cookie lookup is not a damaged payload. Keep local editing available.
            contextUnknown = validHints && hints["contextUnknown"].boolOrNull == true,
            pageReferrerHint = validHints && hints["pageReferrer"].boolOrNull == true,
            fallbackUserAgentHint = validHints && headerUa != null && hints["fallbackUserAgent"].boolOrNull == true,
        ))
    }

    /** 一段文字里的链接；[incomplete] 见 [ExternalDownload.incomplete]。 */
    class TextLinks(val urls: List<String>, val incomplete: Boolean)

    private class Link(val at: Int, val url: String) {
        val end: Int get() = at + url.length
    }

    /** 文本里的全部可下载链接，按出现次序去重，至多 [MAX_URLS] 条。 */
    fun extractUrls(text: String?): List<String> = readText(text).urls

    /** 链接同 [extractUrls]，并判断只下载它们会不会漏掉文字里的其他内容（契约 §3.7）。 */
    fun readText(text: String?): TextLinks {
        if (text.isNullOrBlank()) return TextLinks(emptyList(), incomplete = false)
        val clean = invisible.replace(text, "")
        val urls = LinkedHashSet<String>()
        var incomplete = command.containsMatchIn(clean)
        for (line in clean.lineSequence().map(String::trim)) {
            var last: Link? = null
            for (link in lineLinks(line)) {
                incomplete = incomplete || isPartial(link.url) || leavesContent(last, line.substring(last?.end ?: 0, link.at))
                last = link
                val url = link.url.take(MAX_URL_LEN)
                if (urls.size == MAX_URLS && url !in urls) return TextLinks(urls.toList(), incomplete = true)
                urls += url
            }
            incomplete = incomplete || leavesContent(last, line.substring(last?.end ?: 0))
        }
        return TextLinks(urls.toList(), incomplete)
    }

    /** 主机名里的点不算。 */
    private fun hasExtension(url: String): Boolean =
        authority.matchAt(url, 0)?.let { extension.containsMatchIn(url.substring(it.value.length)) } == true

    private fun lineLinks(line: String): Sequence<Link> {
        if (namedMagnet.matchAt(line, 0) == null) return linksIn(line)
        val end = laterLink.find(line)?.range?.first ?: line.length
        return sequenceOf(Link(0, line.substring(0, end).trimEnd())) + linksIn(line.substring(end)).map { Link(end + it.at, it.url) }
    }

    private fun isPartial(url: String): Boolean =
        url.length > MAX_URL_LEN || (url.startsWith("ed2k:", ignoreCase = true) && !ed2kFile.matches(url))

    /** [last] 之后、下一条链接之前的 [gap] 里，有没有没取走的网址，或可能属于 [last] 的部分。 */
    private fun leavesContent(last: Link?, gap: String): Boolean {
        if (anyAddress.containsMatchIn(gap)) return true
        val url = last?.url ?: return false
        if (!url.startsWith("http", ignoreCase = true) && !url.startsWith("ftp", ignoreCase = true)) return false
        // 链接没有扩展名，后面的文字却有：可能是文件名里的空格或中文标点把它截断了。
        if (!hasExtension(url) && extensionInText.containsMatchIn(gap)) return true
        if ('?' !in url) return false
        // 链接末尾去掉的标点还在前面；查询串没有编码的空格时才可能没取全。
        val from = gap.indexOfFirst { it !in SENTENCE_ENDS && it != ')' && it != ']' }
        if (from < 0 || !isBlank(gap[from])) return false
        val part = gap.substring(from).takeWhile { it !in STOPS }
        return part.any { it == '&' || it == '=' } || extensionInText.containsMatchIn(part)
    }

    private fun isBlank(char: Char): Boolean = char.isWhitespace() || char == '\uFEFF'

    private fun isBreak(char: Char): Boolean = isBlank(char) || char in STOPS

    /**
     * 规则与用例三端共用：`app/src/features/newtask/linksIn.ts` 与它的 `text-links.json`，改时一起改。
     * 每个字符只看固定的几遍：一行里可能有几千条连着写的链接。
     */
    private fun linksIn(text: String): Sequence<Link> = sequence {
        // 前面还有没写完的别的网址，如 `sftp://…`：这里只是它的一段。`seen` 之前的已经看过。
        var inside = false
        var seen = 0
        var found = linkStart.find(text)
        while (found != null) {
            val at = found.range.first
            var next = found.range.last + 1
            var start = at
            while (start > seen && !isBreak(text[start - 1])) start--
            inside = (inside && start == seen) || "://" in text.substring(start, at)
            seen = at
            if (!inside) {
                val link = linkAt(text, at)
                // 协议后面还要有内容。
                if (at + link.length > next) {
                    yield(Link(at, link))
                    next = at + link.length
                    seen = next
                }
            }
            found = linkStart.find(text, next)
        }
    }

    private fun linkAt(text: String, at: Int): String {
        ed2kFile.matchAt(text, at)?.let { return it.value }
        val quote = text.getOrNull(at - 1)?.takeIf { it in QUOTES }
        val link = trimSentence(text.substring(at, wordEnd(text, at, quote)))
        return if (at == 0) wholeLine(text, link) ?: link else link
    }

    /**
     * 到空白、中文标点或 [quote] 为止；`,` `;` `|` 后面直接跟着另一条链接时也停，在查询串里则是参数。
     * 不用正则：Java 对重复的分组逐层递归，网址里有几千个逗号时会栈溢出。
     */
    private fun wordEnd(text: String, from: Int, quote: Char?): Int {
        var inQuery = false
        for (at in from until text.length) {
            val char = text[at]
            if (isBreak(char) || char == quote) return at
            if (char == '?') inQuery = true
            if (!inQuery && (char == ',' || char == ';' || char == '|') && anyLink.matchesAt(text, at + 1)) return at
        }
        return text.length
    }

    /** 整行就是一个 HTTP(S) / FTP 链接，只是文件名里有中文标点：[cut] 没有扩展名，整行才有。不是这样时为 null。 */
    private fun wholeLine(line: String, cut: String): String? {
        if (cut.length == line.length || cut.startsWith("ed2k:", ignoreCase = true)) return null
        val path = (authority.matchAt(cut, 0) ?: return null).value.length
        if (extension.containsMatchIn(cut.substring(path)) || line.any(::isBlank)) return null
        // 后面还有别的链接，扩展名是那一条的。
        if (anyLink.find(line, cut.length) != null) return null
        return trimSentence(line).takeIf { extension.containsMatchIn(it.substring(path)) }
    }

    /** 去掉末尾属于句子的标点，以及没有左半边的 `)`、`]`。 */
    private fun trimSentence(link: String): String {
        // 从前往后数一遍，免得一长串括号反复重数。
        var round = link.count { it == ')' } - link.count { it == '(' }
        var square = link.count { it == ']' } - link.count { it == '[' }
        var end = link.length
        while (end > 0) {
            when (link[end - 1]) {
                in SENTENCE_ENDS -> Unit
                ')' -> if (round-- <= 0) return link.substring(0, end)
                ']' -> if (square-- <= 0) return link.substring(0, end)
                else -> return link.substring(0, end)
            }
            end--
        }
        return ""
    }

    /**
     * 来源交来的一个地址；整段是一条链接时原样使用，其中的标点是地址的一部分，magnet / ed2k 还可以含空格。
     * 否则取文字里的第一条；没有时返回 null。
     */
    private fun extractUrl(text: String): String? = when {
        text.none { it == '\n' || it == '\r' } &&
            SPACED_PREFIXES.any { text.length > it.length && text.startsWith(it, ignoreCase = true) } -> text
        wholeLink.matches(text) -> text
        else -> linksIn(text).firstOrNull()?.url
    }

    /** 语法完整的 HTTP(S) 链接；只有它能一行一条地列在 `url` 里。 */
    private fun isWholeHttp(line: String): Boolean {
        val scheme = listOf("https://", "http://").firstOrNull { line.startsWith(it, ignoreCase = true) } ?: return false
        val host = line.substring(scheme.length).substringBefore('/').substringBefore('?').substringBefore('#')
            .substringAfterLast('@').substringBefore(':')
        return host.isNotEmpty() && extractUrl(line) == line && line.none { it == '\\' || it.isISOControl() }
    }

    /**
     * `headers` 参数（JSON 对象）→ 请求头：非对象 / 损坏为空；无效请求头跳过，超长值截断，
     * 至多 [MAX_HEADERS] 项（保持出现顺序）。
     */
    fun decodeHeaders(json: String?): Map<String, String> = decodeHeaderEnvelope(json).headers

    private data class HeaderEnvelope(val headers: LinkedHashMap<String, String>, val lossy: Boolean)

    private fun decodeHeaderEnvelope(json: String?): HeaderEnvelope {
        val out = LinkedHashMap<String, String>()
        if (json == null) return HeaderEnvelope(out, false)
        if (json.length > MAX_HEADERS_JSON_LEN) return HeaderEnvelope(out, true)
        var lossy = false
        val fields = Json.parseOrNull(json) { lossy = true }.objOrNull ?: return HeaderEnvelope(out, true)
        val names = if (fields.size > 1) HashSet<String>() else null
        for ((key, value) in fields) {
            if (out.size >= MAX_HEADERS) return HeaderEnvelope(out, true)
            val text = value.stringOrNull
            if (text == null || !validHeaderName(key) || !validHeaderValue(text)) {
                lossy = true
                continue
            }
            if (names?.add(key.lowercase()) == false || text.length > MAX_HEADER_VALUE_LEN) lossy = true
            out[key] = text.take(MAX_HEADER_VALUE_LEN)
        }
        return HeaderEnvelope(out, lossy)
    }

    private fun validHeaderName(name: String): Boolean = name.length in 1..MAX_HEADER_KEY_LEN && name.all {
        it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it in "!#$%&'*+-.^_`|~"
    }

    private fun validHeaderValue(value: String): Boolean = value.none { (it < ' ' && it != '\t') || it == '\u007F' }

    /** `fluxdown://download?…`：主机必须是 `download`，`url` 必填，可以是每行一条的完整 HTTP(S) 链接。 */
    private fun fromProtocol(raw: String, hasViewExtras: Boolean): List<ExternalDownload> {
        val rest = raw.substring(PROTOCOL_PREFIX.length)
        val authorityEnd = rest.indexOfFirst { it == '/' || it == '?' || it == '#' }.let { if (it < 0) rest.length else it }
        val authority = rest.substring(0, authorityEnd)
        val host = authority.substringAfterLast('@').substringBefore(':')
        if (!host.equals("download", ignoreCase = true)) return emptyList()
        val suffix = rest.substring(authorityEnd)
        val path = suffix.substringBefore('?').substringBefore('#')
        val query = suffix.substringBefore('#').substringAfter('?', "")
        var duplicate = false
        val params = UrlText.queryParameters(query) { duplicate = true }
        val (headers, lossyHeaders) = decodeHeaderEnvelope(params["headers"])
        val autoStart = params["autoStart"]
        val fileName = params["filename"].orEmpty()
        val lossy = hasViewExtras || lossyHeaders || duplicate || '#' in suffix ||
            !authority.equals("download", ignoreCase = true) || (path.isNotEmpty() && path != "/") ||
            (autoStart != null && autoStart != "0" && autoStart != "1") ||
            ("saveDir" in params && "dir" in params) || params.keys.any { it !in ROUTING_FIELDS }
        fun download(text: String, fileName: String, lossy: Boolean) = normalize(
            text = text,
            fileName = fileName,
            cookies = params["cookies"].orEmpty(),
            referrer = params["referrer"].orEmpty(),
            headers = headers,
            saveDir = params["saveDir"] ?: params["dir"],
            lossy = lossy,
        ).copy(autoStart = autoStart?.let { it == "1" })

        val text = params["url"].orEmpty().trim()
        if (text.isEmpty()) return emptyList()
        val lines = text.lines().map(String::trim).filter(String::isNotEmpty).distinct()
        // 有一行不合格就整段交给用户，避免悄悄漏掉几条。
        if (!lines.all(::isWholeHttp)) return listOf(download(text, fileName, lossy))
        if (lines.size == 1) return listOf(download(lines[0], fileName, lossy))
        // 一个文件名说不清属于哪条链接。
        return lines.take(MAX_URLS).map { download(it, fileName = "", lossy || fileName.isNotBlank() || lines.size > MAX_URLS) }
    }

    private fun normalize(
        text: String,
        fileName: String,
        cookies: String,
        referrer: String,
        headers: Map<String, String>,
        saveDir: String? = null,
        lossy: Boolean = false,
    ): ExternalDownload {
        val url = extractUrl(text).orEmpty()
        val exact = url == text
        val dir = saveDir?.trim()?.takeIf { it.isNotEmpty() }
        // 显式目录须是经校验的最终目录，不能由引擎再按文件名追加子目录。
        val name = (if (dir != null) fileName.substringAfterLast('/').substringAfterLast('\\') else fileName).trim()
        val source = referrer.trim()
        return ExternalDownload(
            url = url.take(MAX_URL_LEN),
            fileName = name.take(MAX_NAME_LEN),
            cookies = cookies.take(MAX_COOKIES_LEN),
            referrer = source.take(MAX_REFERRER_LEN),
            headers = headers,
            saveDir = dir,
            editText = text.takeUnless { exact },
            hasUnusableRoutingContext = lossy || !exact ||
                url.length > MAX_URL_LEN || name.length > MAX_NAME_LEN || cookies.length > MAX_COOKIES_LEN ||
                source.length > MAX_REFERRER_LEN || !validHeaderValue(cookies) || !validHeaderValue(referrer),
        )
    }
}

/**
 * 「免打扰下载」（偏好 `download.silent_download`）下外部请求直接建任务的参数。旧链接沿用 agent
 * `capture.rs::ExternalPolicy`：优先使用启用记忆的上次保存目录，再用主机默认目录；开启免打扰自动分类时
 * 以该目录作为 `offeredSaveDir` 交给 Rust 路由。`autoStart=1` 使用显式目录或主机默认目录，不走分类。
 * 显式目录还须由 Android 入口校验。队列 / 分段取主机默认；[unattended] 取设备偏好
 * `download.silent_skip_selection`（跳过 BT 文件 / 画质 / 变体二次选择）。
 */
data class SilentCapture(val request: CreateTaskRequest) {
    val unattended: Boolean get() = request.unattended

    companion object {
        const val SILENT_PREF = "download.silent_download"
        const val SKIP_SELECTION_PREF = "download.silent_skip_selection"
        const val AUTO_CATEGORY_PREF = "download.silent_auto_category"
        private const val REMEMBER_LAST_SAVE_DIR_PREF = "download.remember_last_save_dir"
        const val LAST_SAVE_DIR_PREF = "download.last_save_dir"

        /** [state] 是建任务的那台主机。不满足静默策略，或算不出保存目录（应退回确认弹层）时返回 null。 */
        fun plan(
            download: ExternalDownload,
            state: HostState,
            silent: Boolean = state.preferences.bool(SILENT_PREF, false),
        ): SilentCapture? {
            val prefs = state.preferences
            if (!silent || download.autoStart == false ||
                (download.saveDir != null && download.autoStart != true)
            ) return null
            val fixedDestination = download.autoStart == true
            val remembered = if (!fixedDestination && prefs.bool(REMEMBER_LAST_SAVE_DIR_PREF, false)) {
                prefs.string(LAST_SAVE_DIR_PREF, "").trim()
            } else ""
            val saveDir = download.saveDir ?: remembered.ifEmpty { state.config["default_save_dir"].orEmpty().trim() }
            if (saveDir.isEmpty()) return null
            return SilentCapture(
                CreateTaskRequest(
                    url = download.url,
                    fileName = download.fileName,
                    nameIsHint = download.fileName.isNotEmpty(),
                    saveDir = saveDir,
                    offeredSaveDir = saveDir.takeIf { !fixedDestination && prefs.bool(AUTO_CATEGORY_PREF, true) },
                    unattended = prefs.bool(SKIP_SELECTION_PREF, false),
                    segments = state.config["default_segments"]?.trim()?.toIntOrNull() ?: 0,
                    queueId = state.defaultQueueId(),
                    cookies = download.cookies,
                    referrer = download.referrer,
                    headers = download.headers,
                    hlsHint = download.hlsHint,
                    form = download.form,
                    audioUrl = download.audioUrl,
                ),
            )
        }
    }
}
