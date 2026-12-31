package com.fluxdown.core.browser

import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.isNull
import com.fluxdown.core.json.list
import com.fluxdown.core.json.longOrNull
import com.fluxdown.core.json.strOrNull
import com.fluxdown.core.json.strings

/**
 * 注入脚本（`app/scripts/sniffer`）发来的一条消息。脚本与网页在同一个环境里运行，网页可以伪造任何内容：
 * 这里只认得出形状、长度与取值都合理的字段，得到的也只是候选资源。
 */
sealed interface PageReport {
    data class Resource(val seen: Observation) : PageReport

    data class Playlist(val seen: Observation, val children: List<String>, val segmentDirs: List<String>) : PageReport

    /** 单页应用换了页面，没有重新加载文档。 */
    data object PageChanged : PageReport

    /** 长按落在正在播放的音视频上。 */
    data class MediaPressed(val url: String) : PageReport

    /** 点了带 `download` 的链接；服务器没有给出文件名时用 [name]，链接上没写时是空串。 */
    data class Named(val url: String, val name: String) : PageReport

    /**
     * 用 POST 提交了表单。[body] 是 urlencoded 的内容；带文件、用其他编码或太长时为 null，要由 [origin] 的那个网页
     * 自己再提交一次。
     */
    data class Form(val url: String, val body: String?, val origin: String) : PageReport

    /** 音视频分开的整文件，一项是一种画质；相互之间用 [Observation.group] 归在一起。 */
    data class Tracks(val seen: List<Observation>) : PageReport

    /** 发送方本源注册的 Service Worker 作用域。 */
    data class Worker(val scope: String) : PageReport

    /** 点了视频上的下载按钮；[urls] 是这个视频正在用的地址，认不出时为空。 */
    data class Tapped(val urls: List<String>) : PageReport

    companion object {
        const val MAX_LENGTH = 64 * 1024
        private const val MAX_LINKS = 128
        private const val MAX_TRACKS = 32
        private const val MAX_TAPPED = 8
        private const val MAX_GROUP = 128
        private const val MAX_TITLE = 256
        private const val MAX_PIXELS = 16_384L
        private const val MAX_SIZE = 1L shl 50
        private const val MAX_DURATION_MS = 7L * 24 * 3_600_000
        private val MIME = Regex("[a-z0-9!#$&^_.+-]{1,64}/[a-z0-9!#$&^_.+-]{1,64}")

        /** [origin] 是 WebView 给出的发送方来源；[pageUrl] 是地址栏里的网页。不可用时为 null。 */
        fun parse(text: String?, origin: String, isMainFrame: Boolean, pageUrl: String?): PageReport? {
            if (text == null || text.length > MAX_LENGTH) return null
            val source = BrowserLinks.originOf(origin) ?: return null
            val sender = Sender(source, isMainFrame)
            val json = Json.parseOrNull(text) as? JsonValue.Obj ?: return null
            // 内嵌播放器的来源页就是它自己；跨源请求默认也只带来源。
            val referer = if (isMainFrame && pageUrl != null) pageUrl else "$source/"
            return when (json.strOrNull("t")) {
                "resource" -> {
                    val url = json.web("url") ?: return null
                    val mime = json.mime()
                    // 规则明确给出的资源，认不出类型也按文件收下。
                    val rule = json.bool("rule")
                    val kind = ResourceKind.of(url, mime) ?: ResourceKind.File.takeIf { rule } ?: return null
                    Resource(json.observe(url, kind, mime, referer, sender).copy(title = json.title(), whole = rule))
                }
                "tracks" -> {
                    val group = json.strOrNull("group")
                        ?.takeIf { it.isNotEmpty() && it.length <= MAX_GROUP && it.none(Char::isISOControl) } ?: return null
                    val duration = json.longOrNull("durationMs")?.takeIf { it in 1..MAX_DURATION_MS }
                    val tracks = json.list("items").take(MAX_TRACKS).mapNotNull { it.track(group, duration, referer, sender) }
                    Tracks(tracks.ifEmpty { return null })
                }
                "sw" -> {
                    val scope = json.strOrNull("scope") ?: return null
                    Worker(ServiceWorkers.scopeOf(scope, origin) ?: return null)
                }
                "tap" -> Tapped(json.strings("urls").take(MAX_TAPPED).filter(::isResourceUrl))
                "media" -> {
                    val url = json.web("url") ?: return null
                    val kind = when (json.strOrNull("kind")) {
                        "video" -> ResourceKind.Video
                        "audio" -> ResourceKind.Audio
                        else -> return null
                    }
                    // 播放元素也可以直接播放清单。
                    val played = ResourceKind.of(url, null) ?: kind
                    Resource(json.observe(url, played, null, referer, sender).copy(ownAudio = kind == ResourceKind.Audio))
                }
                "hls" -> {
                    val url = json.web("url") ?: return null
                    Playlist(
                        json.observe(url, ResourceKind.Hls, null, referer, sender),
                        json.webList("children"), json.webList("segmentDirs"),
                    )
                }
                "dash" -> {
                    val url = json.web("url") ?: return null
                    Playlist(json.observe(url, ResourceKind.Dash, null, referer, sender), emptyList(), json.webList("segmentDirs"))
                }
                "page" -> PageChanged.takeIf { isMainFrame }
                "press" -> json.web("url")?.let(::MediaPressed)
                "name" -> {
                    val name = json.strOrNull("name")?.takeIf { it.length <= ExternalIntake.MAX_NAME_LEN } ?: return null
                    Named(json.web("url") ?: return null, name.trim())
                }
                "form" -> Form(json.web("url") ?: return null, json.strOrNull("body"), source)
                else -> null
            }
        }

        /** 插件脚本交给界面、界面再加进本页的音视频（组件命令 `addMedia`）；按规则明确给出的资源处理。 */
        fun listed(url: String?, title: String?, mime: String?): Observation? {
            val address = url?.takeIf(::isResourceUrl) ?: return null
            val type = mime?.let(::mimeOf)
            return Observation(
                address, ResourceKind.of(address, type) ?: ResourceKind.File, type,
                title = title?.let(::titleOf), whole = true,
            )
        }

        private fun JsonValue.track(group: String, durationMs: Long?, referer: String?, sender: Sender): Observation? {
            if (this !is JsonValue.Obj) return null
            val url = web("url") ?: return null
            // 带了音轨却不可用时丢掉整项：只下画面得到的是没有声音的视频。
            val audio = if (this["audioUrl"].isNull) null else web("audioUrl") ?: return null
            val soundOnly = audio == null && strOrNull("kind") == "audio"
            return observe(url, if (soundOnly) ResourceKind.Audio else ResourceKind.Video, mime(), referer, sender)
                .copy(durationMs = durationMs, audioUrl = audio, group = group, ownAudio = soundOnly, whole = true)
        }

        private fun JsonValue.observe(
            url: String, kind: ResourceKind, mime: String?, referer: String?, sender: Sender,
        ) = Observation(
            url, kind, mime, sender = sender,
            size = longOrNull("size")?.takeIf { it in 1..MAX_SIZE },
            width = longOrNull("width")?.takeIf { it in 1..MAX_PIXELS }?.toInt(),
            height = longOrNull("height")?.takeIf { it in 1..MAX_PIXELS }?.toInt(),
            durationMs = longOrNull("durationMs")?.takeIf { it in 1..MAX_DURATION_MS },
            protected = bool("protected"),
            referer = referer,
        )

        private fun JsonValue.mime(): String? = strOrNull("mime")?.let(::mimeOf)

        private fun mimeOf(text: String): String? = text.substringBefore(';').trim().lowercase().takeIf(MIME::matches)

        private fun JsonValue.title(): String? = strOrNull("title")?.let(::titleOf)

        private fun titleOf(text: String): String? =
            text.takeIf { it.length <= MAX_TITLE }?.filterNot { it.isISOControl() }?.trim()?.ifEmpty { null }

        private fun JsonValue.web(key: String): String? = strOrNull(key)?.takeIf(::isResourceUrl)

        private fun JsonValue.webList(key: String): List<String> = strings(key).take(MAX_LINKS).filter(::isResourceUrl)

        private fun isResourceUrl(url: String) = BrowserLinks.isWebPage(url) && url.none { it.isWhitespace() }
    }
}
