package com.fluxdown.app.browser

import android.annotation.SuppressLint
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.webkit.CookieManager
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewRenderProcess
import androidx.webkit.WebViewRenderProcessClient
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.browser.BrowserDownload
import com.fluxdown.core.browser.BrowserLink
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.ContentDisposition
import com.fluxdown.core.browser.DownloadRefusal
import com.fluxdown.core.browser.LinkKind
import com.fluxdown.core.browser.Observation
import com.fluxdown.core.browser.PageReport
import com.fluxdown.core.browser.PageResources
import com.fluxdown.core.browser.PageSecurity
import com.fluxdown.core.browser.RateLimit
import com.fluxdown.core.browser.RecentPosts
import com.fluxdown.core.browser.ResourceKind
import com.fluxdown.core.browser.ScrollDirection
import com.fluxdown.core.browser.SiteLogins
import com.fluxdown.core.browser.RecentByUrl
import com.fluxdown.core.browser.TabCertificates
import com.fluxdown.core.browser.UserAgents
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.capture.IntentContent
import com.fluxdown.core.capture.IntentIntake
import com.fluxdown.core.capture.IntentRequest
import java.util.UUID

/** 一个网页：WebView 与它的导航、资源、下载。界面收到的内容都从 [onEvent] 发出。只在主线程使用。 */
internal class BrowserPage(
    val domain: BrowserDomain,
    val surface: HostSurface,
    val incognito: Boolean,
    private var desktopSite: Boolean,
    /** 打开这个新窗口的网页；界面接手之后不再需要。 */
    private var opener: BrowserPage? = null,
) {
    val activity: ComponentActivity get() = surface.activity
    val view = PageView(surface.activity, incognito)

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
    private val cookies: CookieManager = domain.engine.assignProfile(view, incognito)
    private val mobileAgent: String = view.settings.userAgentString
    private val resources = PageResources()
    private val scroll = ScrollDirection((SCROLL_THRESHOLD_DP * activity.resources.displayMetrics.density).toInt())
    private val external = ExternalApps(this)
    private val chrome = PageChrome(this)
    val prompts = PagePrompts(this)
    val certificates = TabCertificates(domain.partition(incognito).certificates)
    val logins: SiteLogins get() = domain.partition(incognito).logins
    private val messages = RateLimit(MESSAGE_BURST, MESSAGES_PER_SECOND)
    private val posts = RecentPosts()

    /** 这个网页提交过的表单，与点过的下载链接上写的文件名。 */
    private val forms = RecentByUrl<PageReport.Form>(MAX_RECENT)
    private val names = RecentByUrl<String>(MAX_RECENT)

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
    private var destroyed = false
    private var acted = false

    /** 由网页打开；界面接手之后 [opener] 已经清空。 */
    private val openedByPage = opener != null

    /** 已经要求界面关掉标签页；值见契约 §3.11 `close` 的 `blank`。 */
    private var closing: Boolean? = null

    private var lastNavigation: Map<String, Any?>? = null
    private var navigationQueued = false
    private var resourcesQueued = false
    private var longPressedAt = 0L
    private var pressedMedia: Pair<String, Long>? = null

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
        view.onAct = { acted = true }
        view.onScroll = { y, atEnd, byUser -> scroll.moved(y, atEnd, byUser)?.let { emit("scroll", mapOf("direction" to it)) } }
        view.webViewClient = PageClient(this)
        view.webChromeClient = chrome
        view.setDownloadListener { url, _, disposition, mime, size -> downloadStarted(url, disposition, mime, size) }
        view.setOnLongClickListener { longPressed() }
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
        if (domain.engine.canStopPages) WebViewCompat.setWebViewRenderProcessClient(view, HangWatch())
        val script = domain.engine.sniffer ?: return
        WebViewCompat.addWebMessageListener(view, SHELL_OBJECT, ANY_ORIGIN) { _, message, origin, isMainFrame, proxy ->
            if (destroyed || domain.files.received(this, message, origin.toString(), proxy)) return@addWebMessageListener
            // 解析之前就丢掉超出的，网页不能靠发消息拖慢界面。
            if (!messages.allow(SystemClock.elapsedRealtime())) return@addWebMessageListener
            PageReport.parse(message.data, origin.toString(), isMainFrame, view.url)?.let(::report)
        }
        WebViewCompat.addDocumentStartJavaScript(view, script, ANY_ORIGIN)
    }

    private inner class HangWatch : WebViewRenderProcessClient() {
        override fun onRenderProcessUnresponsive(view: WebView, renderer: WebViewRenderProcess?) {
            // 停止之后由 [rendererGone] 走崩溃恢复。
            if (renderer != null && isInteractive) prompts.unresponsive { renderer.terminate() }
        }

        override fun onRenderProcessResponsive(view: WebView, renderer: WebViewRenderProcess?) = prompts.responsive()
    }

    fun applySettings() {
        cookies.setAcceptThirdPartyCookies(view, domain.allowsThirdPartyCookies)
        view.settings.javaScriptCanOpenWindowsAutomatically = domain.allowsPopups
    }

    private fun emit(event: String, data: Map<String, Any?>) {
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
            if (BrowserLinks.kindOf(url) == LinkKind.Download) openDownloadLink(url) else fail("other", "address is not a web page", url)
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

    /** 界面刚接上：把现状完整地说一遍。 */
    fun announce() {
        if (failed) lastError?.let { emit("error", it) }
        if (chrome.isFullscreen) fullscreenChanged(true)
        announceClose()
        lastNavigation = null
        navigationChanged()
        resources.invalidate()
        resourcesChanged()
    }

    fun destroy() {
        if (destroyed) return
        destroyed = true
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
        if (destroyed) return
        destroyed = true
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
        if (destroyed) return
        posts.requested(url, method)
        if (!document) return
        if (refusesUnconfirmed(url)) {
            view.stopLoading()
            return
        }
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
        if (destroyed || announcedUrl != null || !BrowserLinks.isWebPage(url)) return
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
            if (!destroyed && count == "0" && url == target) fail("http", status.toString(), url)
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
            LinkKind.Download -> if (byUser || acted) openDownloadLink(url)
            LinkKind.External -> {
                if (byUser || acted) (opener ?: this).external.ask(url, mainFrame, byUser)
                acted = false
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

    private fun openDownloadLink(url: String) {
        val request = IntentIntake.parse(IntentContent(action = "android.intent.action.VIEW", data = url))
        val downloads = (request as? IntentRequest.Links)?.downloads ?: return
        val page = opener ?: this
        acted = false
        domain.capture.offerBrowser(listOf(downloads), ::closeIfBlank) { page.emitDownload(it.toWire()) }
    }

    // ── 下载 ──

    private fun downloadStarted(url: String, disposition: String?, mime: String?, size: Long) {
        // 目标是文件，当前网页不换。
        abandonNavigation()
        val from = opener
        (from ?: this).deliverDownload(url, disposition, mime, size, posted = url in posts, done = ::closeIfBlank)
        // 界面还不知道的窗口不用等处理完。
        if (from != null && announcedUrl == null) domain.discard(this)
    }

    /** [done] 在下载已建好或已交给界面之后调用。 */
    private fun deliverDownload(url: String, disposition: String?, mime: String?, size: Long, posted: Boolean, done: () -> Unit) {
        // 上次下载之后用户没有碰过网页：不让网页自己连续下载。
        val unprompted = !acted
        acted = false
        val form = if (posted) recentForm(url) else null
        val name = disposition?.let(ContentDisposition::fileName)
        // 简单的表单由引擎照样提交一次，其余的只有网页自己拿得到。
        when (BrowserLinks.refusal(url, if (posted && form?.body == null) "POST" else "GET")) {
            null -> Unit
            DownloadRefusal.PostOnly if form == null -> {
                if (!unprompted) refuse(DownloadRefusal.PostOnly)
                done()
                return
            }
            else -> {
                domain.files.offer(this, url, listOf(name), mime, form, prompted = !unprompted, done)
                return
            }
        }
        val kind = ResourceKind.of(url, mime?.substringBefore(';')?.trim()?.lowercase()?.ifEmpty { null })
        val download = BrowserDownload.of(
            url, name ?: BrowserDownload.chosenName(names[url], url), kind, view.settings.userAgentString,
            cookies.getCookie(url), BrowserDownload.referer(url, pageUrl), logins.authorization(url), unprompted, size, form,
        )
        domain.capture.offerBrowser(listOf(listOf(download)), done) { emitDownload(it.toWire()) }
    }

    /** 表单可能由打开这个窗口的网页提交。 */
    private fun recentForm(url: String): PageReport.Form? =
        forms[url] ?: domain.pagesLike(this).firstNotNullOfOrNull { it.forms[url] }

    /** 说明没能取到文件，并给出所在网页。 */
    fun refuse(refusal: DownloadRefusal) {
        val reason = if (refusal == DownloadRefusal.InMemory) R.string.appBrowserInMemory else R.string.appBrowserPostOnly
        emitDownload(BrowserDownload.refused(newId(), pageUrl, refusal, activity.str(reason)))
    }

    /** 用户在资源列表或长按菜单里点了「下载」（契约 `browser.download`）。 */
    fun download(items: List<BrowserLink>) {
        val (inMemory, links) = items.distinctBy { it.url }.partition { BrowserLinks.refusal(it.url, "GET") != null }
        if (items.size > ExternalIntake.MAX_URLS || links.any { BrowserLinks.saveable(it.url) == null }) {
            throw BridgeException.invalid("items cannot be downloaded")
        }
        for ((url, name) in inMemory) domain.files.offer(this, url, listOf(name), mime = null, form = null, prompted = true) {}
        if (links.isEmpty()) return
        val userAgent = view.settings.userAgentString
        val downloads = links.map { (url, name, size) ->
            val known = resources.find(url)
            BrowserDownload.of(
                url, BrowserDownload.chosenName(name, url) ?: known?.name, known?.kind ?: ResourceKind.of(url, null),
                userAgent, cookies.getCookie(url), BrowserDownload.referer(url, known?.referer ?: pageUrl), logins.authorization(url),
                // 只取一段的地址也会找到同一个资源，但那是这一段的大小。
                size = size ?: known?.takeIf { it.url == url }?.size,
            )
        }
        domain.capture.offerBrowser(downloads.map(::listOf)) { emitDownload(it.toWire()) }
    }

    /** 处理期间用户可能切走或关闭了标签页。 */
    fun emitDownload(request: Map<String, Any?>) =
        tell("download", request, "browser.captured", mapOf("request" to request))

    // ── 资源 ──

    /** WebView 发出的请求；网页脚本不可用时只有这一个来源。 */
    fun requested(seen: Observation) = report(PageReport.Resource(seen))

    private fun report(report: PageReport) {
        if (destroyed) return
        when (report) {
            is PageReport.MediaPressed -> mediaPressed(report.url)
            is PageReport.Named -> names[report.url] = report.name
            is PageReport.Form -> forms[report.url] = report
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
            else -> Unit
        }
    }

    private fun resourcesChanged() {
        if (resourcesQueued) return
        resourcesQueued = true
        main.postDelayed({
            resourcesQueued = false
            if (onEvent != null) resources.take()?.let { emit("resources", it.toWire()) }
        }, RESOURCES_INTERVAL_MS)
    }

    // ── 长按 ──

    private fun longPressed(): Boolean {
        val hit = view.hitTestResult
        val image = hit.extra.takeIf { hit.type == WebView.HitTestResult.IMAGE_TYPE || hit.type == WebView.HitTestResult.SRC_IMAGE_ANCHOR_TYPE }
        val isLink = hit.type == WebView.HitTestResult.SRC_ANCHOR_TYPE || hit.type == WebView.HitTestResult.SRC_IMAGE_ANCHOR_TYPE
        if (image == null && !isLink) {
            // 音视频由网页脚本认出，与这个回调谁先谁后不定；其余交给系统选择文字。
            longPressedAt = SystemClock.elapsedRealtime()
            pressedMedia?.let { (url, at) -> if (isRecent(at)) emitMediaPress(url) }
            return false
        }
        val reply = Handler(Looper.getMainLooper()) { message ->
            if (!destroyed) {
                val link = message.data.getString("url").takeIf { isLink }
                emitLongPress(link, image, null, message.data.getString("title")?.trim()?.take(MAX_TEXT)?.ifEmpty { null })
            }
            true
        }
        view.requestFocusNodeHref(reply.obtainMessage())
        return true
    }

    /** 网页可以伪造这条消息，只有用户刚刚长按过才算数。 */
    private fun mediaPressed(url: String) {
        if (isRecent(longPressedAt)) emitMediaPress(url) else pressedMedia = url to SystemClock.elapsedRealtime()
    }

    private fun emitMediaPress(url: String) {
        longPressedAt = 0
        pressedMedia = null
        emitLongPress(null, null, url, null)
    }

    private fun isRecent(at: Long) = at != 0L && SystemClock.elapsedRealtime() - at < LONG_PRESS_MATCH_MS

    private fun emitLongPress(link: String?, image: String?, media: String?, text: String?) {
        val event = mapOf(
            "link" to BrowserLinks.saveable(link), "image" to BrowserLinks.saveable(image), "media" to BrowserLinks.saveable(media),
        )
        if (event.values.any { it != null }) emit("longPress", event + ("text" to text))
    }

    // ── 关闭 ──

    /** 网页调用了 `window.close()`，登录弹窗常在成功后这样做。用户自己打开的标签页不受网页控制。 */
    fun closedByScript() {
        if (openedByPage) requestClose(blank = false)
    }

    /** 从未显示过网页，只触发了下载。处理下载期间用户可能又打开了别的地址。 */
    private fun closeIfBlank() {
        if (!displayed && !loading) requestClose(blank = true)
    }

    /** 请界面关掉这个标签页。 */
    fun requestClose(blank: Boolean) {
        if (destroyed || closing != null) return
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
        page.acted = byUser
        domain.addPopup(page)
        return page
    }

    private companion object {
        const val SHELL_OBJECT = "fluxdownPage"
        const val CONFIRMED_HOSTS = "fluxdown.confirmedHosts"
        val ANY_ORIGIN = setOf("*")
        const val NAVIGATION_INTERVAL_MS = 60L
        const val RESOURCES_INTERVAL_MS = 300L
        const val LONG_PRESS_MATCH_MS = 1_000L

        /** 新窗口多半很快就知道是网页还是文件，超过这么久才先建标签页。 */
        const val WINDOW_WAIT_MS = 400L

        /** 资源很多的网页一次也就上千条。 */
        const val MESSAGE_BURST = 1_000
        const val MESSAGES_PER_SECOND = 100
        const val SCROLL_THRESHOLD_DP = 24
        const val MAX_TEXT = 500
        const val MAX_RECENT = 16
    }
}

/** 报告触摸与滚动的 WebView。 */
@SuppressLint("ViewConstructor")
internal class PageView(activity: ComponentActivity, private val incognito: Boolean) : WebView(activity) {
    var onAct: (() -> Unit)? = null
    var onScroll: ((y: Int, atEnd: Boolean, byUser: Boolean) -> Unit)? = null
    private var touching = false

    /** 最近一次由用户引起的滚动。松手后的惯性滚动接连不断，一旦断开，之后的就是网页自己滚的。 */
    private var userScrollAt = 0L

    /**
     * 菜单与提示条的玻璃底要取网页的画面。没有自己的图层时，网页会在同一帧里按另一种尺寸再画一次，画面随之整片闪没。
     * NSH 只给它自带的 `<WebView>` 临时加图层，认不出这里的。不常驻：多一层，滚动与动画的每一帧都更慢。
     */
    fun setUnderGlass(on: Boolean) = setLayerType(if (on) LAYER_TYPE_HARDWARE else LAYER_TYPE_NONE, null)

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                touching = true
                onAct?.invoke()
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> touching = false
        }
        return super.onTouchEvent(event)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (event.actionMasked == MotionEvent.ACTION_SCROLL) userScrollAt = SystemClock.uptimeMillis()
        return super.onGenericMotionEvent(event)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.action == KeyEvent.ACTION_DOWN) {
            userScrollAt = SystemClock.uptimeMillis()
            onAct?.invoke()
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        val connection = super.onCreateInputConnection(outAttrs)
        if (incognito) outAttrs.imeOptions = outAttrs.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        return connection
    }

    override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
        super.onScrollChanged(l, t, oldl, oldt)
        val now = SystemClock.uptimeMillis()
        val byUser = touching || now - userScrollAt < SCROLL_GAP_MS
        if (byUser) userScrollAt = now
        onScroll?.invoke(t, t + height >= computeVerticalScrollRange() - 1, byUser)
    }

    private companion object {
        const val SCROLL_GAP_MS = 150L
    }
}
