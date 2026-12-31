package com.fluxdown.app.browser

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.webkit.WebView
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.MemoryImage

/** 一个网页上的长按：链接、图片与正在播放的音视频。只在主线程使用。 */
internal class PagePress(private val page: BrowserPage) {
    /** 长按到的内存图片；`browser.download` 凭它取回地址。 */
    val image = MemoryImage()

    private var longPressedAt = 0L
    private var pressedMedia: Pair<String, Long>? = null

    fun longPressed(): Boolean {
        image.clear()
        val view = page.view
        val hit = view.hitTestResult
        val image = hit.extra.takeIf { hit.type == WebView.HitTestResult.IMAGE_TYPE || hit.type == WebView.HitTestResult.SRC_IMAGE_ANCHOR_TYPE }
        val isLink = hit.type == WebView.HitTestResult.SRC_ANCHOR_TYPE || hit.type == WebView.HitTestResult.SRC_IMAGE_ANCHOR_TYPE
        if (image == null && !isLink) {
            // 音视频由网页脚本认出，与这个回调谁先谁后不定；其余交给系统选择文字。
            longPressedAt = SystemClock.elapsedRealtime()
            pressedMedia?.let { (url, at) -> if (isRecent(at)) emitMedia(url) }
            return false
        }
        val reply = Handler(Looper.getMainLooper()) { message ->
            if (!page.isDestroyed) {
                val link = message.data.getString("url").takeIf { isLink }
                emit(link, image, null, message.data.getString("title")?.trim()?.take(MAX_TEXT)?.ifEmpty { null })
            }
            true
        }
        view.requestFocusNodeHref(reply.obtainMessage())
        return true
    }

    /** 网页可以伪造这条消息，只有用户刚刚长按过才算数。 */
    fun mediaPressed(url: String) {
        if (isRecent(longPressedAt)) emitMedia(url) else pressedMedia = url to SystemClock.elapsedRealtime()
    }

    private fun emitMedia(url: String) {
        longPressedAt = 0
        pressedMedia = null
        emit(null, null, url, null)
    }

    private fun isRecent(at: Long) = at != 0L && SystemClock.elapsedRealtime() - at < LONG_PRESS_MATCH_MS

    private fun emit(link: String?, source: String?, media: String?, text: String?) {
        val token = source?.takeIf(MemoryImage::isInMemory)?.let(image::hold)
        val event = mapOf(
            "link" to BrowserLinks.saveable(link), "image" to (token ?: BrowserLinks.saveable(source)),
            "media" to BrowserLinks.saveable(media),
        )
        if (event.values.any { it != null }) {
            page.emit("longPress", event + mapOf("text" to text, "imageInMemory" to (token != null)))
        }
    }

    private companion object {
        const val LONG_PRESS_MATCH_MS = 1_000L
        const val MAX_TEXT = 500
    }
}
