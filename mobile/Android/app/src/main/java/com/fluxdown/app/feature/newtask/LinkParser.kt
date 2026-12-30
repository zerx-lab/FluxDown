package com.fluxdown.app.feature.newtask

import android.net.Uri
import android.provider.DocumentsContract
import com.fluxdown.core.model.TaskProtocol
import java.math.BigInteger
import java.net.URI
import java.nio.charset.CharacterCodingException

/**
 * 「新建下载」的纯模型：链接解析与预设。规则与桌面端 `crates/downloads/src/model/new_download.rs`
 * 逐条对齐（aria2 风格：URL + 缩进的 `out=` / `checksum=` 选项行）。
 */

/** 一条解析出的下载条目。 */
internal data class UrlEntry(val url: String, val fileName: String = "", val checksum: String = "")

/**
 * 解析多行文本为下载条目。
 * - 以空格 / Tab 开头的行是选项行，附着到上一条（`out=` / `checksum=`）；
 * - `#` 开头为注释，空行跳过；
 * - 含 `magnet:?` / `ed2k://` 时从该位置截取到行尾；
 * - 其余行：[loose] = true（TXT 导入）取行内首个 `http(s)/ftp` 链接并去尾部标点，否则要求链接位于行首。
 */
internal fun parseEntries(text: String, loose: Boolean = false, exactUrls: Set<String> = emptySet()): List<UrlEntry> = buildList {
    forEachEntry(text, loose, exactUrls) { entry, _ -> add(entry) }
}

private inline fun forEachEntry(
    text: String,
    loose: Boolean,
    exactUrls: Set<String>,
    emit: (UrlEntry, fromCommand: Boolean) -> Unit,
) {
    var current: UrlEntry? = null
    var currentFromCommand = false
    var continuation = false
    val lines = text.split('\n')
    var index = 0
    while (index < lines.size) {
        val line = lines[index++]
        var raw = line.trim()
        // Captures already have a complete URL; don't reinterpret query text as another protocol.
        if (raw in exactUrls) {
            current?.let { emit(it, currentFromCommand) }
            current = UrlEntry(raw)
            currentFromCommand = false
            continuation = false
            continue
        }
        val fromCommand = continuation
        val inCommand = !loose && (fromCommand ||
            hasCommandContinuation(raw) && !line.first().isWhitespace() &&
            startsAria2Command(raw.dropLast(1).trimEnd()))
        // A continuation without surrounding whitespace can split one argument across lines.
        if (inCommand && hasCommandContinuation(raw) && raw.getOrNull(raw.lastIndex - 1)?.isWhitespace() == false &&
            lines.getOrNull(index)?.joinsCommand(exactUrls) == true
        ) {
            val joined = StringBuilder()
            do {
                joined.append(raw, 0, raw.lastIndex)
                raw = lines[index++].trimEnd()
            } while (hasCommandContinuation(raw) && raw.getOrNull(raw.lastIndex - 1)?.isWhitespace() == false &&
                lines.getOrNull(index)?.joinsCommand(exactUrls) == true)
            raw = joined.append(raw).toString()
        }
        continuation = inCommand && hasCommandContinuation(raw)
        val trimmed = if (continuation) raw.dropLast(1).trimEnd() else raw
        val leadingUrl = if (loose) null else leadingHttpUrl(trimmed)
        if ((line.startsWith(' ') || line.startsWith('\t')) &&
            (loose || leadingUrl == null && !trimmed.startsWith("magnet:?", true) && !trimmed.startsWith("ed2k://", true))
        ) {
            val entry = current ?: continue
            current = when {
                trimmed.startsWith("out=") -> entry.copy(fileName = trimmed.removePrefix("out="))
                trimmed.startsWith("checksum=") -> entry.copy(checksum = trimmed.removePrefix("checksum="))
                else -> entry
            }
            continue
        }
        if (trimmed.isEmpty() || trimmed.startsWith('#')) continue
        current?.let { emit(it, currentFromCommand) }
        currentFromCommand = fromCommand
        val magnet = trimmed.indexOf("magnet:?", ignoreCase = true)
        val ed2k = trimmed.indexOf("ed2k://", ignoreCase = true)
        current = when {
            magnet >= 0 -> UrlEntry(trimmed.substring(magnet))
            ed2k >= 0 -> UrlEntry(trimmed.substring(ed2k))
            loose -> findHttpUrl(trimmed)?.let { UrlEntry(trimImportedUrl(it)) }
            else -> leadingUrl?.let { UrlEntry(it) }
        }
    }
    current?.let { emit(it, currentFromCommand) }
}

private fun String.joinsCommand(exactUrls: Set<String>): Boolean =
    firstOrNull()?.isWhitespace() == false && (exactUrls.isEmpty() || trim() !in exactUrls)

private const val MaxUrlRangeEntries = 1000
private val FilenameRange = Regex("\\[([0-9]+)-([0-9]+)]")
private val TerminalRangeBounds = Regex("\\[[0-9]+-[0-9]+$")

/** Same shell continuation markers and executable spellings as the desktop aria2c parser. */
private fun hasCommandContinuation(line: String): Boolean {
    val marker = line.lastOrNull() ?: return false
    if (marker != '\\' && marker != '^') return false
    var i = line.lastIndex
    while (i >= 0 && line[i] == marker) i--
    return (line.lastIndex - i) % 2 != 0
}

private fun startsAria2Command(line: String): Boolean {
    val first = line.firstOrNull() ?: return false
    val start = if (first == '"' || first == '\'') 1 else 0
    val end = if (start == 1) {
        val close = line.indexOf(first, start)
        if (close < 0 || (close < line.lastIndex && !line[close + 1].isWhitespace())) return false
        close
    } else {
        line.indexOfFirst(Char::isWhitespace).let { if (it < 0) line.length else it }
    }
    if (line.indexOf("://", start) in start until end) return false
    val nameStart = maxOf(start - 1, line.lastIndexOf('/', end - 1), line.lastIndexOf('\\', end - 1)) + 1
    val name = line.substring(nameStart, end)
    return name.equals("aria2c", ignoreCase = true) || name.equals("aria2c.exe", ignoreCase = true)
}

internal data class ManualEntries(
    val entries: List<UrlEntry>,
    val generatedCount: Int = 0,
    val rangeLimitExceeded: Boolean = false,
    val rangePreview: List<UrlEntry> = emptyList(),
)

private val NoRecordingUrl = ManualEntries(emptyList())

/** No command parsing, option lines, template expansion or deduplication for live capture. */
internal fun parseRecordingUrl(text: String): ManualEntries {
    val raw = text.trim()
    if (!raw.startsWith("https://", ignoreCase = true) && !raw.startsWith("http://", ignoreCase = true)) return NoRecordingUrl
    val uri = try {
        URI(raw)
    } catch (_: java.net.URISyntaxException) {
        return NoRecordingUrl
    }
    if (uri.rawAuthority.isNullOrBlank()) return NoRecordingUrl
    // URI.host rejects internationalized domain names. Parse the authority without resolving it.
    val url = try {
        uri.toURL()
    } catch (_: java.net.MalformedURLException) {
        return NoRecordingUrl
    }
    if (url.host.isNullOrBlank() || url.port > 65535 || url.port == 0) return NoRecordingUrl
    return ManualEntries(listOf(UrlEntry(raw)))
}

/** Expand one numeric range per manually entered HTTP(S) filename, counting before deduplication. */
internal fun parseManualEntries(
    text: String,
    literalUrls: Set<String> = emptySet(),
    exactUrls: Set<String> = emptySet(),
): ManualEntries {
    val entries = LinkedHashMap<String, UrlEntry>()
    var firstGenerated: UrlEntry? = null
    var lastGenerated: UrlEntry? = null
    var generated = 0
    forEachEntry(text, loose = false, exactUrls = exactUrls) { entry, fromCommand ->
        val range = if (fromCommand || entry.url in literalUrls || entry.url in exactUrls) null else filenameRange(entry.url)
        if (range == null) {
            entries.putIfAbsent(entry.url, entry)
            return@forEachEntry
        }
        val startDigits = range.groupValues[1]
        val start = BigInteger(startDigits)
        val end = BigInteger(range.groupValues[2])
        if (end < start) {
            entries.putIfAbsent(entry.url, entry)
            return@forEachEntry
        }
        val count = end - start + BigInteger.ONE
        if (count > BigInteger.valueOf((MaxUrlRangeEntries - generated).toLong())) {
            return ManualEntries(emptyList(), rangeLimitExceeded = true)
        }
        val size = count.toInt()
        var number = start
        repeat(size) { offset ->
            val url = entry.url.replaceRange(range.range, number.toString().padStart(startDigits.length, '0'))
            // A singleton keeps its per-entry options; a batch must not clone them.
            val item = if (size == 1) entry.copy(url = url) else UrlEntry(url)
            val submitted = entries.putIfAbsent(url, item) ?: item
            if (firstGenerated == null) firstGenerated = submitted
            lastGenerated = submitted
            if (offset + 1 < size) number += BigInteger.ONE
        }
        generated += size
    }
    val first = firstGenerated
    val last = lastGenerated
    val preview = when {
        first == null || last == null -> emptyList()
        first.url == last.url -> listOf(first)
        else -> listOf(first, last)
    }
    return ManualEntries(entries.values.toList(), generated, rangePreview = preview)
}

private fun filenameRange(url: String): MatchResult? {
    val schemeLength = when {
        url.startsWith("https://", ignoreCase = true) -> 8
        url.startsWith("http://", ignoreCase = true) -> 7
        else -> return null
    }
    val pathEnd = url.indexOfFirst { it == '?' || it == '#' }.let { if (it < 0) url.length else it }
    val pathStart = url.indexOf('/', schemeLength)
    if (pathStart <= schemeLength || pathStart >= pathEnd) return null
    val filenameStart = url.lastIndexOf('/', pathEnd - 1) + 1
    val open = url.indexOf('[', filenameStart)
    if (open < 0 || open >= pathEnd || url.indexOf('[', open + 1) in 0 until pathEnd) return null
    val close = url.indexOf(']', filenameStart)
    if (close < open || close >= pathEnd || url.indexOf(']', close + 1) in 0 until pathEnd) return null
    return FilenameRange.matchAt(url, open)?.takeIf { it.range.last == close }
}

private val Schemes = arrayOf("https://", "http://", "ftp://")

/** `^(https?|ftp)://\S+`（忽略大小写）。 */
private fun leadingHttpUrl(text: String): String? {
    val scheme = Schemes.firstOrNull { text.startsWith(it, ignoreCase = true) } ?: return null
    val rest = text.substring(scheme.length)
    val body = rest.indexOfFirst { it.isWhitespace() }.let { if (it < 0) rest.length else it }
    return if (body > 0) text.substring(0, scheme.length + body) else null
}

private fun findHttpUrl(line: String): String? {
    for (i in line.indices) {
        val scheme = Schemes.firstOrNull { line.regionMatches(i, it, 0, it.length, ignoreCase = true) } ?: continue
        val start = i + scheme.length
        var end = start
        while (end < line.length && !line[end].isWhitespace()) end++
        if (end > start) return line.substring(i, end)
    }
    return null
}

/** Strip prose punctuation, retaining only a decimal range's closing bracket. */
private fun trimImportedUrl(url: String): String {
    val trimmed = url.trimEnd { it in ".,;:!?()[]{}" }
    return if (url.getOrNull(trimmed.length) == ']' && TerminalRangeBounds.containsMatchIn(trimmed)) {
        "$trimmed]"
    } else {
        trimmed
    }
}

/** 按 URL 去重（保留首条）。 */
internal fun List<UrlEntry>.dedupe(): List<UrlEntry> {
    val seen = HashSet<String>()
    return filter { seen.add(it.url) }
}

/** 条目 → aria2 风格文本（含选项行）。 */
internal fun UrlEntry.toText(): String = buildString {
    append(url)
    if (fileName.isNotEmpty()) append("\n  out=").append(fileName)
    if (checksum.isNotEmpty()) append("\n  checksum=").append(checksum)
}

/** Append distinct URLs and return exactly the entries added (the original text is retained). */
internal fun appendEntries(
    existing: String,
    entries: List<UrlEntry>,
    exactUrls: Set<String>,
): Pair<String, List<UrlEntry>> {
    val seen = parseEntries(existing, exactUrls = exactUrls).mapTo(HashSet()) { it.url }
    val added = entries.filter { seen.add(it.url) }
    if (added.isEmpty()) return existing to added
    val text = buildString {
        append(existing)
        for (entry in added) {
            if (isNotEmpty() && last() != '\n') append('\n')
            append(entry.toText())
        }
    }
    return text to added
}

internal fun protocolOf(url: String): TaskProtocol = when {
    url.startsWith("magnet:", ignoreCase = true) || url.startsWith("torrent-file://") -> TaskProtocol.Bt
    url.startsWith("ed2k://", ignoreCase = true) -> TaskProtocol.Ed2k
    url.startsWith("ftp://", ignoreCase = true) || url.startsWith("ftps://", ignoreCase = true) -> TaskProtocol.Ftp
    url.substringBefore('?').endsWith(".m3u8", ignoreCase = true) -> TaskProtocol.Hls
    else -> TaskProtocol.Http
}

private fun decode(s: String): String {
    if ('%' !in s) return s
    val bytes = try {
        s.encodeToByteArray(throwOnInvalidSequence = true)
    } catch (_: CharacterCodingException) {
        return s // Do not rewrite unpaired UTF-16 surrogates before decoding escapes.
    }
    var read = 0
    var written = 0
    while (read < bytes.size) {
        val byte = bytes[read++]
        bytes[written++] = if (byte == '%'.code.toByte()) {
            if (bytes.size - read < 2) return s
            val high = bytes[read++].toInt().toChar().digitToIntOrNull(16) ?: return s
            val low = bytes[read++].toInt().toChar().digitToIntOrNull(16) ?: return s
            (high * 16 + low).toByte()
        } else {
            byte
        }
    }
    return try {
        bytes.decodeToString(endIndex = written, throwOnInvalidSequence = true)
    } catch (_: CharacterCodingException) {
        // Preserve the link's spelling rather than exporting replacement characters.
        s
    }
}

internal fun UrlEntry.batchExportSize(): Long? {
    if (!url.startsWith("ed2k://|file|", ignoreCase = true)) return null
    val fields = url.split('|', limit = 6)
    if (fields.size < 5 || fields[2].isEmpty()) return null
    val hash = fields[4]
    if (hash.length != 32 || hash.any { it !in '0'..'9' && it !in 'a'..'f' && it !in 'A'..'F' }) return null
    val size = fields[3].removePrefix("+")
    if (size.any { it !in '0'..'9' }) return null
    return size.toLongOrNull()?.takeIf {
        it <= 0x40_0000_0000L && (it != 0L || hash.equals("31d6cfe0d16ae931b73c59d7e0c089c0", ignoreCase = true))
    }
}

internal fun UrlEntry.batchExportName(): String {
    if (fileName.isNotEmpty()) return fileName
    if (url.startsWith("magnet:?", ignoreCase = true)) return magnetName(url).orEmpty()
    if (url.startsWith("ed2k://", ignoreCase = true)) return ed2kName(url).orEmpty()
    if (!url.startsWith("http://", ignoreCase = true) &&
        !url.startsWith("https://", ignoreCase = true) &&
        !url.startsWith("ftp://", ignoreCase = true)
    ) return ""
    val schemeEnd = url.indexOf("://")
    // 字符串切分而非 java.net.URI：URL 含空格 / `|` / `{}` 时 URI 会抛异常，与 GPUI / Web / iOS 不一致。
    val rest = url.substring(schemeEnd + 3).substringBefore('#').substringBefore('?')
    val slash = rest.indexOf('/')
    if (slash < 0) return ""
    return decode(rest.substring(slash).substringAfterLast('/'))
}

/** 预览用的推断文件名：`out=` 优先；磁力取 `dn=`，eD2K 取 `|file|名称|`，其余取路径末段（取不到用主机名）。 */
internal fun inferName(entry: UrlEntry): String {
    if (entry.fileName.isNotBlank()) return entry.fileName
    val url = entry.url
    return when (protocolOf(url)) {
        TaskProtocol.Bt -> magnetName(url) ?: btihOf(url)?.let { "magnet:$it" } ?: url.take(40)
        TaskProtocol.Ed2k -> ed2kName(url) ?: url.take(40)
        else -> {
            val uri = runCatching { URI(url.substringBefore('#')) }.getOrNull()
            val seg = uri?.rawPath?.trimEnd('/')?.substringAfterLast('/')?.takeIf { it.isNotEmpty() }
            seg?.let(::decode) ?: uri?.host ?: url.take(40)
        }
    }
}

private fun magnetName(url: String): String? =
    url.substringAfter('?', "").substringBefore('#').splitToSequence('&')
        .firstOrNull { it.startsWith("dn=") }?.removePrefix("dn=")?.let(::decode)?.takeIf { it.isNotBlank() }

private fun ed2kName(url: String): String? =
    url.takeIf { it.startsWith("ed2k://|file|", ignoreCase = true) }
        ?.split('|', limit = 4)?.getOrNull(2)?.let(::decode)?.takeIf { it.isNotBlank() }

private fun btihOf(url: String): String? =
    Regex("btih:([A-Za-z0-9]+)", RegexOption.IGNORE_CASE).find(url)?.groupValues?.get(1)?.take(12)

/** 站点 / 来源描述：http(s) / ftp 取 host；磁力 / eD2K 为协议名。 */
internal fun hostOrNull(url: String): String? =
    if (protocolOf(url) == TaskProtocol.Bt || protocolOf(url) == TaskProtocol.Ed2k) null
    else runCatching { URI(url).host }.getOrNull()?.removePrefix("www.")

// ── 预设 ────────────────────────────────────────────────────────────────

internal val ThreadPresets = listOf(1, 4, 8, 16, 32, 64)
internal const val MaxThreads = 256

/** 预设 UA（key → UA）。版本基准与 GPUI 桌面端 / Web 一致。 */
internal val UaPresets: List<Pair<String, String>> = listOf(
    "chrome" to "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
    "firefox" to "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:147.0) Gecko/20100101 Firefox/147.0",
    "edge" to "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36 Edg/145.0.3800.70",
    "safari" to "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3.1 Safari/605.1.15",
)
internal const val UaDefault = "default"
internal const val UaCustom = "custom"

internal fun detectUaPreset(ua: String): String =
    if (ua.isEmpty()) UaDefault else UaPresets.firstOrNull { it.second == ua }?.first ?: UaCustom

internal fun uaPresetValue(key: String): String = UaPresets.firstOrNull { it.first == key }?.second.orEmpty()

/** 哈希校验算法（wire 字面量，无本地化），默认 `sha-256`。 */
internal val HashAlgorithms = listOf("md5", "sha-1", "sha-256", "sha-512")
internal const val DefaultHashAlgorithm = "sha-256"

internal fun checksumSpec(algorithm: String, hash: String): String {
    val h = hash.trim()
    return if (h.isEmpty()) "" else "$algorithm=$h"
}

/** 任务代理选择；wire 语义同桌面端 `ProxyChoice`。 */
internal enum class ProxyChoice { Follow, Direct, System, GlobalManual, Custom }

private const val ProxyDirect = "direct://"
private const val ProxySystem = "system://"

internal fun ProxyChoice.wire(manualUrl: String, customUrl: String): String = when (this) {
    ProxyChoice.Follow -> ""
    ProxyChoice.Direct -> ProxyDirect
    ProxyChoice.System -> ProxySystem
    ProxyChoice.GlobalManual -> manualUrl
    ProxyChoice.Custom -> customUrl.trim()
}

/** 由主机配置拼全局手动代理 URL：`type://[user[:pass]@]host:port`；host 空或端口非法 = 未配置（空串）。 */
internal fun manualProxyUrl(config: Map<String, String>): String {
    fun cfg(key: String) = config[key]?.trim().orEmpty()
    val host = cfg("proxy_host")
    val port = cfg("proxy_port").toIntOrNull() ?: 0
    if (host.isEmpty() || port <= 0) return ""
    val type = cfg("proxy_type").ifEmpty { "http" }
    val user = config["proxy_username"].orEmpty()
    val password = config["proxy_password"].orEmpty()
    return buildString {
        append(type).append("://")
        if (user.isNotEmpty()) {
            append(encodeComponent(user))
            if (password.isNotEmpty()) append(':').append(encodeComponent(password))
            append('@')
        }
        append(host).append(':').append(port)
    }
}

/** URI 组件编码：除 `A-Za-z0-9-_.!~*'()` 外全部按 UTF-8 百分号编码。 */
private fun encodeComponent(value: String): String {
    val sb = StringBuilder(value.length + 8)
    for (b in value.toByteArray(Charsets.UTF_8)) {
        val c = b.toInt() and 0xff
        if (c < 128 && (c.toChar().isLetterOrDigit() || c.toChar() in "-_.!~*'()")) {
            sb.append(c.toChar())
        } else {
            sb.append('%').append("0123456789ABCDEF"[c shr 4]).append("0123456789ABCDEF"[c and 15])
        }
    }
    return sb.toString()
}

/** 保存目录合法：留空（用主机默认）或绝对路径（posix `/…`、Windows `X:\…` / `\\…`）。 */
internal fun isValidSaveDir(dir: String): Boolean {
    val d = dir.trim()
    return d.isEmpty() || d.startsWith("/") || d.startsWith("\\\\") || Regex("^[A-Za-z]:[\\\\/]").containsMatchIn(d)
}
