package com.fluxdown.app.browser

import android.os.Looper
import android.webkit.CookieManager
import android.webkit.GeolocationPermissions
import android.webkit.ServiceWorkerClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebStorage
import android.webkit.WebView
import androidx.core.content.ContextCompat
import androidx.webkit.ProfileStore
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.ServiceWorkerClientCompat
import androidx.webkit.ServiceWorkerControllerCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostContext
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.browser.BrowserProxy
import com.fluxdown.core.browser.PageScript
import com.fluxdown.core.browser.SnifferScript
import java.io.File
import java.io.IOException
import java.util.UUID
import kotlin.coroutines.resume
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 进程内共用的 WebView 能力：系统支持什么、网页脚本、Service Worker 的请求、代理与无痕数据分区。
 *
 * 载入 WebView 要占用不少内存，第一次用到浏览器之前不碰它。
 *
 * @param onWorkerRequest Service Worker 发出的请求，在后台线程调用。
 */
internal class BrowserEngine(
    private val context: HostContext,
    private val onWorkerRequest: (incognito: Boolean, request: WebResourceRequest) -> Unit,
) {
    private val app = context.app
    private val proxyKnown = CompletableDeferred<Unit>()

    /** 正在生效的代理设置；决定登录代理时用哪个账号。 */
    private var proxy: BrowserProxy = BrowserProxy.System
    private var overridden = false

    /** 本次无痕会话的数据分区；全部无痕标签页关闭后作废。 */
    private var incognitoProfile: String? = null

    /** 拼好配置、注入网页的嗅探脚本；系统不支持时为 null，视频识别退回请求级。 */
    var sniffer: String? = null
        private set

    /** 嗅探脚本的源码与界面给的配置。 */
    private var snifferSource: String? = null
    private var snifferConfig: String? = null

    /** 插件页面脚本的运行时；系统不支持隔离环境时为 null。 */
    private var runtime: String? = null
    private var scripts: List<PageScript> = emptyList()

    class Injection(val script: PageScript, val source: String)

    /** 注入网页的插件脚本。 */
    var pageScripts: List<Injection> = emptyList()
        private set

    /** 用过无痕分区、还没有从磁盘删除时存在；没有它就不必为清理载入 WebView。 */
    private val incognitoMarker = File(app.noBackupFilesDir, "browser_incognito")

    /** 删除上次进程留下的无痕数据。已载入的分区删不掉，必须先于本次的第一个无痕网页。 */
    private val leftovers = context.scope.async(start = CoroutineStart.LAZY) {
        if (!supportsIncognito) return@async
        val store = ProfileStore.getInstance()
        for (name in store.allProfileNames) if (name.startsWith(INCOGNITO_PREFIX)) store.deleteProfile(name)
        withContext(Dispatchers.IO) { incognitoMarker.delete() }
    }

    private val prepared = context.scope.async(start = CoroutineStart.LAZY) {
        leftovers.await()
        if (sniffs) {
            snifferSource = asset(SNIFFER)
            composeSniffer()
            if (supports(WebViewFeature.JS_INJECTION_IN_FRAME_AND_WORLD)) {
                runtime = asset(PAGE_SCRIPT)
                composeScripts()
            }
        }
        watchWorkers()
        context.scope.launch { followProxy() }
        // 首个网页不能抢在代理之前发出请求。
        if (withTimeoutOrNull(PROXY_TIMEOUT_MS) { proxyKnown.await() } == null) {
            AppDiagnostics.event("browser: proxy settings not available yet")
        }
    }

    private suspend fun asset(name: String): String =
        withContext(Dispatchers.IO) { app.assets.open(name).use { it.readBytes().decodeToString() } }

    /** `browser.configure`。@return 脚本是否变了，已有的网页要换掉注入。 */
    fun configure(config: String): Boolean {
        if (!SnifferScript.isConfig(config)) throw BridgeException.invalid("the sniffer configuration must be a JSON object")
        if (config == snifferConfig) return false
        snifferConfig = config
        composeSniffer()
        return true
    }

    /** `browser.setScripts`。@return 脚本是否变了。 */
    fun setScripts(next: List<PageScript>): Boolean {
        if (next == scripts) return false
        scripts = next
        composeScripts()
        return true
    }

    private fun composeSniffer() {
        sniffer = snifferSource?.let { SnifferScript.compose(it, snifferConfig) }
    }

    private fun composeScripts() {
        val runtime = runtime ?: return
        pageScripts = scripts.map { Injection(it, it.compose(runtime)) }
    }

    /** 看得到 Service Worker 发出的请求。 */
    val watchesWorkers by lazy {
        supports(WebViewFeature.SERVICE_WORKER_BASIC_USAGE) && supports(WebViewFeature.SERVICE_WORKER_SHOULD_INTERCEPT_REQUEST)
    }

    /** 默认数据分区的 Service Worker；只旁观，恒返回 null。 */
    private fun watchWorkers() {
        if (!watchesWorkers) return
        ServiceWorkerControllerCompat.getInstance().setServiceWorkerClient(object : ServiceWorkerClientCompat() {
            override fun shouldInterceptRequest(request: WebResourceRequest): WebResourceResponse? {
                onWorkerRequest(false, request)
                return null
            }
        })
    }

    /** 上次有无痕数据没删完时，等应用打开并空闲下来再清理，不必等用户进入浏览器。 */
    fun start() {
        context.scope.launch {
            context.ui.foreground.first { it }
            if (!withContext(Dispatchers.IO) { incognitoMarker.exists() }) return@launch
            delay(CLEANUP_DELAY_MS)
            suspendCancellableCoroutine { idle ->
                Looper.myQueue().addIdleHandler {
                    idle.resume(Unit)
                    false
                }
            }
            leftovers.await()
        }
    }

    /** 系统 WebView 的版本；没有安装或已停用时为 null。 */
    private val version: String? get() = WebViewCompat.getCurrentWebViewPackage(app)?.versionName

    /** 这台手机有没有可用的 WebView；只查安装情况，不载入它。 */
    val available: Boolean get() = version != null

    private val sniffs get() = supports(WebViewFeature.DOCUMENT_START_SCRIPT) && supports(WebViewFeature.WEB_MESSAGE_LISTENER)

    val supportsIncognito get() = supports(WebViewFeature.MULTI_PROFILE)

    val canMute by lazy { supports(WebViewFeature.MUTE_AUDIO) }

    /** 网页脚本可以直接发来字节，不用转成 base64。 */
    val canSendBytes by lazy { supports(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER) }

    /** 能发现网页没有响应，并且能停止它。 */
    val canStopPages by lazy {
        supports(WebViewFeature.WEB_VIEW_RENDERER_CLIENT_BASIC_USAGE) && supports(WebViewFeature.WEB_VIEW_RENDERER_TERMINATE)
    }

    private fun supports(feature: String) = available && WebViewFeature.isFeatureSupported(feature)

    suspend fun features(): Map<String, Any> {
        val version = version ?: return mapOf(
            "incognito" to false, "proxy" to false, "pageSniffer" to false, "pageScripts" to false, "webViewVersion" to "",
        )
        prepared.await()
        return mapOf(
            "incognito" to supportsIncognito,
            // 没有指定代理时网页与下载本来就走同一个出口。
            "proxy" to when (proxy) {
                BrowserProxy.System -> true
                BrowserProxy.Unsupported -> false
                is BrowserProxy.Override -> supports(WebViewFeature.PROXY_OVERRIDE)
            },
            "pageSniffer" to (sniffer != null),
            "pageScripts" to (runtime != null),
            "webViewVersion" to version,
        )
    }

    /** 创建网页之前调用。@return 这台手机有没有可用的 WebView。 */
    suspend fun prepare(): Boolean {
        if (!available) return false
        prepared.await()
        return true
    }

    /** 选定 [view] 的数据分区，必须是对它的第一个调用。@return 它使用的 Cookie。 */
    fun assignProfile(view: WebView, incognito: Boolean): CookieManager {
        if (!incognito) return CookieManager.getInstance()
        val current = incognitoProfile
        val name = current ?: (INCOGNITO_PREFIX + UUID.randomUUID()).also {
            incognitoProfile = it
            context.scope.launch { markIncognito() }
        }
        val profile = ProfileStore.getInstance().getOrCreateProfile(name)
        WebViewCompat.setProfile(view, name)
        // 每个分区有自己的 Service Worker。
        if (current == null && watchesWorkers) {
            profile.serviceWorkerController.setServiceWorkerClient(object : ServiceWorkerClient() {
                override fun shouldInterceptRequest(request: WebResourceRequest): WebResourceResponse? {
                    onWorkerRequest(true, request)
                    return null
                }
            })
        }
        return profile.cookieManager
    }

    private suspend fun markIncognito() = withContext(Dispatchers.IO) {
        try {
            incognitoMarker.createNewFile()
        } catch (e: IOException) {
            // 下次进入浏览器时仍会清理。
            AppDiagnostics.event("browser: cannot mark incognito data (${e.javaClass.simpleName})")
        }
    }

    /** 把内存里的 Cookie 写进磁盘；还没用到 WebView 时没有可写的。 */
    suspend fun saveCookies() {
        if (!prepared.isCompleted || !available) return
        withContext(Dispatchers.IO) { CookieManager.getInstance().flush() }
    }

    /** 最后一个无痕标签页已关闭：清空它们留下的数据。已载入的分区要到下次启动才能删除，之后不再使用。 */
    fun endIncognito() {
        val name = incognitoProfile ?: return
        incognitoProfile = null
        val profile = ProfileStore.getInstance().getOrCreateProfile(name)
        profile.cookieManager.removeAllCookies(null)
        profile.webStorage.deleteAllData()
        profile.geolocationPermissions.clearAll()
        clearCache { WebViewCompat.setProfile(it, name) }
    }

    suspend fun clear(cookies: Boolean, storage: Boolean, cache: Boolean) {
        if (!prepare()) return
        if (cookies) {
            val manager = CookieManager.getInstance()
            suspendCancellableCoroutine { done -> manager.removeAllCookies { done.resume(Unit) } }
            withContext(Dispatchers.IO) { manager.flush() }
        }
        if (storage) {
            WebStorage.getInstance().deleteAllData()
            GeolocationPermissions.getInstance().clearAll()
        }
        if (cache) clearCache {}
    }

    /** 清缓存只能经由一个 WebView，作用于它所在的整个分区。 */
    private fun clearCache(assign: (WebView) -> Unit) {
        val view = WebView(app)
        assign(view)
        view.clearCache(true)
        view.destroy()
    }

    // ── 代理 ──

    /** 代理要求登录时的账号；[host] 不是当前代理时为 null。 */
    fun proxyLogin(host: String): BrowserProxy.Endpoint? =
        (proxy as? BrowserProxy.Override)?.endpoint?.takeIf { it.host.equals(host, ignoreCase = true) }

    /** 跟随这台手机的全局代理；其他主机的代理地址只在它自己的网络里有意义。 */
    private suspend fun followProxy() {
        context.hosts.local.state.map { it.config }.filter { it.isNotEmpty() }
            .map(BrowserProxy::of).distinctUntilChanged()
            .collect {
                proxy = applyProxy(it)
                proxyKnown.complete(Unit)
            }
    }

    private suspend fun applyProxy(next: BrowserProxy): BrowserProxy {
        if (!supports(WebViewFeature.PROXY_OVERRIDE)) return next
        if (next !is BrowserProxy.Override) {
            restoreSystemProxy()
            return next
        }
        val builder = ProxyConfig.Builder()
        if (next.rules.isEmpty()) builder.addDirect()
        next.rules.forEach(builder::addProxyRule)
        next.bypass.forEach(builder::addBypassRule)
        try {
            awaitProxy { done -> ProxyController.getInstance().setProxyOverride(builder.build(), executor, done) }
        } catch (_: IllegalArgumentException) {
            AppDiagnostics.event("browser: proxy rejected by WebView")
            restoreSystemProxy()
            return BrowserProxy.Unsupported
        }
        overridden = true
        return next
    }

    private suspend fun restoreSystemProxy() {
        if (!overridden) return
        awaitProxy { done -> ProxyController.getInstance().clearProxyOverride(executor, done) }
        overridden = false
    }

    private val executor get() = ContextCompat.getMainExecutor(app)

    private suspend fun awaitProxy(change: (Runnable) -> Unit) =
        suspendCancellableCoroutine { done -> change(Runnable { done.resume(Unit) }) }

    private companion object {
        const val SNIFFER = "browser/sniffer.js"
        const val PAGE_SCRIPT = "browser/page-script.js"
        const val INCOGNITO_PREFIX = "incognito-"
        const val PROXY_TIMEOUT_MS = 5_000L

        /** 让启动和首屏先完成。 */
        const val CLEANUP_DELAY_MS = 10_000L
    }
}
