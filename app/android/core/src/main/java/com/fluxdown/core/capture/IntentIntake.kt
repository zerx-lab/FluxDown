package com.fluxdown.core.capture

import com.fluxdown.core.json.JsonValue

/** 从 Android `Intent` 读出的原始内容，字段未经校验。 */
data class IntentContent(
    val action: String?,
    val data: String? = null,
    /** `EXTRA_TEXT` 在前，随后是 ClipData 里的文本。 */
    val texts: List<String> = emptyList(),
    /** `EXTRA_STREAM` 与 ClipData 里的地址：多为文件，也可能是链接。 */
    val streams: List<String> = emptyList(),
    /** [IntentIntake.EXTRA_KEYS] 中实际带有的字符串 extra。 */
    val extras: Map<String, String> = emptyMap(),
    /** 其他下载器约定的请求头（`extra_headers`）。 */
    val headers: Map<String, String> = emptyMap(),
    /** 有附加数据读不出来：链接照常处理，但可能缺少 Cookie 等，不能发给其他设备。 */
    val extrasLost: Boolean = false,
    /** 带有附加数据，不论认不认识。 */
    val hasExtras: Boolean = false,
)

/** 从 `extra_headers` 读出的请求头；[lost] 表示有内容读不懂。 */
data class HeaderExtras(val headers: Map<String, String> = emptyMap(), val lost: Boolean = false) {
    companion object {
        /** [items] 是交替排列的键与值。没有值的键跳过；键为空、落单或类型不对的那一项丢掉，并记为有丢失。 */
        fun of(items: List<Any?>): HeaderExtras {
            val headers = LinkedHashMap<String, String>()
            var lost = false
            for (index in items.indices step 2) {
                val name = items[index]
                val paired = index + 1 < items.size
                val value = items.getOrNull(index + 1)
                when {
                    name is String && name.isNotBlank() && value is String ->
                        if (headers.put(name, value).let { it != null && it != value }) lost = true
                    paired && value == null -> Unit
                    name != null && name != "" || value != null && value != "" -> lost = true
                }
            }
            return HeaderExtras(headers, lost)
        }
    }
}

sealed interface IntentRequest {
    /** [text] 是分享的原文；直接打开链接时为 null。 */
    data class Links(val downloads: List<ExternalDownload>, val text: String?) : IntentRequest

    /** 本机文件地址；是否为种子由读取方确认。 */
    data class Files(val uris: List<String>) : IntentRequest

    /** 没有可以下载的内容。 */
    data object Unrecognized : IntentRequest
}

/**
 * 外部唤起的内容识别。来源应用用的动作并不统一：分享类动作取文字，其余动作先看 `data`，再看文字，
 * 只要带有可下载链接就按下载请求处理。
 */
object IntentIntake {
    const val ACTION_MAIN = "android.intent.action.MAIN"
    const val ACTION_SEND = "android.intent.action.SEND"
    const val ACTION_SEND_MULTIPLE = "android.intent.action.SEND_MULTIPLE"

    /** X 浏览器等随 VIEW 附带的请求上下文；键名区分大小写。 */
    private const val USER_AGENT = "User-Agent"
    private const val COOKIE = "Cookie"
    private const val REFERER = "Referer"

    /** 浏览器扩展经 `intent:` 地址附带的上下文，同 `fluxDown/utils/android-intent.ts`。 */
    private const val FILE_NAME = "com.fluxdown.extra.FILE_NAME"
    private const val HLS_HINT = "com.fluxdown.extra.HLS_HINT"
    private const val SAVE_DIR = "com.fluxdown.extra.SAVE_DIR"
    private const val HEADERS = "com.fluxdown.extra.HEADERS"
    private const val ROUTING_HINTS = "com.fluxdown.extra.CAPTURE_ROUTING_HINTS"

    /** 1DM / ADM 约定的键：不少浏览器只认识这一套。 */
    private const val COMPAT_FILE_NAME = "extra_filename"
    private const val COMPAT_TITLE = "android.intent.extra.TITLE"
    private const val COMPAT_COOKIES = "extra_cookies"
    private const val COMPAT_REFERER = "extra_referer"
    private const val COMPAT_USER_AGENT = "extra_useragent"
    const val COMPAT_HEADERS = "extra_headers"

    /** 需要从 Intent 读取的字符串 extra。 */
    val EXTRA_KEYS: List<String> = listOf(
        USER_AGENT, COOKIE, REFERER, FILE_NAME, HLS_HINT, SAVE_DIR, HEADERS, ROUTING_HINTS,
        COMPAT_FILE_NAME, COMPAT_TITLE, COMPAT_COOKIES, COMPAT_REFERER, COMPAT_USER_AGENT,
    )

    /**
     * 只是打开应用，不是交来下载。其余动作即使认不出链接也按下载处理，由那边说明原因并留下诊断记录；
     * 没有动作时，什么都没带才算打开应用。
     */
    fun isLaunch(content: IntentContent): Boolean = when (content.action) {
        ACTION_MAIN -> parse(content) == IntentRequest.Unrecognized
        null -> content.data == null && content.texts.isEmpty() && content.streams.isEmpty() && !content.hasExtras
        else -> false
    }

    fun parse(content: IntentContent): IntentRequest {
        val shared = content.action == ACTION_SEND || content.action == ACTION_SEND_MULTIPLE
        if (!shared) {
            // 文件地址里也可能夹着网址，先按文件处理。
            if (isFile(content.data)) return IntentRequest.Files(listOf(content.data.orEmpty()))
            dataLink(content)?.let { return it }
        }
        fromTexts(content)?.let { return it }
        val files = content.streams.filter(::isFile).distinct()
        if (files.isNotEmpty()) return IntentRequest.Files(files)
        if (shared) dataLink(content)?.let { return it }
        return uriLinks(content) ?: IntentRequest.Unrecognized
    }

    /** 以 URI 形式传来的链接。只有一条时附加数据属于它；多条时说不清属于哪条。 */
    private fun uriLinks(content: IntentContent): IntentRequest.Links? {
        val uris = content.streams.filterNot(::isFile).distinct()
        if (uris.size == 1) return dataLink(content.copy(data = uris[0]))
        val request = fromText(uris.joinToString("\n")) ?: return null
        return withExtras(request, content, onlyLink = request.downloads.size == 1)
    }

    /**
     * 按类型判断剪贴板里会不会有文字或链接；没有就不读内容，免得系统弹出读取提示。
     * 复制的图片和文件除了自己的类型还带有 `text/uri-list`，只有单独出现时它才可能是链接。
     */
    fun clipMayHaveText(mimeTypes: List<String>): Boolean {
        val (uris, others) = mimeTypes.partition { it.equals("text/uri-list", ignoreCase = true) }
        return if (others.isEmpty()) uris.isNotEmpty() else others.any { it.startsWith("text/", ignoreCase = true) }
    }

    /** 剪贴板一项的文字；没有文字时取以 URI 形式复制的链接，不取文件地址。 */
    fun clipText(text: String?, uri: String?): String? =
        text?.takeIf(String::isNotBlank) ?: uri?.takeUnless { it.isBlank() || isFile(it) }

    private fun dataLink(content: IntentContent): IntentRequest.Links? =
        fromData(content).takeIf { it.isNotEmpty() }?.let { IntentRequest.Links(it, text = null) }

    /** 一段文字里的全部链接；没有链接时返回 null。 */
    fun fromText(text: String?): IntentRequest.Links? {
        val read = ExternalIntake.readText(text)
        if (text == null || read.urls.isEmpty()) return null
        return IntentRequest.Links(read.urls.map { ExternalDownload(it, incomplete = read.incomplete) }, text)
    }

    private fun fromTexts(content: IntentContent): IntentRequest.Links? {
        val request = content.texts.firstNotNullOfOrNull(::fromText) ?: return null
        return withExtras(request, content, onlyLink = content.texts.flatMap(ExternalIntake::extractUrls).distinct().size == 1)
    }

    /** 只有一条链接时随附的 Cookie、请求头等属于它；多条时说不清属于哪条，不带，并标记为缺少上下文。 */
    private fun withExtras(request: IntentRequest.Links, content: IntentContent, onlyLink: Boolean): IntentRequest.Links {
        // 分享时的 `TITLE` 是分享内容的标题，不是文件名。
        val own = content.copy(extras = content.extras - COMPAT_TITLE)
        if (own.extras.values.all(String::isBlank) && own.headers.isEmpty() && !own.extrasLost) return request
        return request.copy(
            downloads = request.downloads.flatMap { link ->
                if (onlyLink) fromData(own.copy(data = link.url)).map { it.copy(incomplete = link.incomplete) }
                else listOf(link.copy(contextUnknown = true))
            },
        )
    }

    private fun fromData(content: IntentContent): List<ExternalDownload> {
        val extras = content.extras
        return ExternalIntake.fromView(
            data = content.data,
            userAgent = extras[USER_AGENT] ?: extras[COMPAT_USER_AGENT],
            cookie = extras[COOKIE] ?: extras[COMPAT_COOKIES],
            referer = extras[REFERER] ?: extras[COMPAT_REFERER],
            fileName = extras[FILE_NAME] ?: extras[COMPAT_FILE_NAME] ?: extras[COMPAT_TITLE]?.takeIf(::looksLikeFileName),
            headersJson = extras[HEADERS] ?: content.headers.takeIf { it.isNotEmpty() }?.let { JsonValue.from(it).toJson() },
            hlsHint = extras[HLS_HINT],
            routingHintsJson = extras[ROUTING_HINTS],
            saveDir = extras[SAVE_DIR],
        ).map { if (content.extrasLost) it.copy(contextUnknown = true) else it }
    }

    /** `TITLE` 也可能是网页标题，只有带扩展名时才当作文件名。 */
    private fun looksLikeFileName(title: String): Boolean = FILE_NAME_PATTERN.matches(title.trim())

    private fun isFile(uri: String?): Boolean =
        uri != null && (uri.startsWith("content://", ignoreCase = true) || uri.startsWith("file://", ignoreCase = true))

    private val FILE_NAME_PATTERN = Regex("""[^/\\\n]+\.[A-Za-z0-9]{1,8}""")
}
