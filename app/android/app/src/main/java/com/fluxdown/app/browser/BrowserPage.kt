package com.fluxdown.app.browser

import android.annotation.SuppressLint
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.View
import android.webkit.CookieManager
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.webkit.WebViewCompat
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.i18n.str
import com.fluxdown.core.browser.BrowserDownload
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.DownloadRefusal
import com.fluxdown.core.browser.LinkKind
import com.fluxdown.core.browser.Observation
import com.fluxdown.core.browser.PageReport
import com.fluxdown.core.browser.UserTouch
import com.fluxdown.core.browser.PageResources
import com.fluxdown.core.browser.PageSecurity
import com.fluxdown.core.browser.ScrollDirection
import com.fluxdown.core.browser.SiteLogins
import com.fluxdown.core.browser.TabCertificates
import com.fluxdown.core.browser.UserAgents
import java.util.UUID

/** 一个网页：WebView 与它的导航、资源、下载。界面收到的内容都从 [onEvent] 发出。只在主线程使用。 */
internal class BrowserPage(
    val domain: BrowserDomain,
    val surface: HostSurface,
    val incognito: Boolean,
    private var desktopSite: Boolean,
    opener: BrowserPage? = null,
) {
    val activity: ComponentActivity get() = surface.activity
    val view = PageView(surface.activity, incognito)

    /** 打开这个新窗口的网页；界面接手之后不再需要。 */
    var opener: BrowserPage? = opener
        private set

    /** 组件接手后才知道；离开组件后不变，迟到的结果靠它交给界面。 */
    var tabId: String? = null
    var onEvent: ((String, Map<String, Any?>) -> Unit)? = null
        set(value) {
            field = value
            if (value != null) opener = null
        }
    var onStopped: ((BrowserPage) -> Unit)? = null

    /** 网页进程停止后 WebView 已不能保存状态，用上一次加载完成时的。 */
    var lastState: Bundle? = null
        private set

    /** 新窗口通知界面时用的地址。 */
    var announcedUrl: String? = null
        private set

    private val main = Handler(Looper.getMainLooper())
    val cookies: CookieManager = domain.engine.assignProfile(view, incognito)
    private val mobileAgent: String = view.settings.userAgentString
    val resources = PageResources()
    val downloads = PageDownloads(this)
    val press = PagePress(this)
    val scripting = PageScripting(this)
    private val scroll = ScrollDirection((SCROLL_THRESHOLD_DP * activity.resources.displayMetrics.density).toInt())
    private val external = ExternalApps(this)
    private val chrome = PageChrome(this)
    val prompts = PagePrompts(this)
    val certificates = TabCertificates(domain.partition(incognito).certificates)
    val logins: SiteLogins get() = domain.partition(incognito).logins

    /** 打开这个新窗口的网页地址；新窗口自己还没有地址时用作下载的来源页。 */
    private val sourceUrl: String? = opener?.pageUrl

    /** 正在打开、还没换上来的网页发现的资源：旧网页的列表要留到换页那一刻。 */
    private var arriving: ArrayList<PageReport>? = null
    private var target: String? = null
    private var loading = false

    /** 显示过网页。从未显示过的标签页只触发了下载时没有内容可留，要关掉。 */
    private var displayed = false
    private var failed = false
    private var lastError: Map<String, Any?>? = null
    var running = true
        private set
    var isDestroyed = false
        private set

    val touch = UserTouch()

    /** 由网页打开；界面接手之后 [opener] 已经清空。 */
    private val openedByPage = opener != null

    /** 已经要求界面关掉标签页；值见契约 §3.11 `close` 的 `blank`。 */
    private var closing: Boolean? = null

    private var lastNavigation: Map<String, Any?>? = null
    private var navigationQueued = false
    private var resourcesQueued = false

    /** 正在显示的网页；新窗口最初的空白页不算。 */
    private val shownUrl: String? get() = view.url?.takeIf { displayed }

    val pageUrl: String? get() = shownUrl ?: sourceUrl

    /** 地址栏里的地址；还没有打开成功时是正在打开的那个。 */
    val address: String get() = (if (failed || shownUrl == null) target else null) ?: shownUrl.orEmpty()

    /** 网站要求登录时，可能是这两个地址之一。 */
    val loginAddresses: List<String?> get() = listOf(target, shownUrl)

    /** 可以弹出对话框：界面正在显示它，不是还没有接手的新窗口。 */
    val isInteractive: Boolean get() = running && onEvent != null && !activity.isFinishing

    /** 出错的地址没有换掉原来的网页（例如证书被拒绝），历史里也就没有它。 */
    private val keptPrevious: Boolean get() = failed && shownUrl != null && shownUrl != target

    init {
        domain.created(this)
        configure()
        view.onAct = { touch.touched(SystemClock.elapsedRealtime()) }
        view.onScroll = { y, atEnd, byUser -> scroll.moved(y, atEnd, byUser)?.let { emit("scroll", mapOf("direction" to it)) } }
        view.webViewClient = PageClient(this)
        view.webChromeClient = chrome
        view.setDownloadListener { url, _, disposition, mime, size -> downloadStarted(url, disposition, mime, size) }
        view.setOnLongClickListener { press.longPressed() }
        view.setFindListener { index, count, done ->
            if (done) emit("findResult", mapOf("index" to index, "count" to count))
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun configure() {
        with(view.settings) {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            safeBrowsingEnabled = true
            mediaPlaybackRequiresUserGesture = true
            useWideViewPort = true
            loadWithOverviewMode = true
            setSupportZoom(true)
            builtInZoomControls = true
            displayZoomControls = false
            setSupportMultipleWindows(true)
            if (desktopSite) userAgentString = UserAgents.desktop(mobileAgent)
        }
        applySettings()
        if (domain.engine.canStopPages) WebViewCompat.setWebViewRenderProcessClient(view, HangWatch(this))
        scripting.install()
    }

    fun applySettings() {
        cookies.setAcceptThirdPartyCookies(view, domain.allowsThirdPartyCookies)
        view.settings.javaScriptCanOpenWindowsAutomatically = domain.allowsPopups
    }

    fun emit(event: String, data: Map<String, Any?>) {
        onEvent?.invoke(event, data)
    }

    /** 不能丢的事件：没有组件时改用全局事件 [global]。 */
    private fun tell(event: String, data: Map<String, Any?>, global: String, globalData: Map<String, Any?>) {
        val tab = tabId
        if (onEvent != null) emit(event, data) else if (tab != null) domain.sendToMain(global, globalData + ("tabId" to tab))
    }

    // ── 命令 ──

    fun load(url: String) {
        if (!BrowserLinks.isWebPage(url)) {
            // 收藏或历史里的内容也只能是网页；下载链接照常交给新建下载。
            if (BrowserLinks.kindOf(url) == LinkKind.Download) downloads.openLink(url) else fail("other", "address is not a web page", url)
            return
        }
        prompts.guard.reset()
        if (refusesUnconfirmed(url)) return
        target = url
        failed = false
        view.loadUrl(url)
    }

    fun reload() {
        val pending = target
        prompts.guard.reset()
        // 还没有网页时没有可刷新的内容，重新打开正在等的那个。
        if ((failed || shownUrl == null) && pending != null) load(pending) else view.reload()
    }

    fun back() {
        if (keptPrevious) {
            failed = false
            target = shownUrl
            view.visibility = View.VISIBLE
            navigationChanged()
            return
        }
        failed = false
        if (view.canGoBack()) view.goBack()
    }

    fun forward() {
        failed = false
        if (view.canGoForward()) view.goForward()
    }

    fun stop() {
        view.stopLoading()
        if (!failed && shownUrl != null) view.visibility = View.VISIBLE
        loading = false
        navigationChanged()
    }

    fun setDesktopSite(on: Boolean) {
        if (on == desktopSite) return
        desktopSite = on
        view.settings.userAgentString = if (on) UserAgents.desktop(mobileAgent) else mobileAgent
        if (shownUrl != null) reload()
    }

    fun openExternal(id: String, allow: Boolean) = external.answer(id, allow)

    fun exitFullscreen() = chrome.exitFullscreen()

    fun setRunning(running: Boolean) {
        if (running == this.running) return
        this.running = running
        if (domain.engine.canMute) WebViewCompat.setAudioMuted(view, !running)
        if (running) {
            view.onResume()
            return
        }
        chrome.exitFullscreen()
        // `onPause` 不停止正在播放的声音；内嵌框架里的脚本碰不到，靠上面的静音。
        view.evaluateJavascript("document.querySelectorAll('video,audio').forEach(function(m){m.pause()})", null)
        view.onPause()
    }

    // ── 状态 ──

    fun restore(state: Bundle): Boolean {
        state.getStringArrayList(CONFIRMED_HOSTS)?.let(certificates::restore)
        displayed = view.restoreState(state) != null
        return displayed
    }

    fun snapshot(): Bundle? = Bundle().takeIf { view.saveState(it) != null }
        ?.apply { putStringArrayList(CONFIRMED_HOSTS, ArrayList(certificates.confirmedHosts)) }

    /** 界面刚接上：补齐新组件缺少的状态。 */
    fun announce(resourceVersion: String?) {
        if (failed) lastError?.let { emit("error", it) }
        if (chrome.isFullscreen) fullscreenChanged(true)
        announceClose()
        lastNavigation = null
        navigationChanged()
        if (resources.resume(resourceVersion)) resourcesChanged()
    }

    fun destroy() {
        if (isDestroyed) return
        isDestroyed = true
        onEvent = null
        main.removeCallbacksAndMessages(null)
        prompts.release()
        chrome.release()
        view.stopLoading()
        if (domain.destroyed(this)) view.clearSslPreferences()
        view.destroy()
    }

    /** 网页进程已经停止；同一进程里的其他标签页各自收到通知。 */
    fun rendererGone(crashed: Boolean) {
        AppDiagnostics.event("browser: renderer gone (crashed=$crashed)")
        if (isDestroyed) return
        isDestroyed = true
        prompts.release()
        chrome.release()
        main.removeCallbacksAndMessages(null)
        domain.crashed(this)
        onStopped?.invoke(this) ?: domain.discard(this)
        onEvent = null
        view.destroy()
    }

    // ── 导航 ──

    /** 将要请求一个文档，此时旧网页还在显示。@param document 是不是顶层网页。 */
    fun navigationStarting(url: String, method: String, document: Boolean) {
        if (isDestroyed) return
        downloads.requested(url, method)
        if (!document) return
        if (refusesUnconfirmed(url)) {
            view.stopLoading()
            return
        }
        scripting.expecting()
        target = url
        failed = false
        loading = true
        arriving = ArrayList()
        navigationChanged()
        // 服务器迟迟没有响应：先建标签页，让用户看到进度。
        if (opener != null && announcedUrl == null) main.postDelayed(::announceWindow, WINDOW_WAIT_MS)
    }

    /** 重定向或点击链接换了目标。 */
    fun retarget(url: String) {
        target = url
    }

    /** 新网页换了上来。 */
    fun committed(url: String) {
        if (!failed && refusesUnconfirmed(url)) view.stopLoading()
        if (!failed) {
            view.visibility = View.VISIBLE
            if (BrowserLinks.isWebPage(url)) displayed = true
            // 新窗口最初的空白页不能盖掉正在打开的地址。
            if (displayed) target = url
        }
        prompts.guard.arrivedAt(BrowserLinks.hostOf(url))
        press.image.clear()
        scripting.arrived()
        resources.clear()
        arriving?.forEach(::record)
        arriving = null
        scroll.reset()
        loading = !failed
        resourcesChanged()
        navigationChanged()
        announceWindow()
    }

    /** 让界面为这个新窗口建立标签页；知道地址之后才能通知。 */
    private fun announceWindow() {
        val from = opener ?: return
        val url = target ?: return
        if (isDestroyed || announcedUrl != null || !BrowserLinks.isWebPage(url)) return
        announcedUrl = url
        from.emit("openTab", mapOf("url" to url, "foreground" to true))
        domain.announced(this)
    }

    fun finished() {
        loading = false
        navigationChanged()
        if (!failed) lastState = snapshot()
    }

    fun navigationChanged() {
        if (navigationQueued) return
        navigationQueued = true
        main.postDelayed({
            navigationQueued = false
            val address = address
            val event = mapOf(
                "url" to address,
                "title" to if (failed) "" else view.title.orEmpty(),
                "loading" to loading,
                "progress" to if (loading) view.progress else 100,
                "canGoBack" to (keptPrevious || view.canGoBack()),
                "canGoForward" to view.canGoForward(),
                "security" to PageSecurity.of(address, certificates.isExcepted(address)).wire,
            )
            if (event != lastNavigation) {
                lastNavigation = event
                emit("navigation", event)
            }
        }, NAVIGATION_INTERVAL_MS)
    }

    /** 顶层网页打不开。系统自带的错误页不显示，由界面说明。 */
    fun fail(code: String, message: String, url: String) {
        if (failed) return
        failed = true
        loading = false
        target = url
        view.visibility = View.INVISIBLE
        val error = mapOf("code" to code, "message" to message, "url" to url)
        lastError = error
        emit("error", error)
        navigationChanged()
        announceWindow()
    }

    /** 服务器报错并且没有给出任何内容；有内容的错误页照常显示。 */
    fun failIfBlank(status: Int, url: String) {
        view.evaluateJavascript("document.body?document.body.childNodes.length:0") { count ->
            if (!isDestroyed && count == "0" && url == target) fail("http", status.toString(), url)
        }
    }

    fun isTarget(url: String) = url == target

    // ── 证书 ──

    fun certificateRefused(host: String, certificate: String, reason: String, url: String) {
        certificates.refuse(host, certificate, reason)
        fail("certificate", reason, url)
    }

    /** 别的标签页放行过的证书错误，WebView 不再报告：这个标签页首次访问时由这里说明。 */
    private fun refusesUnconfirmed(url: String): Boolean {
        val reason = certificates.refuseUnconfirmed(url) ?: return false
        failed = false
        fail("certificate", reason, url)
        return true
    }

    /** 用户在详情里选了「仅本次继续」：只对这个标签页里的这一张证书有效。 */
    fun proceedCertificate() {
        if (certificates.proceed()) reload()
    }

    // ── 链接 ──

    /** @return 是否已经处理，WebView 不再打开。 */
    fun openLink(url: String, byUser: Boolean, mainFrame: Boolean): Boolean {
        when (BrowserLinks.kindOf(url)) {
            LinkKind.Page -> return mainFrame && refusesUnconfirmed(url)
            LinkKind.Blocked -> Unit
            LinkKind.Download -> if (byUser || touch.unused) downloads.openLink(url)
            LinkKind.External -> {
                if (byUser || touch.unused) (opener ?: this).external.ask(url, mainFrame, byUser)
                touch.use()
            }
        }
        // 正在打开的地址重定向到这里：不会再有新网页换上来。
        if (mainFrame && arriving != null) abandonNavigation()
        // 界面还没有接手的新窗口没有内容可看。
        if (opener != null) closeIfBlank()
        return true
    }

    private fun abandonNavigation() {
        arriving = null
        loading = false
        target = shownUrl
        navigationChanged()
    }

    fun askExternal(id: String, url: String, label: String?, mainFrame: Boolean, byUser: Boolean) =
        emit("external", mapOf("id" to id, "url" to url, "appLabel" to label, "mainFrame" to mainFrame, "byUser" to byUser))

    // ── 下载 ──

    private fun downloadStarted(url: String, disposition: String?, mime: String?, size: Long) {
        // 发到网络上、还没换上来的跳转：下载地址多半是它重定向到的。
        val navigating = arriving != null
        // 目标是文件，当前网页不换。
        abandonNavigation()
        downloads.started(url, disposition, mime, size, navigating)
    }

    /** 说明没能取到文件，并给出所在网页。 */
    fun refuse(refusal: DownloadRefusal) {
        val reason = if (refusal == DownloadRefusal.InMemory) R.string.appBrowserInMemory else R.string.appBrowserPostOnly
        emitDownload(BrowserDownload.refused(newId(), pageUrl, refusal, activity.str(reason)))
    }

    /** 处理期间用户可能切走或关闭了标签页。 */
    fun emitDownload(request: Map<String, Any?>) =
        tell("download", request, "browser.captured", mapOf("request" to request))

    // ── 资源 ──

    /** WebView 发出的请求；网页脚本不可用时只有这一个来源。 */
    fun requested(seen: Observation) = report(PageReport.Resource(seen))

    fun report(report: PageReport) {
        if (isDestroyed) return
        when (report) {
            is PageReport.MediaPressed -> press.mediaPressed(report.url)
            is PageReport.Named -> downloads.named(report.url, report.name)
            is PageReport.Form -> downloads.submitted(report)
            is PageReport.Worker -> domain.partition(incognito).workers.register(report.scope)
            is PageReport.Tapped -> tapped(report.urls)
            PageReport.PageChanged -> {
                resources.clear()
                resourcesChanged()
            }
            else -> {
                arriving?.takeIf { it.size < PageResources.MAX_ITEMS }?.add(report)
                record(report)
                resourcesChanged()
            }
        }
    }

    private fun record(report: PageReport) {
        when (report) {
            is PageReport.Resource -> resources.observe(report.seen)
            is PageReport.Playlist -> {
                resources.observe(report.seen)
                resources.link(report.seen.url, report.children, report.segmentDirs)
            }
            is PageReport.Tracks -> report.seen.forEach(resources::observe)
            else -> Unit
        }
    }

    /** 组件命令 `addMedia`：插件脚本找到的音视频。 */
    fun addMedia(items: List<*>) {
        if (isDestroyed) return
        for (item in items.take(PageResources.MAX_ITEMS)) {
            val fields = item as? Map<*, *> ?: continue
            PageReport.listed(fields["url"] as? String, fields["title"] as? String, fields["mime"] as? String)
                ?.let(resources::observe)
        }
        resourcesChanged()
    }

    /** 网页可以伪造这条消息，是否算数见 [UserTouch.tap]。 */
    private fun tapped(urls: List<String>) {
        if (touch.tap(SystemClock.elapsedRealtime())) emit("mediaTap", mapOf("urls" to urls))
    }

    fun syncResources() {
        resources.invalidate()
        resourcesChanged()
    }

    private fun resourcesChanged() {
        if (resourcesQueued) return
        resourcesQueued = true
        main.postDelayed({
            resourcesQueued = false
            if (onEvent != null) resources.take()?.let { emit("resources", it.toWire()) }
        }, RESOURCES_INTERVAL_MS)
    }

    // ── 关闭 ──

    /** 网页调用了 `window.close()`，登录弹窗常在成功后这样做。用户自己打开的标签页不受网页控制。 */
    fun closedByScript() {
        if (openedByPage) requestClose(blank = false)
    }

    /** 从未显示过网页，只触发了下载。处理下载期间用户可能又打开了别的地址。 */
    fun closeIfBlank() {
        if (!displayed && !loading) requestClose(blank = true)
    }

    /** 请界面关掉这个标签页。 */
    fun requestClose(blank: Boolean) {
        if (isDestroyed || closing != null) return
        if (opener != null && announcedUrl == null) {
            // 界面还不知道有这个窗口。
            domain.discard(this)
            return
        }
        closing = blank
        announceClose()
    }

    /** 界面知道有这个窗口但还没有接手时，等接手后由 [announce] 再发。 */
    private fun announceClose() {
        val data = mapOf("blank" to (closing ?: return))
        tell("close", data, "browser.closed", data)
    }

    fun fullscreenChanged(on: Boolean) = emit("fullscreen", mapOf("on" to on))

    fun newId() = UUID.randomUUID().toString()

    /** 为 `window.open` 或新窗口链接准备的网页，加载后才知道是网页还是文件。 */
    fun openWindow(byUser: Boolean): BrowserPage {
        val page = BrowserPage(domain, surface, incognito, desktopSite, opener = opener ?: this)
        page.touch.unused = byUser
        domain.addPopup(page)
        return page
    }

    private companion object {
        const val CONFIRMED_HOSTS = "fluxdown.confirmedHosts"
        const val NAVIGATION_INTERVAL_MS = 60L
        const val RESOURCES_INTERVAL_MS = 300L

        /** 新窗口多半很快就知道是网页还是文件，超过这么久才先建标签页。 */
        const val WINDOW_WAIT_MS = 400L
        const val SCROLL_THRESHOLD_DP = 24
    }
}
