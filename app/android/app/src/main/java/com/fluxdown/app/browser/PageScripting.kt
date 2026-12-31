package com.fluxdown.app.browser

import android.net.Uri
import android.os.SystemClock
import androidx.webkit.JavaScriptExecutionWorld
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.ScriptHandler
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.FrameRoster
import com.fluxdown.core.browser.LinkHarvest
import com.fluxdown.core.browser.MatchPattern
import com.fluxdown.core.browser.PageLink
import com.fluxdown.core.browser.PageReport
import com.fluxdown.core.browser.PageScript
import com.fluxdown.core.browser.RateLimit
import com.fluxdown.core.browser.ScriptCalls
import com.fluxdown.core.browser.ScriptMessage
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 一个网页里注入的脚本与它们的消息：嗅探脚本，和插件的页面脚本。网页发来的一切不可信；插件脚本是哪个插件的，
 * 按哪个环境的监听器收到认定。只在主线程使用。
 */
internal class PageScripting(private val page: BrowserPage) {
    private val domain get() = page.domain
    private val view get() = page.view

    private var sniffer: ScriptHandler? = null
    private var sniffing: String? = null
    private val messages = RateLimit(MESSAGE_BURST, MESSAGES_PER_SECOND)

    /** 已经握过手、可以提问的框架。 */
    val frames = FrameRoster<JavaScriptReplyProxy, PageFiles.Frame>()

    private class Listening(val world: JavaScriptExecutionWorld, val rules: Set<String>)

    /** 插件脚本的注入，与每个插件的隔离环境（监听器在其中注册）。 */
    private val handlers = ArrayList<ScriptHandler>()
    private val worlds = HashMap<String, Listening>()
    private var injected: List<BrowserEngine.Injection> = emptyList()
    private val calls = ScriptCalls<JavaScriptReplyProxy>()

    private class Asking(val harvest: LinkHarvest<JavaScriptReplyProxy>, val done: CompletableDeferred<Unit>)

    private val asking = HashMap<Int, Asking>()
    private var lastAsk = 0

    /** 网页加载任何内容之前调用。 */
    fun install() {
        if (domain.engine.sniffer != null) {
            WebViewCompat.addWebMessageListener(view, SHELL_OBJECT, ANY_ORIGIN) { _, message, origin, isMainFrame, proxy ->
                if (!page.isDestroyed) received(message, origin, isMainFrame, proxy)
            }
        }
        updateSniffer()
        updateScripts()
    }

    private fun received(message: WebMessageCompat, origin: Uri, isMainFrame: Boolean, proxy: JavaScriptReplyProxy) {
        if (domain.files.received(page, message, origin.toString(), proxy) || linksReceived(message, proxy)) return
        // 解析之前就丢掉超出的，网页不能靠发消息拖慢界面。
        if (!messages.allow(SystemClock.elapsedRealtime())) return
        PageReport.parse(message.data, origin.toString(), isMainFrame, view.url)?.let(page::report)
    }

    // ── 换页 ──

    /** 将要请求新的顶层文档，旧网页还在显示。 */
    fun expecting() {
        calls.expecting()
        frames.expecting()
    }

    /** 新网页换了上来：旧文档的调用与框架作废，在等它们的不用再等。 */
    fun arrived() {
        calls.arrived()
        val lost = frames.arrived()
        if (lost.isEmpty()) return
        domain.files.lost(lost)
        // 结束等待会当场移出 asking。
        for (ask in asking.values.toList()) {
            lost.forEach { ask.harvest.lost(it.proxy) }
            if (ask.harvest.complete) ask.done.complete(Unit)
        }
    }

    /** 嗅探脚本或它的配置换了：下次载入网页生效。 */
    fun updateSniffer() {
        val script = domain.engine.sniffer ?: return
        if (script === sniffing) return
        sniffer?.remove()
        sniffer = WebViewCompat.addDocumentStartJavaScript(view, script, ANY_ORIGIN)
        sniffing = script
    }

    /** 整体换掉插件脚本，下次载入网页生效。无痕标签页不运行它们。 */
    fun updateScripts() {
        if (page.incognito) return
        val next = domain.engine.pageScripts
        if (next === injected) return
        injected = next
        handlers.forEach { it.remove() }
        handlers.clear()
        // 插件的监听器只开给它的脚本会去的网站。
        val wanted = next.filter { it.script.isolated && it.script.originRules.isNotEmpty() }
            .groupBy({ it.script.identity }, { it.script.originRules })
            .mapValues { MatchPattern.merge(it.value) }
        worlds.entries.removeAll { (identity, listening) ->
            (wanted[identity] != listening.rules).also { stale ->
                if (stale) WebViewCompat.removeWebMessageListener(view, listening.world, SCRIPT_OBJECT)
            }
        }
        for (injection in next) {
            val script = injection.script
            // 推不出来源规则的脚本不注入。
            if (script.originRules.isEmpty()) continue
            try {
                handlers += if (script.isolated) {
                    WebViewCompat.addJavaScriptOnEvent(
                        view, injection.source, WebViewCompat.INJECTION_EVENT_DOCUMENT_START, script.originRules,
                        world(script, wanted.getValue(script.identity)),
                    )
                } else {
                    WebViewCompat.addDocumentStartJavaScript(view, injection.source, script.originRules)
                }
            } catch (_: IllegalArgumentException) {
                // WebView 不认的来源规则：宁可不注入，也不放宽。
                AppDiagnostics.event("browser: page script origin rules rejected")
            }
        }
    }

    private fun world(script: PageScript, rules: Set<String>): JavaScriptExecutionWorld = worlds.getOrPut(script.identity) {
        val identity = script.identity
        val world = WebViewCompat.getExecutionWorld(view, script.worldName)
        WebViewCompat.addWebMessageListener(view, SCRIPT_OBJECT, rules, world) { _, message, origin, isMainFrame, proxy ->
            scriptCalled(identity, message, origin, isMainFrame, proxy)
        }
        Listening(world, rules)
    }.world

    // ── 插件脚本的调用 ──

    private fun scriptCalled(
        identity: String, message: WebMessageCompat, origin: Uri, isMainFrame: Boolean, proxy: JavaScriptReplyProxy,
    ) {
        if (page.isDestroyed || message.type != WebMessageCompat.TYPE_STRING) return
        val call = ScriptMessage.parse(message.data) ?: return
        val source = BrowserLinks.originOf(origin.toString())
        // 内嵌框架只知道来源；脚本自报的地址不采用。
        val address = view.url?.takeIf { isMainFrame && BrowserLinks.originOf(it) == source }
        val url = address ?: "$source/"
        // 插件源码能跳出包装函数，绕过运行时自己的判断：按外壳得到的地址再核对一次。
        val allowed = source != null && injected.any {
            it.script.identity == identity && it.script.isolated && it.script.runsOn(url, address == null, isMainFrame)
        }
        val id = if (allowed && page.onEvent != null) calls.open(proxy, call.seq) else null
        if (id == null) {
            proxy.postMessage(ScriptMessage.reply(call.seq, null))
            return
        }
        page.emit("scriptCall", mapOf("id" to id, "identity" to identity, "url" to url, "message" to call.message))
    }

    /** 组件命令 `scriptReply`。 */
    fun reply(id: String, reply: String?) {
        val call = calls.close(id) ?: return
        call.target.postMessage(ScriptMessage.reply(call.seq, reply))
    }

    // ── 链接 ──

    /** 本页所有框架里的链接；迟迟不答的框架不等。 */
    suspend fun links(): List<PageLink> {
        val targets = frames.values.map { it.proxy }
        if (targets.isEmpty()) return emptyList()
        val ask = Asking(LinkHarvest(++lastAsk, targets), CompletableDeferred())
        val id = ask.harvest.id
        asking[id] = ask
        try {
            val command = LinkHarvest.command(id)
            targets.forEach { it.postMessage(command) }
            withTimeoutOrNull(LINKS_TIMEOUT_MS) { ask.done.await() }
        } finally {
            asking.remove(id)
        }
        return ask.harvest.links
    }

    /** @return 是不是链接的答复；是则已经处理。 */
    private fun linksReceived(message: WebMessageCompat, proxy: JavaScriptReplyProxy): Boolean {
        if (message.type != WebMessageCompat.TYPE_STRING || !LinkHarvest.isReply(message.data)) return false
        // 没有向它要时不解析。
        if (asking.values.none { it.harvest.asks(proxy) }) return true
        val reply = LinkHarvest.parse(message.data.orEmpty()) ?: return true
        val ask = asking[reply.id] ?: return true
        ask.harvest.accept(proxy, reply)
        if (ask.harvest.complete) ask.done.complete(Unit)
        return true
    }

    private companion object {
        const val SHELL_OBJECT = "fluxdownPage"
        const val SCRIPT_OBJECT = "fluxdownScripts"
        val ANY_ORIGIN = setOf("*")
        const val LINKS_TIMEOUT_MS = 1_000L

        /** 资源很多的网页一次也就上千条。 */
        const val MESSAGE_BURST = 1_000
        const val MESSAGES_PER_SECOND = 100
    }
}
