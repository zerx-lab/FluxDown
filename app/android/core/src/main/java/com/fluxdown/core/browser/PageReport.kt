package com.fluxdown.core.browser

import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.longOrNull
import com.fluxdown.core.json.strOrNull
import com.fluxdown.core.json.strings

/**
 * 注入脚本（`app/scripts/sniffer/main.ts`）发来的一条消息。脚本与网页在同一个环境里运行，网页可以伪造任何内容：
 * 这里只认得出形状、长度与取值都合理的字段，得到的也只是候选资源。
 */
sealed interface PageReport {
    data class Resource(val seen: Observation) : PageReport

    data class Playlist(val seen: Observation, val children: List<String>, val segmentDirs: List<String>) : PageReport

    /** 单页应用换了页面，没有重新加载文档。 */
    data object PageChanged : PageReport

    /** 长按落在正在播放的音视频上。 */
    data class MediaPressed(val url: String) : PageReport

    /** 点了带 `download` 的链接；服务器没有给出文件名时用 [name]。 */
    data class Named(val url: String, val name: String) : PageReport

    /**
     * 用 POST 提交了表单。[body] 是 urlencoded 的内容；带文件、用其他编码或太长时为 null，要由 [origin] 的那个网页
     * 自己再提交一次。
     */
    data class Form(val url: String, val body: String?, val origin: String) : PageReport

    companion object {
        const val MAX_LENGTH = 64 * 1024
        private const val MAX_LINKS = 128
        private const val MAX_PIXELS = 16_384L
        private const val MAX_SIZE = 1L shl 50
        private const val MAX_DURATION_MS = 7L * 24 * 3_600_000
        private val MIME = Regex("[a-z0-9!#$&^_.+-]{1,64}/[a-z0-9!#$&^_.+-]{1,64}")

        /** [origin] 是 WebView 给出的发送方来源；[pageUrl] 是地址栏里的网页。不可用时为 null。 */
        fun parse(text: String?, origin: String, isMainFrame: Boolean, pageUrl: String?): PageReport? {
            if (text == null || text.length > MAX_LENGTH || !BrowserLinks.isHttp(origin)) return null
            val json = Json.parseOrNull(text) as? JsonValue.Obj ?: return null
            // 内嵌播放器的来源页就是它自己；跨源请求默认也只带来源。
            val referer = if (isMainFrame && pageUrl != null) pageUrl else BrowserLinks.originOf(origin)?.plus("/")
            return when (json.strOrNull("t")) {
                "resource" -> {
                    val url = json.web("url") ?: return null
                    val mime = json.mime()
                    val kind = ResourceKind.of(url, mime) ?: return null
                    Resource(json.observe(url, kind, mime, referer))
                }
                "media" -> {
                    val url = json.web("url") ?: return null
                    val kind = when (json.strOrNull("kind")) {
                        "video" -> ResourceKind.Video
                        "audio" -> ResourceKind.Audio
                        else -> return null
                    }
                    // 播放元素也可以直接播放清单。
                    Resource(json.observe(url, ResourceKind.of(url, null) ?: kind, null, referer))
                }
                "hls" -> {
                    val url = json.web("url") ?: return null
                    Playlist(json.observe(url, ResourceKind.Hls, null, referer), json.webList("children"), json.webList("segmentDirs"))
                }
                "dash" -> {
                    val url = json.web("url") ?: return null
                    Playlist(json.observe(url, ResourceKind.Dash, null, referer), emptyList(), json.webList("segmentDirs"))
                }
                "page" -> PageChanged.takeIf { isMainFrame }
                "press" -> json.web("url")?.let(::MediaPressed)
                "name" -> {
                    val name = json.strOrNull("name")?.takeIf { it.isNotBlank() && it.length <= ExternalIntake.MAX_NAME_LEN } ?: return null
                    Named(json.web("url") ?: return null, name)
                }
                "form" -> Form(
                    json.web("url") ?: return null, json.strOrNull("body"), BrowserLinks.originOf(origin) ?: return null,
                )
                else -> null
            }
        }

        private fun JsonValue.observe(url: String, kind: ResourceKind, mime: String?, referer: String?) = Observation(
            url, kind, mime,
            size = longOrNull("size")?.takeIf { it in 1..MAX_SIZE },
            width = longOrNull("width")?.takeIf { it in 1..MAX_PIXELS }?.toInt(),
            height = longOrNull("height")?.takeIf { it in 1..MAX_PIXELS }?.toInt(),
            durationMs = longOrNull("durationMs")?.takeIf { it in 1..MAX_DURATION_MS },
            protected = bool("protected"),
            referer = referer,
        )

        private fun JsonValue.mime(): String? =
            strOrNull("mime")?.substringBefore(';')?.trim()?.lowercase()?.takeIf(MIME::matches)

        private fun JsonValue.web(key: String): String? = strOrNull(key)?.takeIf(::isResourceUrl)

        private fun JsonValue.webList(key: String): List<String> = strings(key).take(MAX_LINKS).filter(::isResourceUrl)

        private fun isResourceUrl(url: String) = BrowserLinks.isWebPage(url) && url.none { it.isWhitespace() }
    }
}
