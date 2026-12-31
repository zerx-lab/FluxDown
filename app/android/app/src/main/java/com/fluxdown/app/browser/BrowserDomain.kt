package com.fluxdown.app.browser

import android.app.Activity
import android.content.ComponentCallbacks2
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.WindowManager.LayoutParams.FLAG_SECURE
import android.webkit.WebResourceRequest
import com.fluxdown.app.capture.CaptureDomain
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.bool
import com.fluxdown.app.host.domain
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.browser.BrowserLink
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.CertificateExceptions
import com.fluxdown.core.browser.Observation
import com.fluxdown.core.browser.PageScript
import com.fluxdown.core.browser.ResourceKind
import com.fluxdown.core.browser.ServiceWorkers
import com.fluxdown.core.browser.SiteLogins
import com.longbridge.nsh.NshComponentContext
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/** 内置浏览器（契约 §3.11）：标签页的保存与恢复、整体暂停、浏览数据。 */
internal class BrowserDomain(val context: HostContext) : HostDomain {
    val engine = BrowserEngine(context, ::workerRequested)
    val capture: CaptureDomain get() = context.app.domain()
    private val main = Handler(Looper.getMainLooper())

    val files = PageFiles(this)
    private val entry = BrowserEntry(context)

    private val components = LinkedHashSet<BrowserComponent>()

    /** 一个数据分区里各标签页共用、只在内存里的登录、证书放行与 Service Worker。 */
    class Partition {
        val certificates = CertificateExceptions()
        val logins = SiteLogins()
        val workers = ServiceWorkers()
    }

    private val normalPartition = Partition()
    private val incognitoPartition = Partition()

    /** 还没有销毁的网页，包括组件外的。 */
    private val pages = HashSet<BrowserPage>()

    private var mainSurface: HostSurface? = null

    /** 主界面重建期间产生的事件。 */
    private val undelivered = ArrayList<Pair<String, Map<String, Any?>>>()

    /** 正在显示无痕标签页、不让最近任务截图的窗口。 */
    private var shielded: Activity? = null

    /** 没有组件显示的网页。[handover]：刚离开组件，新的组件可能马上接手，先不暂停。 */
    private class Kept(val page: BrowserPage, var handover: Boolean = true)

    /** 标签页 id -> 组件销毁后留着的网页，最久没用的在前。 */
    private val kept = LinkedHashMap<String, Kept>()

    /** 已释放的标签页；只在内存里，网页历史不落盘。 */
    private val saved = LinkedHashMap<String, Bundle>()
    private val incognitoTabs = HashSet<String>()

    /** 网页打开的新窗口，等界面为它建立标签页。 */
    private val popups = ArrayList<BrowserPage>()
    private var settings: Job? = null

    override fun register(calls: CallRegistry) {
        calls.on("browser.available") { mapOf("available" to engine.available) }
        calls.on("browser.features") { engine.features() }
        calls.on("browser.download") { args ->
            pageOf(args.string("tabId")).downloads.selected(args.objects("items").map(BrowserLink::of))
        }
        calls.on("browser.links") { args ->
            mapOf("links" to pageOf(args.string("tabId")).scripting.links().map { it.toWire() })
        }
        calls.on("browser.configure") { args ->
            if (engine.configure(args.string("sniffer"))) pages.toList().forEach { it.scripting.updateSniffer() }
            null
        }
        calls.on("browser.setScripts") { args ->
            if (engine.setScripts(PageScript.of(args.objects("scripts")))) pages.toList().forEach { it.scripting.updateScripts() }
            null
        }
        calls.on("browser.saveFile") { args -> mapOf("hostId" to LOCAL_HOST_ID, "taskId" to files.save(args.string("id"))) }
        calls.on("browser.discardFile") { args -> files.discard(args.string("id")) }
        calls.on("browser.entry") { entry.status() }
        calls.on("browser.requestDefault") { entry.requestDefault() }
        calls.on("browser.setIcon") { args -> entry.setIcon(args.bool("on")) }
        calls.on("browser.closeTab") { args -> closeTab(args.string("tabId")) }
        calls.on("browser.clearData") { args ->
            val cookies = args.bool("cookies")
            val storage = args.bool("storage")
            if (cookies) normalPartition.logins.clear()
            if (storage) normalPartition.workers.clear()
            engine.clear(cookies, storage, args.bool("cache"))
        }
    }

    private fun pageOf(tabId: String): BrowserPage =
        components.firstNotNullOfOrNull { if (it.tabId == tabId) it.page else null }
            ?: kept[tabId]?.page ?: throw BridgeException.notFound("tab")

    /** Service Worker 线程调用。请求没有所属标签页，按来源归给正在运行的同源网页。 */
    private fun workerRequested(incognito: Boolean, request: WebResourceRequest) {
        val url = request.url.toString()
        partition(incognito).workers.requested(url, request.method)
        val kind = ResourceKind.of(url, null) ?: return
        if (!request.method.equals("GET", ignoreCase = true) || !BrowserLinks.isWebPage(url)) return
        val headers = request.requestHeaders.orEmpty()
        val source = ServiceWorkers.sourceOf(url, headers.header("Referer"), headers.header("Origin")) ?: return
        main.post {
            pages.filter { it.incognito == incognito && it.running && it.pageUrl?.let(BrowserLinks::originOf) == source }
                .forEach { it.requested(Observation(url, kind)) }
        }
    }

    override fun start() {
        engine.start()
        context.app.registerComponentCallbacks(object : ComponentCallbacks2 {
            // Android 14 起系统不再发前台的几级和 onLowMemory，更低版本仍靠它们。
            @Suppress("DEPRECATION")
            override fun onTrimMemory(level: Int) {
                // 只是退到后台不算内存紧张。
                if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW && level != ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) releaseKept()
            }

            @Suppress("OVERRIDE_DEPRECATION")
            override fun onLowMemory() = releaseKept()

            override fun onConfigurationChanged(newConfig: Configuration) = Unit
        })
    }

    override fun onSurfaceReady(surface: HostSurface) {
        if (surface.kind != HostSurface.Kind.Main) return
        mainSurface = surface
        undelivered.forEach { (event, data) -> surface.send(event, data) }
        undelivered.clear()
    }

    /** 标签页没有组件时，用全局事件交给主界面。 */
    fun sendToMain(event: String, data: Map<String, Any?>) {
        mainSurface?.send(event, data) ?: undelivered.add(event to data)
    }

    /** 网页属于这个界面的 Activity，保存状态后释放。无痕标签页不会在界面重新载入后恢复，随界面一起结束。 */
    override fun onSurfaceDestroyed(surface: HostSurface) {
        if (surface.kind != HostSurface.Kind.Main) return
        if (mainSurface === surface) {
            mainSurface = null
            files.discardAll()
        }
        // 组件在这之后才销毁。
        components.filter { it.surface === surface }.forEach { it.end() }
        releaseKept { it.surface === surface }
        incognitoTabs.forEach(saved::remove)
        components.filter { it.tabId in incognitoTabs }.forEach { it.forget() }
        incognitoTabs.clear()
        popups.toList().forEach(::discard)
        endIncognitoIfUnused()
    }

    fun component(context: NshComponentContext, surface: HostSurface): BrowserComponent {
        if (settings == null) {
            settings = this.context.scope.launch { followSettings() }
            // 登录状态平时只在内存里攒着，应用在后台被结束就丢了。
            this.context.scope.launch { this@BrowserDomain.context.ui.foreground.collect { if (!it) engine.saveCookies() } }
        }
        return BrowserComponent(context, surface, this).also(components::add)
    }

    fun released(component: BrowserComponent) {
        components.remove(component)
        endIncognitoIfUnused()
        refresh()
    }

    // ── 数据分区 ──

    fun partition(incognito: Boolean) = if (incognito) incognitoPartition else normalPartition

    fun created(page: BrowserPage) {
        pages += page
    }

    /** 与 [page] 共用数据分区的其他网页。 */
    fun pagesLike(page: BrowserPage): List<BrowserPage> = pages.filter { it !== page && it.incognito == page.incognito }

    /** WebView 已经不能用，它的分区记住的证书也清不掉，留给下一个网页。 */
    fun crashed(page: BrowserPage) {
        pages -= page
        files.gone(page)
    }

    /** @return 是不是所在分区的最后一个网页：是则证书放行作废，WebView 记住的由调用者同时清除。 */
    fun destroyed(page: BrowserPage): Boolean {
        pages -= page
        files.gone(page)
        if (pages.any { it.incognito == page.incognito }) return false
        partition(page.incognito).certificates.clear()
        return true
    }

    // ── 标签页 ──

    fun opened(tabId: String, incognito: Boolean) {
        if (incognito) incognitoTabs += tabId
    }

    fun save(tabId: String, state: Bundle) {
        saved.remove(tabId)
        saved[tabId] = state
        if (saved.size > MAX_SAVED) saved.remove(saved.keys.first())
    }

    fun takeSaved(tabId: String): Bundle? = saved.remove(tabId)

    /** 组件已经不在：网页留着等同一标签页的新组件，表单与播放进度不丢。 */
    fun keep(tabId: String, page: BrowserPage) {
        page.onStopped = { stopped ->
            if (kept[tabId]?.page === stopped) kept.remove(tabId)
            stopped.lastState?.let { save(tabId, it) }
        }
        kept.remove(tabId)?.page?.destroy()
        val entry = Kept(page)
        kept[tabId] = entry
        trim()
        context.scope.launch {
            delay(HANDOVER_MS)
            entry.handover = false
            refresh()
        }
    }

    /** 这个标签页还活着的网页，交给 [component]。新组件可能先于旧组件销毁出现，此时从旧组件手里拿。 */
    fun takeLive(tabId: String, component: BrowserComponent): BrowserPage? {
        val page = kept.remove(tabId)?.page
            ?: components.firstNotNullOfOrNull { if (it === component) null else it.surrender(tabId) }
            ?: return null
        if (page.surface === component.surface) return page
        saveAndDestroy(tabId, page)
        return null
    }

    /** 活着的网页超出上限时，从最久没用的开始释放；正在组件里的不动。 */
    fun trim() {
        val excess = components.count { it.page != null } + kept.size - MAX_LIVE
        if (excess > 0) kept.keys.take(excess).forEach(::release)
    }

    fun saveAndDestroy(tabId: String, page: BrowserPage) {
        page.snapshot()?.let { save(tabId, it) }
        page.destroy()
    }

    private fun release(tabId: String) {
        kept.remove(tabId)?.let { saveAndDestroy(tabId, it.page) }
    }

    private fun releaseKept(matches: (BrowserPage) -> Boolean = { true }) =
        kept.filterValues { matches(it.page) }.keys.toList().forEach(::release)

    private fun closeTab(tabId: String) {
        kept.remove(tabId)?.page?.destroy()
        saved.remove(tabId)
        incognitoTabs.remove(tabId)
        components.filter { it.tabId == tabId }.forEach { it.forget() }
        endIncognitoIfUnused()
    }

    /** 标签页关闭与组件销毁的先后不定，两边都会走到这里。 */
    private fun endIncognitoIfUnused() {
        if (incognitoTabs.isNotEmpty() || pages.any { it.incognito }) return
        // 下一次无痕用新的分区。
        incognitoPartition.certificates.clear()
        incognitoPartition.logins.clear()
        incognitoPartition.workers.clear()
        engine.endIncognito()
    }

    // ── 新窗口 ──

    fun addPopup(page: BrowserPage) {
        popups += page
        // 一直没有打开任何地址。
        discardLater(page) { page.announcedUrl == null }
    }

    /** 界面已经知道这个窗口，从现在起等它接手。 */
    fun announced(page: BrowserPage) = discardLater(page) { true }

    private fun discardLater(page: BrowserPage, isDue: () -> Boolean) {
        context.scope.launch {
            delay(POPUP_TIMEOUT_MS)
            if (page in popups && isDue()) discard(page)
        }
    }

    /** 界面为新窗口建立的标签页接手原来的网页，登录弹窗与打开它的网页才能继续通信。 */
    fun takePopup(url: String?, incognito: Boolean): BrowserPage? =
        popups.firstOrNull { it.incognito == incognito && it.announcedUrl != null && it.announcedUrl == url }?.also(popups::remove)

    fun discard(page: BrowserPage) {
        if (!popups.remove(page)) return
        page.destroy()
        endIncognitoIfUnused()
    }

    // ── 暂停与设置 ──

    private fun livePages(): List<BrowserPage> = components.mapNotNull { it.page } + kept.values.map { it.page }

    /** 没有正在显示的网页时停掉全部网页的定时器；进程里只有浏览器使用 WebView。 */
    fun refresh() {
        shieldIncognito()
        val pages = components.mapNotNull { component -> component.page?.let { it to component.running } } +
            kept.values.map { it.page to (it.handover && it.page.running && it.page.surface.visible.value) }
        val any = pages.firstOrNull()?.first ?: return
        for ((page, running) in pages) page.setRunning(running)
        if (pages.any { it.second }) any.view.resumeTimers() else any.view.pauseTimers()
    }

    private fun shieldIncognito() {
        val next = components.firstOrNull { it.showsIncognito }?.surface?.activity
        if (next === shielded) return
        shielded?.takeUnless { it.isDestroyed }?.let { setRecentsScreenshot(it, allowed = true) }
        next?.let { setRecentsScreenshot(it, allowed = false) }
        shielded = next
    }

    /** Android 12 及以下只能连用户自己的截屏一起禁止。 */
    private fun setRecentsScreenshot(activity: Activity, allowed: Boolean) {
        when {
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU -> activity.setRecentsScreenshotEnabled(allowed)
            allowed -> activity.window.clearFlags(FLAG_SECURE)
            else -> activity.window.addFlags(FLAG_SECURE)
        }
    }

    val allowsThirdPartyCookies get() = context.prefs.bool(THIRD_PARTY_COOKIES_PREF, false)
    val allowsPopups get() = context.prefs.bool(POPUPS_PREF, false)

    private suspend fun followSettings() {
        context.prefs.values.map { it[THIRD_PARTY_COOKIES_PREF] to it[POPUPS_PREF] }.distinctUntilChanged()
            .collect { livePages().forEach { it.applySettings() } }
    }

    companion object {
        const val COMPONENT = "fluxdown.browser"
        private const val THIRD_PARTY_COOKIES_PREF = "mobile.browser_third_party_cookies"
        private const val POPUPS_PREF = "mobile.browser_popups"
        private const val MAX_LIVE = 3
        private const val MAX_SAVED = 50

        /** 横屏或折叠时界面重建组件的时间；全屏视频在这期间不退出。 */
        private const val HANDOVER_MS = 500L
        private const val POPUP_TIMEOUT_MS = 15_000L
    }
}
