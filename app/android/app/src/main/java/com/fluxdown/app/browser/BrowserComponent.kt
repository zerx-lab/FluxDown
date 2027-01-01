package com.fluxdown.app.browser

import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.FrameLayout
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.i18n.str
import com.fluxdown.core.json.plainValue
import com.longbridge.nsh.NshComponent
import com.longbridge.nsh.NshComponentContext
import kotlinx.coroutines.launch

/**
 * 原生组件 `fluxdown.browser`：界面里的一个标签页。
 *
 * `url` 只是首次打开的地址：标签页有保存的状态时恢复状态，之后换地址用 `load` 命令，
 * 界面把 `navigation` 里的地址写回来不会重新加载。
 */
internal class BrowserComponent(
    private val context: NshComponentContext,
    val surface: HostSurface,
    private val domain: BrowserDomain,
) : NshComponent {
    private val main = Handler(Looper.getMainLooper())
    private val frame = FrameLayout(surface.activity)

    var tabId = ""
        private set
    private var url: String? = null
    private var resourceVersion: String? = null
    private var active = false
    private var incognito = false
    private var desktopSite = false
    private var underGlass = false

    /** 正在打开或已经打开的标签页。 */
    private var openedTab: String? = null
    private var forgotten = false
    private var ending = false
    private var destroyed = false
    private var scheduled = false

    /** 网页进程已经停止，等用户重新加载或切回来。 */
    private var stopped = false

    /** 系统 WebView 打不开这个标签页；用户重新加载时再试。 */
    private var unusable = false

    private class Waiting(val loads: Boolean, val run: (BrowserPage) -> Unit)

    /** 网页还没建好时收到的命令。 */
    private val waiting = ArrayList<Waiting>()

    var page: BrowserPage? = null
        private set

    val running get() = active && surface.visible.value

    /** 应用退到后台时仍为 true：最近任务的截图正是那时拍的。 */
    val showsIncognito get() = active && incognito

    private val visibility = surface.scope.launch { surface.visible.collect { domain.refresh() } }

    override fun view(): View = frame

    override fun setProp(name: String, value: Any?) {
        when (name) {
            "tabId" -> tabId = value as? String ?: ""
            "url" -> url = value as? String
            "resourceVersion" -> resourceVersion = value as? String
            "active" -> active = value == true
            "incognito" -> incognito = value == true
            "desktopSite" -> desktopSite = value == true
            "underGlass" -> {
                // 要赶在玻璃画第一帧之前，不等其他属性。
                underGlass = value == true
                page?.view?.setUnderGlass(underGlass)
                return
            }
            else -> return
        }
        // 属性逐个到达，凑齐之后再打开。
        if (scheduled) return
        scheduled = true
        main.post(::apply)
    }

    override fun command(name: String, args: Any?) {
        apply()
        val fields = args as? Map<*, *>
        when (name) {
            "load" -> (fields?.get("url") as? String)?.let { target -> navigate(loads = true) { it.load(target) } }
            "reload" -> navigate { it.reload() }
            "back" -> navigate { it.back() }
            "forward" -> navigate { it.forward() }
            "stop" -> page?.stop()
            "find" -> page?.view?.findAllAsync(fields?.get("text") as? String ?: "")
            "findNext" -> page?.view?.findNext(fields?.get("forward") != false)
            "clearFind" -> page?.view?.clearMatches()
            "proceedCertificate" -> page?.proceedCertificate()
            "openExternal" -> (fields?.get("id") as? String)?.let { page?.openExternal(it, fields["allow"] == true) }
            "exitFullscreen" -> page?.exitFullscreen()
            "scriptReply" -> (fields?.get("id") as? String)?.let { page?.scripting?.reply(it, fields["reply"] as? String) }
            "addMedia" -> (fields?.get("items") as? List<*>)?.let { page?.addMedia(it) }
            "syncResources" -> page?.syncResources()
        }
    }

    /** 标签页已关闭：释放时不再保存。 */
    fun forget() {
        forgotten = true
    }

    /** 界面即将销毁：网页不能留给之后的组件。 */
    fun end() {
        ending = true
    }

    /** 同一标签页的新组件已经出现：交出网页。[openedTab] 不变，这个组件不会再打开它。 */
    fun surrender(tab: String): BrowserPage? {
        if (openedTab != tab) return null
        return page?.also(::detach)
    }

    override fun destroy() {
        destroyed = true
        visibility.cancel()
        main.removeCallbacksAndMessages(null)
        close()
        domain.released(this)
    }

    // ── 打开与释放 ──

    private fun apply() {
        scheduled = false
        if (destroyed || tabId.isEmpty()) return
        if (openedTab != tabId) {
            close()
            open()
            return
        }
        page?.setDesktopSite(desktopSite)
        if (stopped && running) open() else domain.refresh()
    }

    private fun navigate(loads: Boolean = false, command: (BrowserPage) -> Unit) {
        val page = page
        if (page != null) {
            command(page)
            return
        }
        waiting += Waiting(loads, command)
        if (stopped || unusable) open()
    }

    private fun open() {
        val tab = tabId
        openedTab = tab
        forgotten = false
        stopped = false
        unusable = false
        domain.takeLive(tab, this)?.let {
            attach(it)
            return
        }
        surface.scope.launch {
            val usable = domain.engine.prepare()
            if (destroyed || openedTab != tab || page != null) return@launch
            when {
                !usable -> fail("the system WebView is not available", R.string.appBrowserUnavailable)
                incognito && !domain.engine.supportsIncognito ->
                    fail("the system WebView has no separate profiles", R.string.appBrowserNoIncognito)
                else -> show(tab)
            }
        }
    }

    private fun show(tab: String) {
        domain.opened(tab, incognito)
        domain.takeLive(tab, this)?.let {
            attach(it)
            return
        }
        val state = domain.takeSaved(tab)
        val adopted = if (state == null) domain.takePopup(url, incognito) else null
        val page = adopted ?: BrowserPage(domain, surface, incognito, desktopSite)
        val restored = state != null && page.restore(state)
        if (adopted == null && !restored && waiting.none { it.loads }) url?.let(page::load)
        attach(page)
    }

    /** 显示这个网页，并把它的现状告诉界面。 */
    private fun attach(page: BrowserPage) {
        this.page = page
        page.tabId = openedTab
        page.onEvent = ::emit
        page.onStopped = ::pageStopped
        frame.addView(page.view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        page.setDesktopSite(desktopSite)
        page.view.setUnderGlass(underGlass)
        domain.trim()
        domain.refresh()
        page.announce(resourceVersion)
        val commands = waiting.toList().also { waiting.clear() }
        commands.forEach { it.run(page) }
    }

    private fun detach(page: BrowserPage) {
        this.page = null
        page.onEvent = null
        frame.removeView(page.view)
    }

    /** 离开当前标签页：网页留给同一标签页的下一个组件。 */
    private fun close() {
        val tab = openedTab
        openedTab = null
        val page = page ?: return
        detach(page)
        when {
            tab == null || forgotten -> page.destroy()
            ending -> domain.saveAndDestroy(tab, page)
            else -> domain.keep(tab, page)
        }
    }

    /** 网页进程崩溃或被系统回收：这个 WebView 不能再用。在后台被回收的，切回来时自动恢复。 */
    private fun pageStopped(page: BrowserPage) {
        if (this.page !== page) return
        this.page = null
        val tab = openedTab
        if (tab != null && !forgotten) page.lastState?.let { domain.save(tab, it) }
        frame.removeView(page.view)
        stopped = true
        if (running) emit("error", mapOf("code" to "crashed", "message" to "", "url" to page.address))
    }

    private fun fail(message: String, text: Int) {
        unusable = true
        waiting.clear()
        AppDiagnostics.event("browser: $message")
        emit("error", mapOf("code" to "other", "message" to message, "text" to surface.activity.str(text), "url" to url.orEmpty()))
    }

    private fun emit(event: String, data: Map<String, Any?>) {
        if (!destroyed) context.emit(event, plainValue(data))
    }
}
