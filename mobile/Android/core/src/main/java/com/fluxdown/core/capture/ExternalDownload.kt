package com.fluxdown.core.capture

import com.fluxdown.core.format.UrlText
import com.fluxdown.core.host.CreateTaskRequest
import com.fluxdown.core.protocol.CategoryRules
import com.fluxdown.core.protocol.CustomCategoryDto
import com.fluxdown.core.protocol.Json
import com.fluxdown.core.protocol.JsonValue
import com.fluxdown.core.protocol.boolOrNull
import com.fluxdown.core.protocol.jsonObject
import com.fluxdown.core.protocol.jsonObjectOmitNulls
import com.fluxdown.core.protocol.objOrNull
import com.fluxdown.core.protocol.preferences
import com.fluxdown.core.protocol.stringOrNull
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
    val hasUnusableRoutingContext: Boolean = false,
    val routingTargetId: String? = null,
    val routingDispatchFailed: Boolean = false,
    val pageReferrerHint: Boolean = false,
    val fallbackUserAgentHint: Boolean = false,
    val contextUnknown: Boolean = false,
) {
    /**
     * 命中分类（且该分类配置了目录）的保存目录，规则同 agent `capture.rs::with_category_dir`：
     * 外部唤起不指定目录时按文件名 / 链接路径末段归类；无命中 / 未配置目录返回 null。
     */
    fun categorySaveDir(state: HostState): String? =
        CategoryRules.saveDirFor(CustomCategoryDto.fromPreference(state.preferences[CustomCategoryDto.PREFERENCE_KEY]), fileName, url)
            ?.trim()
            ?.takeIf { it.isNotEmpty() }
}

/**
 * Intent 载荷 → [ExternalDownload]。只接收原始字符串（Android `Intent` 的读取在 `:app`）；
 * 本机沿用有界解析；任何丢失或有歧义的请求上下文都不能下发到其他设备。
 */
object ExternalIntake {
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
    /** 首个可下载链接：magnet / ed2k / http(s) / ftp（空白含 Unicode 空格）。 */
    private val urlPattern = Regex(
        """(magnet:\?[^\s\p{Z}\uFEFF]+|ed2k://[^\s\p{Z}\uFEFF]+|(?:https?|ftp)://[^\s\p{Z}\uFEFF]+)""",
        RegexOption.IGNORE_CASE,
    )

    /** 分享文本（`EXTRA_TEXT` / ClipData）：提取其中首个链接（允许夹带描述文字）；无链接返回 null。 */
    fun fromSharedText(text: String?): ExternalDownload? =
        normalize(text, "", "", "", emptyMap(), requireExactUrl = false)

    /**
     * VIEW 的 data：`fluxdown://download?url=…&filename=…&cookies=…&referrer=…&headers=<JSON>` 走协议解析；
     * 其余（http(s) 直链 / magnet / ed2k）原样作为链接，X 浏览器等经 extra 附带的 [userAgent] / [cookie] /
     * [referer] 随之带上；浏览器扩展的 Android Intent 另带建议文件名 [fileName]、[saveDir]、媒体标记
     * [hlsHint]、路由线索 [routingHintsJson] 与完整请求头 [headersJson]（[userAgent] 只在请求头里没有时补上）。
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
    ): ExternalDownload? {
        val raw = data?.trim().orEmpty()
        if (raw.isEmpty()) return null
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
        val request = normalize(
            raw, fileName.orEmpty(), cookie.orEmpty(), referer.orEmpty(), headers,
            saveDir = saveDir,
            lossy = lossyHeaders || lossyUa || (routingHintsJson != null && !validHints) ||
                (hlsHint != null && hlsHint != "0" && hlsHint != "1"),
        ) ?: return null
        return request.copy(
            // 捕获证据只对完整的原始 HTTP(S) 地址有效，不能转给提取或截短后的链接。
            hlsHint = hlsHint == "1" && request.url == raw &&
                (raw.startsWith("https://", true) || raw.startsWith("http://", true)),
            // A failed browser Cookie lookup is not a damaged payload. Keep local editing available.
            contextUnknown = validHints && hints?.get("contextUnknown").boolOrNull == true,
            pageReferrerHint = validHints && hints?.get("pageReferrer").boolOrNull == true,
            fallbackUserAgentHint = validHints && headerUa != null && hints?.get("fallbackUserAgent").boolOrNull == true,
        )
    }

    /** 从文本中提取首个可下载链接；无匹配返回 null。 */
    fun extractUrl(raw: String?): String? {
        val text = raw?.trim().orEmpty()
        if (text.isEmpty()) return null
        return urlPattern.find(text)?.value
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

    /** `fluxdown://download?…`：主机必须是 `download`，`url` 必填。 */
    private fun fromProtocol(raw: String, hasViewExtras: Boolean): ExternalDownload? {
        val rest = raw.substring(PROTOCOL_PREFIX.length)
        val authorityEnd = rest.indexOfFirst { it == '/' || it == '?' || it == '#' }.let { if (it < 0) rest.length else it }
        val authority = rest.substring(0, authorityEnd)
        val host = authority.substringAfterLast('@').substringBefore(':')
        if (!host.equals("download", ignoreCase = true)) return null
        val suffix = rest.substring(authorityEnd)
        val path = suffix.substringBefore('?').substringBefore('#')
        val query = suffix.substringBefore('#').substringAfter('?', "")
        var duplicate = false
        val params = UrlText.queryParameters(query) { duplicate = true }
        val (headers, lossyHeaders) = decodeHeaderEnvelope(params["headers"])
        val autoStart = params["autoStart"]
        return normalize(
            text = params["url"],
            fileName = params["filename"].orEmpty(),
            cookies = params["cookies"].orEmpty(),
            referrer = params["referrer"].orEmpty(),
            headers = headers,
            saveDir = params["saveDir"] ?: params["dir"],
            lossy = hasViewExtras || lossyHeaders || duplicate || '#' in suffix ||
                !authority.equals("download", ignoreCase = true) || (path.isNotEmpty() && path != "/") ||
                (autoStart != null && autoStart != "0" && autoStart != "1") ||
                ("saveDir" in params && "dir" in params) || params.keys.any { it !in ROUTING_FIELDS },
        )?.copy(autoStart = autoStart?.let { it == "1" })
    }

    private fun normalize(
        text: String?,
        fileName: String,
        cookies: String,
        referrer: String,
        headers: Map<String, String>,
        saveDir: String? = null,
        lossy: Boolean = false,
        requireExactUrl: Boolean = true,
    ): ExternalDownload? {
        val url = extractUrl(text) ?: return null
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
            hasUnusableRoutingContext = lossy || (requireExactUrl && url != text?.trim()) ||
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

        /** 不满足静默策略，或算不出保存目录（应退回确认弹层）时返回 null。 */
        fun plan(download: ExternalDownload, state: HostState): SilentCapture? {
            val prefs = state.preferences
            if (!prefs.bool(SILENT_PREF, false) || download.autoStart == false ||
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
                ),
            )
        }
    }
}
