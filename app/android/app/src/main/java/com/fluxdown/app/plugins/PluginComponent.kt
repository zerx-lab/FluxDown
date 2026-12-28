package com.fluxdown.app.plugins

import android.content.Context
import android.content.res.Configuration
import android.os.Handler
import android.os.Looper
import android.view.ContextThemeWrapper
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewTreeObserver
import android.widget.FrameLayout
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.WindowAppearance
import com.fluxdown.app.host.host
import com.fluxdown.app.host.string
import com.fluxdown.app.i18n.AppLocale
import com.fluxdown.core.bridge.BridgeErrors
import com.fluxdown.core.bridge.EngineFault
import com.fluxdown.core.diag.LogRedactor
import com.fluxdown.core.plugins.PluginCapabilities
import com.fluxdown.core.plugins.PluginRules
import com.fluxdown.core.plugins.PluginSpace
import com.fluxdown.core.plugins.PluginStore
import com.longbridge.nsh.NshCacheOptions
import com.longbridge.nsh.NshComponent
import com.longbridge.nsh.NshComponentContext
import com.longbridge.nsh.NshHostReply
import com.longbridge.nsh.NshView
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import org.json.JSONObject

/**
 * 原生组件 `fluxdown.plugin`：一个插件界面，独立的 NSH 引擎（契约 §3.13）。
 *
 * 属性凑齐后只载入一次。协议与权限在 TSX：这里只落实能力授权、限额与存储位置，把应用的调用转成事件 `call`，
 * 等命令 `reply` 答复。出错后停下，不自动重载。
 */
internal class PluginComponent(
    private val context: NshComponentContext,
    val surface: HostSurface,
    private val domain: PluginDomain,
) : NshComponent {
    private val main = Handler(Looper.getMainLooper())
    private val frame = PluginFrame(surface.activity)

    /** `portable` 或落盘包的 key。 */
    var app: String? = null
        private set
    private var owner: String? = null
    private var capabilities: String? = null
    private var params: String? = null

    private var scheduled = false
    private var loading: Job? = null
    private var localeWatch: Job? = null

    /** 出错、插件被移除或组件销毁：之后什么都不再做。 */
    private var stopped = false
    private var nsh: NshView? = null
    private var space: PluginSpace? = null

    /** 画出过内容：成立后一直记着。 */
    private var hasDrawn = false
    private val contentWatch = ViewTreeObserver.OnPreDrawListener {
        drawn()
        true
    }

    /** 应用在等答复的调用。 */
    private val pending = HashMap<String, NshHostReply>()
    private var lastCall = 0

    /** 界面建好之前收到的 `send`。 */
    private val queued = ArrayList<Pair<String, Any?>>()

    override fun view(): View = frame

    override fun setProp(name: String, value: Any?) {
        if (name == "active") {
            frame.active = value != false
            return
        }
        if (loading != null) return
        when (name) {
            "app" -> app = value as? String
            "scope" -> owner = value as? String
            "capabilities" -> capabilities = value as? String
            "params" -> params = value as? String
            else -> return
        }
        // 属性逐个到达，凑齐之后再载入。
        if (scheduled) return
        scheduled = true
        main.post(::load)
    }

    override fun command(name: String, args: Any?) {
        val fields = args as? Map<*, *> ?: return
        when (name) {
            "reply" -> {
                val reply = pending.remove(fields["id"] as? String ?: return) ?: return
                val error = fields["error"] as? String
                if (error != null) reply.reject(error) else reply.resolve(fields["value"])
            }
            "send" -> {
                val event = fields["name"] as? String ?: return
                if (stopped) return
                val view = nsh
                if (view == null) queued += event to fields["data"] else view.send(event, fields["data"])
            }
        }
    }

    override fun destroy() {
        main.removeCallbacksAndMessages(null)
        loading?.cancel()
        stop()
        domain.released(this)
    }

    /** 数据归属或包在 [scopes] 之下。 */
    fun belongsTo(scopes: List<String>): Boolean =
        owner?.let { PluginRules.scopeBelongs(it, scopes) } == true ||
            app?.let { PluginRules.keyBelongs(it, scopes) } == true

    /** 插件被卸载或主机被移除。 */
    fun remove() {
        loading?.cancel()
        fail("the plugin was removed")
    }

    fun handleBack(): Boolean {
        val view = nsh ?: return false
        return surface.visible.value && frame.active && view.isShown && view.handleBack()
    }

    // ── 载入与停止 ──

    private fun load() {
        scheduled = false
        if (stopped || loading != null) return
        val app = app ?: return
        val owner = owner ?: return
        val capabilities = capabilities ?: return
        val params = params ?: return
        val space = domain.space(owner)
        this.space = space
        loading = surface.scope.launch {
            try {
                val grant = PluginCapabilities.grant(capabilities)
                val launch = JSONObject(params)
                val entry = domain.prepare(app, space, owner)
                if (!stopped) start(entry, space, grant, launch)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val message = BridgeErrors.describe(e)
                AppDiagnostics.event("plugin interface failed: ${LogRedactor.redact(EngineFault.summary(message))}")
                fail(message)
            }
        }
    }

    private fun start(entry: File, space: PluginSpace, grant: String, launch: JSONObject) {
        // 应用的能力声明只有这一份（包里自带的落盘时已丢弃）。写与载入在主线程同一拍里完成，
        // 共用同一个运行时目录的组件不会读到别人的。
        File(entry.parentFile, PluginStore.CAPABILITIES).writeText(grant)
        val view = NshView(appearanceContext())
        nsh = view
        view.setErrorListener(::engineFailed)
        view.setLimits(HEAP_MB, 0, 0, CALL_MS, MAX_NODES)
        // 被拒的授权会被忽略，应用就只受自己的声明限制，所以必须检查。
        check(view.setGrantedCapabilities(grant)) { "the capability grant was rejected" }
        view.setStorageDirectory(space.data)
        // 立即收到当前值，所以载入前就已生效。
        localeWatch = surface.scope.launch(Dispatchers.Main.immediate) {
            surface.activity.host.prefs.values.map { it[AppLocale.PREF] as? String }.distinctUntilChanged()
                .collect { view.setLocale(AppLocale.locale(it)) }
        }
        val cache = NshCacheOptions.builder()
        // 没有数据归属的界面不在磁盘上留图片。
        view.setCacheOptions((space.cache?.let(cache::location) ?: cache.noDiskCache()).build())
        check(view.setParams(launch)) { "the launch parameters were rejected" }
        for (name in APP_CALLS) view.handle(name) { data, reply -> forward(name, data, reply) }
        frame.addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        view.viewTreeObserver.addOnPreDrawListener(contentWatch)
        for ((event, data) in queued) view.send(event, data)
        queued.clear()
        if (!view.loadBundleFile(entry)) fail("the plugin interface could not be loaded")
    }

    /** 应用内选了明暗时，插件界面的系统外观跟着走；之后的切换由插件应用按主题事件处理。 */
    private fun appearanceContext(): Context {
        val activity = surface.activity
        val night = when (activity.host.prefs.string(WindowAppearance.MODE)) {
            "dark" -> Configuration.UI_MODE_NIGHT_YES
            "light" -> Configuration.UI_MODE_NIGHT_NO
            else -> return activity
        }
        val theme = activity.packageManager.getActivityInfo(activity.componentName, 0).themeResource
        return ContextThemeWrapper(activity, theme).apply {
            applyOverrideConfiguration(
                Configuration().apply {
                    // 0 = 不覆盖系统字号。
                    fontScale = 0f
                    uiMode = night
                },
            )
        }
    }

    private fun engineFailed(message: String) {
        if (stopped) return
        val summary = EngineFault.summary(message)
        AppDiagnostics.event("plugin interface error: ${LogRedactor.redact(summary)}")
        if (EngineFault.isFatal(message)) {
            // 不在 NshView 自己的回调里销毁它。
            main.post { fail(summary) }
        } else if (!drawn()) {
            // 引擎继续跑，但一直没有画面就是起不来（入口脚本抛错，只给得到一段文字）。
            // 载入不等首帧，启动阶段的其他报错可能先到，所以过一会儿再看。
            main.postDelayed({ if (!drawn()) fail(summary) }, BLANK_GRACE_MS)
        }
    }

    /** 载入前 NshView 只有一个空的内容根（第一个子视图），应用的画面都挂在它下面。 */
    private fun drawn(): Boolean {
        val view = nsh
        if (!hasDrawn && view != null && ((view.getChildAt(0) as? ViewGroup)?.childCount ?: 0) > 0) {
            hasDrawn = true
            view.viewTreeObserver.removeOnPreDrawListener(contentWatch)
        }
        return hasDrawn
    }

    private fun fail(message: String) {
        if (stopped) return
        stop()
        emit("error", mapOf("message" to message))
    }

    private fun stop() {
        stopped = true
        localeWatch?.cancel()
        queued.clear()
        for (reply in pending.values) reply.reject(CLOSED)
        pending.clear()
        nsh?.let {
            it.viewTreeObserver.removeOnPreDrawListener(contentWatch)
            frame.removeView(it)
            it.destroy()
        }
        nsh = null
        space?.let(domain::release)
        space = null
    }

    // ── 与应用之间 ──

    /** 应用的 `host.call` / `host.post`。 */
    private fun forward(name: String, data: Any?, reply: NshHostReply) {
        if (stopped) {
            reply.reject(CLOSED)
            return
        }
        val id = (++lastCall).toString()
        if (reply.isPost) reply.resolve(null) else pending[id] = reply
        emit("call", mapOf("id" to id, "name" to name, "data" to data))
    }

    private fun emit(event: String, data: Map<String, Any?>) {
        context.emit(event, data)
    }

    private companion object {
        /** `packages/plugin-ui/src/protocol.ts` 的 `HostCalls` 与 `HostPosts`；别的名字由 NSH 直接拒绝。 */
        val APP_CALLS = listOf(
            "fluxdown.call", "fluxdown.invoke", "portable.event", "portable.image",
            "fluxdown.toast", "fluxdown.close", "fluxdown.navigate", "fluxdown.copy", "fluxdown.openUrl", "fluxdown.contentWidth",
        )
        const val CLOSED = "the plugin view is closed"

        /** 契约 §3.13 的内存上限；时间与节点限额同 `NshSurface`。 */
        const val HEAP_MB = 256
        const val CALL_MS = 4_000
        const val MAX_NODES = 200_000

        /** 非停机错误之后等首帧的时间。 */
        const val BLANK_GRACE_MS = 1_000L
    }
}
