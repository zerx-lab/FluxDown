package com.fluxdown.core.browser

import com.fluxdown.core.files.FileMime
import com.fluxdown.core.format.UrlText

enum class ResourceKind(val wire: String) {
    Video("video"), Audio("audio"), Hls("hls"), Dash("dash"), File("file");

    companion object {
        private val VIDEO = setOf("mp4", "m4v", "webm", "mkv", "mov", "flv", "avi", "3gp", "wmv", "mpg", "mpeg", "ogv")
        private val AUDIO = setOf("mp3", "m4a", "aac", "flac", "ogg", "oga", "opus", "wav", "wma")
        private val FILE = setOf(
            "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "dmg", "exe", "msi", "apk", "xapk", "apks",
            "pdf", "epub", "mobi", "azw3", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "torrent",
        )
        private val HLS_MIMES = setOf(
            "application/vnd.apple.mpegurl", "application/x-mpegurl", "application/mpegurl", "audio/mpegurl",
            "audio/x-mpegurl", "video/mpegurl", "video/x-mpegurl", "application/octet-stream-m3u8",
        )

        /** 流媒体的分片：单独下载没有意义。 */
        private val SEGMENT_MIMES = setOf("video/mp2t", "video/iso.segment", "audio/iso.segment")
        private val GENERIC_MIMES = setOf("application/octet-stream", "binary/octet-stream", "application/x-download")

        /** 不是可下载的音视频或文件时为 null。响应类型明确时以它为准，否则看扩展名。 */
        fun of(url: String, mime: String?): ResourceKind? = when {
            mime == null || mime in GENERIC_MIMES -> ofExtension(url)
            mime in HLS_MIMES -> Hls
            mime == "application/dash+xml" -> Dash
            mime in SEGMENT_MIMES -> null
            mime.startsWith("video/") -> Video.takeUnless { isSegment(url) }
            mime.startsWith("audio/") -> Audio.takeUnless { isSegment(url) }
            mime.startsWith("text/") || mime.startsWith("image/") || mime.startsWith("font/") -> null
            else -> ofExtension(url)?.takeIf { it == File }
        }

        private fun ofExtension(url: String): ResourceKind? = when (extensionOf(url)) {
            "m3u8", "m3u" -> Hls
            "mpd" -> Dash
            in VIDEO -> Video
            in AUDIO -> Audio
            in FILE -> File
            else -> null
        }

        /** 网页标题常常没有扩展名：从地址补上，按扩展名选设备的规则才能命中。播放清单的扩展名不是成品的。 */
        fun completeName(name: String, url: String): String {
            if (FileMime.extensionOf(name).isSaved()) return name
            val extension = extensionOf(url)?.takeIf { it.isSaved() } ?: return name
            return "$name.$extension"
        }

        private fun String?.isSaved() = this in VIDEO || this in AUDIO || this in FILE

        private fun isSegment(url: String) = extensionOf(url) in setOf("ts", "m4s", "m4f", "cmfv", "cmfa")

        private fun extensionOf(url: String): String? =
            UrlText.lastPathSegment(url)?.let(UrlText::percentDecode)?.let(FileMime::extensionOf)
    }
}

/** 播放清单：地址指向的只是清单，不是内容本身。 */
internal val ResourceKind.isManifest get() = this == ResourceKind.Hls || this == ResourceKind.Dash

/** 网页里发现的一个可下载资源（契约 §3.11）；[referer] 只在外壳里用。 */
data class BrowserResource(
    val id: String,
    val url: String,
    val kind: ResourceKind,
    val name: String? = null,
    val mime: String? = null,
    val size: Long? = null,
    val width: Int? = null,
    val height: Int? = null,
    val durationMs: Long? = null,
    val protected: Boolean = false,
    val referer: String? = null,
) {
    fun toWire(): Map<String, Any?> = mapOf(
        "id" to id, "url" to url, "kind" to kind.wire, "name" to name, "mime" to mime, "size" to size,
        "width" to width, "height" to height, "durationMs" to durationMs, "protected" to protected,
    )
}

/** 对一个地址的一次观察；没有观察到的字段为 null。 */
data class Observation(
    val url: String,
    val kind: ResourceKind,
    val mime: String? = null,
    val size: Long? = null,
    val width: Int? = null,
    val height: Int? = null,
    val durationMs: Long? = null,
    val protected: Boolean = false,
    val referer: String? = null,
)

/** 交给界面的一批变化。[reset] 时 [added] 是全部；否则 id 已有的表示更新。 */
data class ResourceBatch(val reset: Boolean, val added: List<BrowserResource>) {
    fun toWire(): Map<String, Any?> = mapOf("reset" to reset, "added" to added.map { it.toWire() })
}

/**
 * 当前网页发现的资源。同一个视频会以请求、响应、播放元素多种途径出现，这里合并成一项；
 * 播放清单的子清单与分片不单独列出。非线程安全。
 */
class PageResources {
    /** [variant] 见 [variantOf]。 */
    private class Item(var resource: BrowserResource, val variant: String)

    private val items = LinkedHashMap<String, Item>()

    /** 同一地址只有签名不同的几项里，最新一项的键。 */
    private val newest = HashMap<String, String>()
    private val changed = LinkedHashSet<String>()

    /** 已知播放清单引用的子清单，以及分片所在的目录。 */
    private val children = HashSet<String>()
    private val segmentDirs = HashSet<String>()
    private var stale = false
    private var nextId = 1

    /** 换了网页：之前的全部作废。 */
    fun clear() {
        items.clear()
        newest.clear()
        changed.clear()
        children.clear()
        segmentDirs.clear()
        stale = true
    }

    fun observe(seen: Observation) {
        val key = keyOf(seen.url)
        if (isPart(key, seen.kind)) return
        val item = items[key]
        if (item == null) {
            val variant = variantOf(key)
            if (items.size >= MAX_ITEMS && !evictFor(variant)) return
            val resource = BrowserResource(
                "r${nextId++}", seen.url, seen.kind, nameOf(seen), seen.mime, seen.size, seen.width, seen.height,
                seen.durationMs, seen.protected, seen.referer,
            )
            items[key] = Item(resource, variant)
            newest[variant] = key
            changed += key
            return
        }
        val known = item.resource
        val merged = known.copy(
            // 清单的结论来自正文，比扩展名可靠。
            kind = if (seen.kind.isManifest) seen.kind else known.kind,
            name = if (seen.kind.isManifest) null else known.name ?: nameOf(seen),
            mime = known.mime ?: seen.mime,
            size = known.size ?: seen.size,
            width = seen.width ?: known.width,
            height = seen.height ?: known.height,
            durationMs = seen.durationMs ?: known.durationMs,
            protected = known.protected || seen.protected,
            referer = known.referer ?: seen.referer,
        )
        if (merged != known) {
            item.resource = merged
            changed += key
        }
    }

    /**
     * 名额已满：淘汰价值最低的一项，给 [incoming] 这个新地址让位；价值相同时淘汰最早发现的。
     * 界面按 id 合并并且自己也有上限，不通知它。@return 是否让出了位置。
     */
    private fun evictFor(incoming: String): Boolean {
        var victim: String? = null
        var lowestRank = Int.MAX_VALUE
        var lowestWeight = Long.MAX_VALUE
        for ((key, item) in items) {
            val resource = item.resource
            val weight = weightOf(resource)
            if (resource.kind.isManifest || (weight != null && weight >= LARGE)) continue
            val rank = when {
                item.variant == incoming || newest[item.variant] != key -> 0
                resource.kind == ResourceKind.File -> 3
                // 正片刚出现时也不知道大小，排在已知的小片段之后。
                weight == null -> 2
                else -> 1
            }
            val order = if (rank == 0) 0 else weight ?: 0
            if (rank < lowestRank || (rank == lowestRank && order < lowestWeight)) {
                victim = key
                lowestRank = rank
                lowestWeight = order
            }
        }
        val key = victim ?: return false
        items.remove(key)?.let { newest.remove(it.variant, key) }
        changed -= key
        return true
    }

    /** 一份播放清单引用的子清单与分片目录：已经列出的收回，之后的不再列出。 */
    fun link(manifest: String, childUrls: List<String>, dirs: List<String>) {
        val own = keyOf(manifest)
        childUrls.forEach { url -> keyOf(url).takeIf { it != own && children.size < MAX_LINKS }?.let(children::add) }
        dirs.forEach { if (segmentDirs.size < MAX_LINKS) segmentDirs += it }
        if (items.entries.removeAll { (key, item) -> isPart(key, item.resource.kind) }) stale = true
    }

    fun find(url: String): BrowserResource? = items[keyOf(url)]?.resource

    /** 上次取走之后的变化；没有时为 null。 */
    fun take(): ResourceBatch? {
        val batch = when {
            stale -> ResourceBatch(reset = true, items.values.map { it.resource })
            changed.isNotEmpty() -> ResourceBatch(reset = false, changed.mapNotNull { items[it]?.resource })
            else -> null
        }
        stale = false
        changed.clear()
        return batch
    }

    /** 界面重新创建：下次交出全部。 */
    fun invalidate() {
        stale = true
    }

    private fun isPart(key: String, kind: ResourceKind): Boolean =
        key in children || (!kind.isManifest && kind != ResourceKind.File && directoryOf(key) in segmentDirs)

    /** 清单的文件名几乎都是 index.m3u8 一类，没有意义，由界面用网页标题。 */
    private fun nameOf(seen: Observation): String? {
        if (seen.kind.isManifest) return null
        val segment = UrlText.lastPathSegment(seen.url) ?: return null
        return UrlText.percentDecode(segment).filterNot { it.isISOControl() || it == '/' || it == '\\' }
            .trim().take(MAX_NAME).ifEmpty { null }
    }

    companion object {
        const val MAX_ITEMS = 1_000
        private const val MAX_LINKS = 2_000
        private const val MAX_NAME = 255

        /** 不小于它的是正片或大文件，不淘汰。 */
        private const val LARGE = 10L * 1024 * 1024

        /** 不知道大小时按时长估计；一分钟以上的都算正片。 */
        private const val BYTES_PER_MS = LARGE / 60_000 + 1

        /** 播放器分段取同一个文件，或低延迟直播更新清单时，每次都变的参数。 */
        private val VOLATILE = setOf("range", "bytestart", "byteend", "rn", "rbuf", "_hls_msn", "_hls_part", "_hls_skip")

        /** 每次请求都会变的签名与有效期；与界面 `family.ts` 的 `SIGNATURE_PARAM` 一致。 */
        private val SIGNATURE = Regex(
            ".*(?:token|sign|signature|secret|expires?|nonce|policy|deadline)|sig|upsig|auth|auth_?key|hash|hmac|key-pair-id|" +
                "x-amz-.*|hdnts|hdnea|exp|(?:ws|tx)time",
            RegexOption.IGNORE_CASE,
        )

        /** 大小，不知道时按时长估计，都没有时为 null。分段取文件时报告的是一段的大小，不算数。 */
        private fun weightOf(resource: BrowserResource): Long? {
            val size = resource.size?.takeIf { keyOf(resource.url) == resource.url.substringBefore('#') }
            val played = resource.durationMs?.let { it * BYTES_PER_MS }
            return if (size != null && played != null) maxOf(size, played) else size ?: played
        }

        /** 去掉签名后的地址，相同的是同一个文件。播放接口的地址里只有令牌时，令牌就是内容的编号，不能去掉。 */
        private fun variantOf(key: String): String {
            val start = key.indexOf('?')
            if (start < 0) return key
            val params = key.substring(start + 1).split('&')
            val lasting = params.filterNot { SIGNATURE.matches(it.substringBefore('=')) }
            if (lasting.size == params.size || (lasting.isEmpty() && ResourceKind.of(key, null) == null)) return key
            return key.substring(0, start + 1) + lasting.joinToString("&")
        }

        internal fun keyOf(url: String): String {
            val base = url.substringBefore('#')
            val start = base.indexOf('?')
            if (start < 0) return base
            val query = base.substring(start + 1)
            if (VOLATILE.none { query.contains("$it=", ignoreCase = true) }) return base
            val kept = query.split('&').filterNot { it.substringBefore('=').lowercase() in VOLATILE }
            return if (kept.isEmpty()) base.substring(0, start) else base.substring(0, start + 1) + kept.joinToString("&")
        }

        private fun directoryOf(key: String): String = key.substringBefore('?').substringBeforeLast('/') + "/"
    }
}
