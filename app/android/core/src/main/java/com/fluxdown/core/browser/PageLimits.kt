package com.fluxdown.core.browser

/** 防止网页用没完没了的对话框困住用户。一个标签页一份；时间都是毫秒。 */
class DialogGuard {
    enum class Opening {
        Plain,

        /** 接连弹出：同时提供「不再显示」与「关闭标签页」。 */
        WithExit,

        /** 用户选过「不再显示」：不弹，按取消处理。 */
        Suppressed,
    }

    private var muted = false
    private var streak = 0
    private var open = 0
    private var closedAt: Long? = null
    private var host: String? = null
    private val denied = HashSet<Pair<String, String>>()

    val isMuted: Boolean get() = muted

    /** 间隔从上一个关闭时算起：用户读多久都不影响判断。 */
    fun opening(now: Long): Opening {
        if (muted) return Opening.Suppressed
        val last = closedAt
        streak = if (open > 0 || (last != null && now - last <= STREAK_GAP_MS)) streak + 1 else 1
        open++
        return if (streak >= EXIT_AFTER) Opening.WithExit else Opening.Plain
    }

    fun closed(now: Long) {
        open--
        closedAt = now
    }

    fun mute() {
        muted = true
    }

    fun deny(site: String, permission: String) {
        denied += site to permission
    }

    fun isDenied(site: String, permission: String): Boolean = (site to permission) in denied

    /** 用户自己换了地址或刷新：之前的选择不再算数。接连弹出的计数保留。 */
    fun reset() {
        muted = false
        denied.clear()
    }

    /** 换到另一个网站。网页自己刷新不算，否则刷新一次就能再弹。 */
    fun arrivedAt(host: String?) {
        if (host == this.host) return
        this.host = host
        reset()
    }

    private companion object {
        const val STREAK_GAP_MS = 10_000L
        const val EXIT_AFTER = 3
    }
}

/** 网页消息的频率上限：最多攒 [burst] 条，每秒补 [perSecond] 条。 */
class RateLimit(private val burst: Int, private val perSecond: Int) {
    private var available = burst.toDouble()
    private var checkedAt: Long? = null

    fun allow(now: Long): Boolean {
        val elapsed = now - (checkedAt ?: now)
        checkedAt = now
        available = minOf(burst.toDouble(), available + elapsed * perSecond / 1000.0)
        if (available < 1) return false
        available--
        return true
    }
}

/** 最近用提交表单等方式请求过的地址：它们换来的文件重新请求拿不到。 */
class RecentPosts {
    private val urls = LinkedHashSet<String>()

    fun requested(url: String, method: String) {
        urls.remove(url)
        if (method.equals("GET", ignoreCase = true)) return
        urls += url
        if (urls.size > MAX) urls.remove(urls.first())
    }

    operator fun contains(url: String): Boolean = url in urls

    private companion object {
        const val MAX = 16
    }
}

/** 网页脚本报告的、与某个地址有关的内容；只留最近的 [max] 个。 */
class RecentByUrl<T : Any>(private val max: Int) {
    private val known = LinkedHashMap<String, T>()

    operator fun set(url: String, value: T) {
        known.remove(url)
        known[url] = value
        if (known.size > max) known.remove(known.keys.first())
    }

    operator fun get(url: String): T? = known[url]
}
