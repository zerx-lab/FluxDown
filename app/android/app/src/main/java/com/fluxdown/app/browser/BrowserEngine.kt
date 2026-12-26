package com.fluxdown.app.browser

import android.os.Looper
import android.webkit.CookieManager
import android.webkit.GeolocationPermissions
import android.webkit.WebStorage
import android.webkit.WebView
import androidx.core.content.ContextCompat
import androidx.webkit.ProfileStore
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostContext
import com.fluxdown.core.browser.BrowserProxy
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
 * 进程内共用的 WebView 能力：系统支持什么、网页脚本、代理与无痕数据分区。
 *
 * 载入 WebView 要占用不少内存，第一次用到浏览器之前不碰它。
 */
internal class BrowserEngine(private val context: HostContext) {
    private val app = context.app
    private val proxyKnown = CompletableDeferred<Unit>()

    /** 正在生效的代理设置；决定登录代理时用哪个账号。 */
    private var proxy: BrowserProxy = BrowserProxy.System
    private var overridden = false

    /** 本次无痕会话的数据分区；全部无痕标签页关闭后作废。 */
    private var incognitoProfile: String? = null

    /** 注入网页的脚本；系统不支持时为 null，视频识别退回请求级。 */
    var sniffer: String? = null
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
            sniffer = withContext(Dispatchers.IO) { app.assets.open(SNIFFER).use { it.readBytes().decodeToString() } }
        }
        context.scope.launch { followProxy() }
        // 首个网页不能抢在代理之前发出请求。
        if (withTimeoutOrNull(PROXY_TIMEOUT_MS) { proxyKnown.await() } == null) {
            AppDiagnostics.event("browser: proxy settings not available yet")
        }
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
        val version = version ?: return mapOf("incognito" to false, "proxy" to false, "pageSniffer" to false, "webViewVersion" to "")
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
        val name = incognitoProfile ?: (INCOGNITO_PREFIX + UUID.randomUUID()).also {
            incognitoProfile = it
            context.scope.launch { markIncognito() }
        }
        val profile = ProfileStore.getInstance().getOrCreateProfile(name)
        WebViewCompat.setProfile(view, name)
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
        const val INCOGNITO_PREFIX = "incognito-"
        const val PROXY_TIMEOUT_MS = 5_000L

        /** 让启动和首屏先完成。 */
        const val CLEANUP_DELAY_MS = 10_000L
    }
}
