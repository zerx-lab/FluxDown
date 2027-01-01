package com.fluxdown.core.browser

import com.fluxdown.core.files.FileMime
import com.fluxdown.core.format.UrlText
import java.util.concurrent.atomic.AtomicLong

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
    /** 声音在另一个文件里：两个一起下载，合成一个。 */
    val audioUrl: String? = null,
    /** 相同的是同一个视频的几种画质。 */
    val group: String? = null,
    /** 主框架脚本见过它，且没有把它当别的条目的音轨：内嵌框架指认它是音轨时界面不收起它。 */
    val standalone: Boolean = false,
) {
    fun toWire(): Map<String, Any?> = mapOf(
        "id" to id, "url" to url, "kind" to kind.wire, "name" to name, "mime" to mime, "size" to size,
        "width" to width, "height" to height, "durationMs" to durationMs, "protected" to protected,
        "audioUrl" to audioUrl, "group" to group, "standalone" to standalone,
    )
}

/**
 * 上报一条观察的脚本所在的框架，由外壳从监听器回调认定，不取消息内容。广告框架也能上报任意地址，
 * 已经写下的音轨、名称与分组只有主框架或写下它的那个来源能改。
 */
data class Sender(val origin: String, val mainFrame: Boolean) {
    /** 能不能改 [owner] 写下的内容；null 是还没有人写过。 */
    fun mayOverride(owner: Sender?): Boolean = owner == null || mainFrame || origin == owner.origin

    /** 是顶层网页的脚本亲自说的；外壳看到的请求分不出框架，不算。 */
    val isTopPage: Boolean get() = mainFrame && this != SHELL

    companion object {
        /** 外壳自己看到的请求与界面交来的资源。 */
        val SHELL = Sender("", mainFrame = true)
    }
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
    val audioUrl: String? = null,
    val group: String? = null,
    /** 规则或脚本给出的名字，优先于从地址得出的。 */
    val title: String? = null,
    /** 本身就是独立的音频，即使也被当作某个视频的音轨仍单独列出。 */
    val ownAudio: Boolean = false,
    /** 明确给出的整个文件：不因为和分片在同一目录而隐藏。 */
    val whole: Boolean = false,
    val sender: Sender = Sender.SHELL,
)

/** 交给界面的一批变化。[reset] 时 [added] 是全部；否则 id 已有的表示更新。 */
data class ResourceBatch(
    val documentId: String,
    val version: String,
    val previousVersion: String?,
    val reset: Boolean,
    val added: List<BrowserResource>,
) {
    fun toWire(): Map<String, Any?> = mapOf(
        "documentId" to documentId, "version" to version, "previousVersion" to previousVersion,
        "reset" to reset, "added" to added.map { it.toWire() },
    )
}

/**
 * 当前网页发现的资源。同一个视频会以请求、响应、播放元素多种途径出现，这里合并成一项；
 * 播放清单的子清单与分片、和视频配好对的音轨不单独列出。非线程安全。
 */
class PageResources {
    /**
     * [variant] 见 [variantOf]。[owner]：见过这一项的主框架。[titledBy] 等是给出名称、分组、音轨的一方；
     * [titledBy] 非 null 时名字是给定的，不再从地址推。
     */
    private class Item(
        var resource: BrowserResource,
        val variant: String,
        var ownAudio: Boolean,
        var whole: Boolean,
        var owner: Sender?,
        var titledBy: Sender?,
        var groupedBy: Sender?,
        var soundBy: Sender?,
    )

    private class Sound(val url: String, val by: Sender)

    private val items = LinkedHashMap<String, Item>()

    /** 同一地址只有签名不同的几项里，最新一项的键。 */
    private val newest = HashMap<String, String>()
    private val changed = LinkedHashSet<String>()

    /** 已知播放清单引用的子清单，以及分片所在的目录。 */
    private val children = HashSet<String>()
    private val segmentDirs = HashSet<String>()

    /** 已经和某个视频配对的音轨 -> 是谁说的。 */
    private val soundtracks = HashMap<String, Sender>()

    /** 画面地址 -> 音轨。比列表留得久：界面还列着的项即使在这里被淘汰，下载时也不能丢了声音。 */
    private val sounds = LinkedHashMap<String, Sound>()
    private var stale = false
    private var nextId = 1
    private var documentId = documents.incrementAndGet().toString()
    private var sentVersion: String? = null
    private var evictedSinceReset = false

    /** 换了网页：之前的全部作废。 */
    fun clear() {
        documentId = documents.incrementAndGet().toString()
        sentVersion = null
        items.clear()
        newest.clear()
        changed.clear()
        children.clear()
        segmentDirs.clear()
        soundtracks.clear()
        sounds.clear()
        stale = true
    }

    fun observe(seen: Observation) {
        val key = keyOf(seen.url)
        val audio = seen.audioUrl?.takeIf { !seen.kind.isManifest && keyOf(it) != key }
        val by = seen.sender
        // 主框架脚本亲自见过的：别的来源的内嵌框架既不能往上添内容，也不能让它消失。
        val claim = by.takeIf { it.isTopPage }
        val whole = seen.whole || audio != null
        if (isPart(key, seen.kind, whole)) return
        val item = items[key]
        if (item == null) {
            // 淘汰过的项又出现：原来的音轨只有够格的一方能换掉。
            val kept = if (seen.kind.isManifest) null else sounds[key]
            val sound = if (audio != null && by.mayOverride(kept?.by)) Sound(audio, by) else kept
            val bare = sound == null && seen.width == null && seen.height == null && !seen.kind.isManifest
            if (bare && !seen.ownAudio && soundtracks[key]?.mayOverride(claim) == true) return
            val variant = variantOf(key)
            if (items.size >= MAX_ITEMS && !evictFor(variant)) return
            val name = seen.title ?: if (sound == null && seen.group == null) nameOf(seen) else null
            val resource = BrowserResource(
                "r${nextId++}", seen.url, seen.kind, name, seen.mime, seen.size, seen.width,
                seen.height, seen.durationMs, seen.protected, seen.referer, sound?.url, seen.group,
            )
            items[key] = Item(
                resource, variant, seen.ownAudio, whole, claim,
                by.takeIf { seen.title != null }, by.takeIf { seen.group != null }, sound?.by,
            )
            newest[variant] = key
            changed += key
        } else {
            merge(key, item, seen, audio)
            item.ownAudio = item.ownAudio || seen.ownAudio
            item.whole = item.whole || whole
            item.owner = claim ?: item.owner
        }
        settle(key)
        val paired = items[key] ?: return
        val sound = paired.resource.audioUrl ?: return
        hideSoundtrack(keyOf(sound), paired.soundBy ?: by)
        sounds.remove(key)
        sounds[key] = Sound(sound, paired.soundBy ?: by)
        if (sounds.size > MAX_LINKS) sounds.remove(sounds.keys.first())
    }

    /** [url] 这个画面要配的音轨。 */
    fun soundtrackOf(url: String): String? = sounds[keyOf(url)]?.url

    private fun merge(key: String, item: Item, seen: Observation, audio: String?) {
        val known = item.resource
        val by = seen.sender
        fun may(writtenBy: Sender?) = by.mayOverride(writtenBy ?: item.owner)
        val title = seen.title?.takeIf { may(item.titledBy) }
        val newGroup = seen.group?.takeIf { may(item.groupedBy) }
        val newAudio = audio?.takeIf { may(item.soundBy) }
        // 清单的结论来自正文，带分组的是对这个文件的完整描述，都比按扩展名猜的可靠。清单没有音轨，同样要够格。
        val kind = if (newGroup != null || (seen.kind.isManifest && may(item.soundBy))) seen.kind else known.kind
        // 只有分段取文件的参数不同时保留原来的；签名换了用最新的。
        val sound = if (newAudio == null || known.audioUrl?.let { keyOf(it) } == keyOf(newAudio)) known.audioUrl else newAudio
        val group = newGroup ?: known.group
        if (title != null) item.titledBy = by
        if (newGroup != null) item.groupedBy = by
        if (newAudio != null) item.soundBy = by
        val merged = known.copy(
            kind = kind,
            name = when {
                title != null -> title
                item.titledBy != null -> known.name
                // 分轨与多画质的文件名多半是编号，界面用网页标题。
                kind.isManifest || sound != null || group != null -> null
                else -> known.name ?: nameOf(seen)
            },
            mime = known.mime ?: seen.mime,
            size = known.size ?: seen.size,
            width = seen.width ?: known.width,
            height = seen.height ?: known.height,
            durationMs = seen.durationMs ?: known.durationMs,
            protected = known.protected || seen.protected,
            referer = known.referer ?: seen.referer,
            audioUrl = sound.takeUnless { kind.isManifest },
            group = group,
        )
        if (merged != known) {
            item.resource = merged
            changed += key
        }
    }

    /** 配对的音轨自己那一项收回；本来就能单独下载的（独立音频、有画面、播放清单）留着。 */
    private fun hideSoundtrack(key: String, by: Sender) {
        val told = soundtracks[key]
        if ((told != null || soundtracks.size < MAX_LINKS) && by.mayOverride(told)) soundtracks[key] = by
        val item = items[key] ?: return
        val resource = item.resource
        if (!by.mayOverride(item.owner) || item.ownAudio || resource.audioUrl != null || resource.width != null ||
            resource.height != null || resource.kind.isManifest
        ) return settle(key)
        items.remove(key)
        newest.remove(item.variant, key)
        changed -= key
        stale = true
    }

    /** 重算对界面说的 [BrowserResource.standalone]；变了就重新下发这一项。 */
    private fun settle(key: String) {
        val item = items[key] ?: return
        val standalone = item.owner != null && soundtracks[key]?.isTopPage != true
        if (standalone == item.resource.standalone) return
        item.resource = item.resource.copy(standalone = standalone)
        changed += key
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
        // 界面会保留已勾选的项，重挂时需要校正两边各自淘汰后的列表。
        evictedSinceReset = true
        return true
    }

    /** 一份播放清单引用的子清单与分片目录：已经列出的收回，之后的不再列出。 */
    fun link(manifest: String, childUrls: List<String>, dirs: List<String>) {
        val own = keyOf(manifest)
        childUrls.forEach { url -> keyOf(url).takeIf { it != own && children.size < MAX_LINKS }?.let(children::add) }
        dirs.forEach { if (segmentDirs.size < MAX_LINKS) segmentDirs += it }
        if (items.entries.removeAll { (key, item) -> isPart(key, item.resource.kind, item.whole) }) stale = true
    }

    fun find(url: String): BrowserResource? = items[keyOf(url)]?.resource

    /** 上次取走之后的变化；没有时为 null。 */
    fun take(): ResourceBatch? {
        val added = when {
            stale -> items.values.map { it.resource }
            changed.isNotEmpty() -> changed.mapNotNull { items[it]?.resource }
            else -> return null
        }
        val version = batches.incrementAndGet().toString().padStart(19, '0')
        val batch = ResourceBatch(documentId, version, if (stale) null else sentVersion, stale, added)
        if (stale) evictedSinceReset = false
        sentVersion = version
        stale = false
        changed.clear()
        return batch
    }

    /** 新组件只确认它已经合并的版本。解绑期间的变化尚未生成批次，不能只比版本。 */
    fun resume(cachedVersion: String?): Boolean {
        if (cachedVersion != null && cachedVersion == sentVersion && !stale && !evictedSinceReset && changed.isEmpty()) return false
        invalidate()
        return true
    }

    /** 界面重新创建：下次交出全部。 */
    fun invalidate() {
        stale = true
    }

    private fun isPart(key: String, kind: ResourceKind, whole: Boolean): Boolean =
        key in children ||
            (!whole && !kind.isManifest && kind != ResourceKind.File && directoryOf(key) in segmentDirs)

    /** 清单的文件名几乎都是 index.m3u8 一类，没有意义，由界面用网页标题。 */
    private fun nameOf(seen: Observation): String? {
        if (seen.kind.isManifest) return null
        val segment = UrlText.lastPathSegment(seen.url) ?: return null
        return UrlText.percentDecode(segment).filterNot { it.isISOControl() || it == '/' || it == '\\' }
            .trim().take(MAX_NAME).ifEmpty { null }
    }

    companion object {
        // WebView 重建后资源 id 又从 r1 开始。整个进程共用一条序列，缓存也只活到进程结束。
        private val documents = AtomicLong()
        private val batches = AtomicLong()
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
