package com.fluxdown.core.browser

import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.list
import com.fluxdown.core.json.longOrNull
import com.fluxdown.core.json.str
import com.fluxdown.core.json.strOrNull

/** 网页里的一个链接（契约 §3.11 `browser.links`）。 */
data class PageLink(val url: String, val text: String, val tag: String) {
    fun toWire(): Map<String, Any?> = mapOf("url" to url, "text" to text, "tag" to tag)
}

/**
 * 向本页每个框架要链接的一次询问。[F] 是一个框架；网页可以伪造答复，只收问过的框架、编号对得上的。非线程安全。
 */
class LinkHarvest<F>(val id: Int, frames: Collection<F>) {
    class Reply(val id: Int, val links: List<PageLink>, val done: Boolean)

    private val waiting = HashSet(frames)
    private val messages = HashMap<F, Int>()
    private val found = LinkedHashMap<String, PageLink>()

    /** 问过的框架都答完了，或已经收满。 */
    val complete: Boolean get() = waiting.isEmpty() || found.size >= MAX_LINKS

    val links: List<PageLink> get() = found.values.toList()

    fun asks(frame: F): Boolean = frame in waiting

    /** 这个框架随旧网页一起没了，不再等它。 */
    fun lost(frame: F) {
        waiting -= frame
    }

    fun accept(frame: F, reply: Reply) {
        if (reply.id != id || frame !in waiting) return
        for (link in reply.links) {
            if (found.size >= MAX_LINKS) break
            found.putIfAbsent(link.url, link)
        }
        // 同一个框架分几条发；一直不结束的也有上限。
        val count = (messages[frame] ?: 0) + 1
        messages[frame] = count
        if (reply.done || count >= MAX_MESSAGES) waiting -= frame
    }

    companion object {
        const val MAX_LINKS = 5_000
        private const val PREFIX = "links:"
        private const val MAX_LENGTH = 256 * 1024
        private const val MAX_MESSAGES = 64
        private const val MAX_TEXT = 512
        private val TAG = Regex("[a-z0-9-]{1,32}")

        fun command(id: Int): String = """{"t":"links","id":$id}"""

        fun isReply(text: String?): Boolean = text != null && text.startsWith(PREFIX)

        fun parse(text: String): Reply? {
            if (!isReply(text) || text.length > PREFIX.length + MAX_LENGTH) return null
            val json = Json.parseOrNull(text.substring(PREFIX.length)) as? JsonValue.Obj ?: return null
            val id = json.longOrNull("id")?.toInt() ?: return null
            val links = json.list("links").mapNotNull { item ->
                val url = BrowserLinks.saveable(item.strOrNull("url")) ?: return@mapNotNull null
                PageLink(url, item.str("text").take(MAX_TEXT), item.str("tag").takeIf(TAG::matches).orEmpty())
            }
            return Reply(id, links, json.bool("done"))
        }
    }
}
