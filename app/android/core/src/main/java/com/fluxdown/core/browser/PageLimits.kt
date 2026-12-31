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

/**
 * 用户对一个网页的触碰，决定网页发起的下载能不能在免打扰时直接开始：一次触碰只放行一次。网页可以伪造任何消息，
 * 只有触碰是外壳看到的。时间都是毫秒。
 */
class UserTouch {
    /** 上次下载之后用户碰过网页。新窗口沿用打开它的那次操作。 */
    var unused = false

    private var at: Long? = null
    private val taps = RateLimit(TAP_BURST, TAPS_PER_SECOND)

    fun touched(now: Long) {
        unused = true
        at = now
    }

    /** 用掉这次触碰；返回之前还在不在。 */
    fun use(): Boolean = unused.also { unused = false }

    /**
     * 网页说用户点了视频上的下载按钮。界面据此直接下载，所以不能比网页自己发起下载更宽：要刚刚碰过、
     * 这次触碰还没有换来过下载，并限频。
     */
    fun tap(now: Long): Boolean {
        val recent = at.let { it != null && now - it < TAP_MATCH_MS }
        return recent && unused && taps.allow(now) && use()
    }

    private companion object {
        /** 点下载按钮到消息送到的间隔。 */
        const val TAP_MATCH_MS = 1_000L
        const val TAP_BURST = 2
        const val TAPS_PER_SECOND = 1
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

/**
 * 用户刚点过的带 `download` 的链接（网页脚本的 `name` 消息）。经重定向后下载地址与链接不同，按地址查不到，却同样不经过
 * Service Worker，所以由紧接着的那一个下载认领。网页可以伪造；认错只会把下载照常交给引擎。时间都是毫秒。
 */
class ClickedDownload {
    private class Link(val origin: String, val name: String, val at: Long)

    private var link: Link? = null

    fun clicked(url: String, name: String, now: Long) {
        link = BrowserLinks.originOf(url)?.let { Link(it, name, now) }
    }

    /**
     * 下载 [url] 用掉这次点击，不管认不认得上。重定向只认同源的：跨源时浏览器不理会 `download` 属性，那是另一个下载。
     *
     * @return 认得上时链接写的文件名（没写是空串），否则为 null。
     */
    fun take(url: String, now: Long): String? {
        val clicked = link ?: return null
        link = null
        return clicked.name.takeIf { now - clicked.at < TTL_MS && BrowserLinks.originOf(url) == clicked.origin }
    }

    private companion object {
        /** 只需要撑到重定向走完、响应头回来。 */
        const val TTL_MS = 5_000L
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
