package com.fluxdown.core.capture

import com.fluxdown.core.bridge.Failure

/** 唤起从哪里来。 */
enum class CaptureSource(val wire: String) { Url("url"), Share("share"), Tile("tile"), Browser("browser") }

/** 来源应用指定的保存目录能否直接使用。 */
enum class SaveDirState(val wire: String) {
    None("none"),
    Ready("ready"),

    /** 不在用户用过的目录之内，需要用户确认；能否写入由界面在确认时检查。 */
    Confirm("confirm"),
    Unwritable("unwritable"),
}

/** 命中设备规则却没有直接下发的原因；取值即词条键，与协议 `PendingCaptureDto.routingError` 一致。 */
enum class RoutingError(val wire: String) {
    /** 请求带有不能发给其他设备的设置（Cookie、请求头等）。指定了保存目录的请求不匹配规则，不会得到它。 */
    ContextRequired("captureRoutingContextRequired"),
    TargetUnavailable("captureRoutingTargetUnavailable"),

    /** 已尝试下发，并且确定没有送达。 */
    DispatchFailed("captureRoutingDispatchFailed"),
}

/** 设备规则对一次唤起的结论；[suggestedTarget] 为 `cloud:<deviceId>` 或 `link:<指纹>`。 */
data class CaptureRoute(val suggestedTarget: String? = null, val error: RoutingError? = null)

/** 已由外壳接收的种子文件；界面用 [token] 提交。 */
data class TorrentToken(val token: String, val name: String, val size: Long) {
    fun toWire(): Map<String, Any?> = mapOf("token" to token, "name" to name, "size" to size)
}

/** 需要用户确认的一次唤起，字段见契约 §3.7。 */
data class CaptureRequest(
    val id: String,
    val source: CaptureSource,
    val downloads: List<ExternalDownload>,
    val text: String? = null,
    val saveDirState: SaveDirState = SaveDirState.None,
    val route: CaptureRoute = CaptureRoute(),
    /** 免打扰尝试失败的原因，随确认窗一起显示。 */
    val failure: Failure? = null,
    val torrents: List<TorrentToken> = emptyList(),
) {
    /** 多条链接的请求上下文相同（见 [canMerge]），取第一条的。 */
    fun toWire(): Map<String, Any?> {
        val first = downloads.firstOrNull()
        val userAgent = first?.headers?.entries?.firstOrNull { it.key.equals(USER_AGENT, ignoreCase = true) }
        return mapOf(
            "id" to id,
            "source" to source.wire,
            // 不完整的链接只给原文，不给截断后的那一段。
            "links" to downloads.filter { it.editText == null }.map { link ->
                buildMap<String, Any?> {
                    put("url", link.url)
                    put("fileName", link.fileName.ifEmpty { null })
                    put("size", link.size)
                    link.audioUrl?.let { put("audioUrl", it) }
                }
            },
            "text" to (text ?: first?.editText),
            "saveDir" to first?.saveDir,
            "saveDirState" to saveDirState.wire,
            "userAgent" to userAgent?.value,
            "referer" to first?.referrer?.ifEmpty { null },
            "cookies" to first?.cookies?.ifEmpty { null },
            "headers" to first?.headers.orEmpty().filterKeys { it != userAgent?.key },
            "hlsHint" to (first?.hlsHint == true),
            "form" to first?.form,
            "torrentTokens" to torrents.map { it.toWire() },
            "suggestedTarget" to route.suggestedTarget,
            "routingError" to route.error?.wire,
            "failure" to failure?.toWire(),
        )
    }

    /** 能否与 [next] 共用一张新建下载：链接不同，其余上下文（Cookie、请求头、目录等）完全一致。 */
    fun canMerge(next: CaptureRequest): Boolean =
        source == next.source && route == next.route && saveDirState == next.saveDirState &&
            mergeable && next.mergeable &&
            contextOf(downloads.first()) == contextOf(next.downloads.first()) &&
            next.downloads.none { incoming -> downloads.any { it.url == incoming.url } }

    val mergeable: Boolean
        get() = source != CaptureSource.Tile && torrents.isEmpty() && failure == null && downloads.isNotEmpty() &&
            downloads.none { it.editText != null }

    /** 界面以原文为准：只有一方有原文时，另一方用它的链接补上。 */
    fun merge(next: CaptureRequest): CaptureRequest = copy(
        downloads = downloads + next.downloads,
        text = if (text == null && next.text == null) null else "${textOrLinks()}\n${next.textOrLinks()}",
    )

    private fun textOrLinks(): String = text ?: downloads.joinToString("\n") { it.url }

    private fun contextOf(download: ExternalDownload) = download.copy(url = "", fileName = "", size = null, audioUrl = null)

    private companion object {
        const val USER_AGENT = "User-Agent"
    }
}

/** 用户一次选中的多项：上下文与失败原因都相同的合成一张新建下载，不要求相邻。 */
fun mergeSelection(requests: List<CaptureRequest>): List<CaptureRequest> {
    val merged = ArrayList<CaptureRequest>()
    for (request in requests) {
        val at = merged.indexOfFirst {
            it.failure == request.failure && it.copy(failure = null).canMerge(request.copy(failure = null))
        }
        if (at < 0) merged += request else merged[at] = merged[at].merge(request)
    }
    return merged
}

/**
 * 等待确认的唤起。一次只交给界面一个，[finish] 之后才轮到下一个；只合并还没有交给界面的相邻请求，
 * 不改动用户正在编辑的那一个。非线程安全。
 */
class CaptureQueue {
    private val pending = ArrayDeque<CaptureRequest>()

    var current: CaptureRequest? = null
        private set

    val isEmpty: Boolean get() = current == null && pending.isEmpty()

    /** 队首仍可能与接下来的请求合并：浏览器批量下载时一条一条地唤起。 */
    val mayGrow: Boolean get() = current == null && pending.size == 1 && pending.first().mergeable

    fun offer(request: CaptureRequest) {
        val last = pending.lastOrNull()
        if (last != null && last.canMerge(request)) {
            pending[pending.lastIndex] = last.merge(request)
        } else {
            pending.addLast(request)
        }
    }

    /** 取出下一个交给界面；已有正在处理的请求时返回 null。 */
    fun next(): CaptureRequest? {
        if (current != null) return null
        current = pending.removeFirstOrNull()
        return current
    }

    /** @return [id] 是否为正在处理的请求。 */
    fun finish(id: String): Boolean {
        if (current?.id != id) return false
        current = null
        return true
    }
}
