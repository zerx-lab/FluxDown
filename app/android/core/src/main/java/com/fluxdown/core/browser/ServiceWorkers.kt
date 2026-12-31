package com.fluxdown.core.browser

/**
 * 一个数据分区里网页上报的 Service Worker 作用域，和发到网络上、还没有对应到下载的请求。据此认出 Worker 自己拼出来的
 * 下载（地址是 http(s)，服务器上并没有）。任何线程都能用。
 *
 * 网页的下载、Worker 透传的下载都先经过各自的 `shouldInterceptRequest` 才到下载回调；Worker 拼的内容没有任何请求
 * 回调。`shouldInterceptRequest` 在后台线程，请求必须在回调里当场记下，下载回调到达时它才一定已经在表里。
 *
 * 只能取一次的下载地址经不起多请求一次：拿不准时一律照常交给引擎，绝不让网页去探。
 */
class ServiceWorkers(private val maxScopes: Int = MAX_SCOPES, private val maxRequests: Int = MAX_REQUESTS) {
    private val scopes = LinkedHashSet<String>()
    private val requests = LinkedHashSet<String>()

    /** [scope] 由 [scopeOf] 给出。换页后仍然记得：上报它的内嵌框架可能早就不在了。 */
    @Synchronized
    fun register(scope: String) = remember(scopes, scope, maxScopes)

    /** 网页或 Worker 发出了一个网络请求。 */
    @Synchronized
    fun requested(url: String, method: String) {
        if (method.equals("GET", ignoreCase = true) && BrowserLinks.isHttp(url)) {
            remember(requests, url.substringBefore('#'), maxRequests)
        }
    }

    /** 作废 [url] 的记录：是外壳自己让网页取内容时发出的。 */
    @Synchronized
    fun forget(url: String) {
        requests.remove(url.substringBefore('#'))
    }

    @Synchronized
    fun clear() {
        scopes.clear()
        requests.clear()
    }

    /**
     * WebView 交来的下载 [url] 是不是 Worker 拼出来的。每个下载问一次：这个地址的请求记录随之用掉，下一次下载只认
     * 它自己的请求。
     *
     * @param watching 看得到 Worker 发出的请求；看不到时无从判断。
     * @param navigating 顶层网页有一个发到网络上、还没换上来的跳转：下载地址多半是它重定向到的，
     *   重定向后的地址系统不再询问。
     * @param posted 表单提交换来的下载。
     * @param downloadLink 点的是带 `download` 的链接，这类下载不经过 Worker。
     */
    @Synchronized
    fun synthesized(url: String, watching: Boolean, navigating: Boolean, posted: Boolean, downloadLink: Boolean): Boolean {
        val address = url.substringBefore('#')
        val sent = requests.remove(address)
        if (sent || !watching || navigating || posted || downloadLink || !BrowserLinks.isWebPage(url)) return false
        return scopes.any(address::startsWith)
    }

    private fun remember(known: LinkedHashSet<String>, value: String, max: Int) {
        known.remove(value)
        known += value
        if (known.size > max) known.remove(known.first())
    }

    companion object {
        private const val MAX_SCOPES = 64

        /** 只需要撑到响应回来、下载回调到达。 */
        private const val MAX_REQUESTS = 2_048

        /** 网页上报的作用域：与发送方 [origin] 同源、带路径时返回它，否则为 null。 */
        fun scopeOf(scope: String, origin: String): String? {
            val address = scope.substringBefore('#')
            if (!BrowserLinks.isWebPage(address) || address.any(Char::isWhitespace)) return null
            val own = BrowserLinks.originOf(address) ?: return null
            // 没有路径的前缀会把 `a.test` 匹配到 `a.test.evil`。
            return address.takeIf { own == BrowserLinks.originOf(origin) && it.startsWith("$own/") }
        }

        /** Worker 发出的请求没有所属标签页，按来源归给网页：来源页、`Origin`、请求地址依次取。 */
        fun sourceOf(url: String, referer: String?, origin: String?): String? =
            referer?.let(BrowserLinks::originOf) ?: origin?.let(BrowserLinks::originOf) ?: BrowserLinks.originOf(url)
    }
}
