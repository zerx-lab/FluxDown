package com.fluxdown.app.host

import android.app.AlertDialog
import android.os.Build
import android.os.SystemClock
import androidx.activity.ComponentActivity
import com.fluxdown.app.BuildConfig
import com.fluxdown.app.R
import com.fluxdown.app.browser.BrowserDomain
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.i18n.AppLocale
import com.fluxdown.app.i18n.str
import com.fluxdown.app.plugins.PluginDomain
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.CallArgs
import com.fluxdown.core.bridge.EngineFault
import com.fluxdown.core.bridge.ReloadBudget
import com.fluxdown.core.diag.LogRedactor
import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.plainValue
import com.longbridge.nsh.NshHostReply
import com.longbridge.nsh.NshView
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** 一个 NSH 视图与外壳之间的桥：转发调用、发送事件、记录可见与就绪。领域逻辑写在 [HostDomain]。 */
internal class NshSurface(
    override val kind: HostSurface.Kind,
    override val activity: ComponentActivity,
) : HostSurface {
    private val owner = activity.application as HostOwner
    private val reloads = ReloadBudget()
    private val shown = MutableStateFlow(false)
    private val queued = ArrayList<Pair<String, Any?>>()
    private var retryPrompt: AlertDialog? = null

    val view = NshView(activity)

    override var scope: CoroutineScope = newScope()
        private set
    override val visible: StateFlow<Boolean> = shown.asStateFlow()
    override var ready = false
        private set

    init {
        view.setErrorListener(::engineFailed)
        // 契约 §5；栈与载入时限用默认值。能力以 `nsh.json` 声明的为准，它随界面一起打包。
        view.setLimits(HEAP_MB, 0, 0, CALL_MS, MAX_NODES)
        for (name in CONTRACT_CALLS) view.handle(name) { data, reply -> dispatch(name, data, reply) }
        if (kind == HostSurface.Kind.Main) {
            view.registerComponent(BrowserDomain.COMPONENT) { activity.domain<BrowserDomain>().component(it, this) }
            view.registerComponent(PluginDomain.COMPONENT) { activity.domain<PluginDomain>().component(it, this) }
        }
    }

    /** 载入界面；已在运行时重新载入，之前的界面状态作废。 */
    fun load() {
        val prefs = owner.host.prefs
        scope.launch {
            prefs.values.map { it[AppLocale.PREF] as? String }.distinctUntilChanged()
                .collect { view.setLocale(AppLocale.locale(it)) }
        }
        view.setParams(launchParams())
        val developing = BuildConfig.NSH_DEV_SERVER.isNotEmpty() && view.connectDevServer(BuildConfig.NSH_DEV_SERVER)
        if (!developing && !view.loadAssetBundle(ASSETS)) offerReload()
        // 界面默认自己可见；载入之后再发，免得交给刚停机的上一份界面。
        if (!shown.value) sendVisibility()
    }

    override fun send(event: String, data: Any?) {
        view.send(event, plainValue(data))
    }

    /** 界面声明就绪之后再发，用于需要它立即处理的唤起。 */
    fun sendWhenReady(event: String, data: Any?) {
        if (ready) send(event, data) else queued += event to data
    }

    fun markReady() {
        ready = true
        for (domain in owner.domains) domain.onSurfaceReady(this)
        for ((event, data) in queued) send(event, data)
        queued.clear()
    }

    fun setVisible(visible: Boolean) {
        if (visible == shown.value) return
        shown.value = visible
        sendVisibility()
    }

    fun close() {
        release()
        retryPrompt?.dismiss()
        view.destroy()
    }

    private fun sendVisibility() = send("lifecycle", mapOf("visible" to shown.value))

    private fun dispatch(name: String, data: Any?, reply: NshHostReply) {
        val call = owner.calls[name]
        if (call == null) {
            reject(name, BridgeException.unsupported(name), reply)
            return
        }
        // 立即开始，执行到第一次挂起：同一界面的调用保持先后。
        scope.launch {
            try {
                val result = plainValue(call(CallArgs(data)))
                // 只有 `core.invoke` 直接返回文本，可能很大，转义不占主线程。
                if (result is String) withContext(Dispatchers.Default) { reply.resolve(result) } else reply.resolve(result)
            } catch (e: CancellationException) {
                // 界面已经关闭或重新载入时没有人等回答。
                currentCoroutineContext().ensureActive()
                reject(name, BridgeException.cancelled(), reply)
            } catch (e: Exception) {
                reject(name, e, reply)
            }
        }
    }

    private fun reject(name: String, error: Exception, reply: NshHostReply) {
        val failure = activity.failureOf(error)
        reply.reject(failure.toWire().toJson())
        if (failure.code == BridgeException.Code.CANCELLED) return
        // 主机答复的失败由主机自己记录；其余的原因界面不显示，只在这里留下。
        val answered = (error as? HostException)?.data != null
        val internal = failure.code == BridgeException.Code.INTERNAL
        if (answered && !internal) return
        owner.host.scope.launch(Dispatchers.IO) {
            if (!answered) AppDiagnostics.rejected("call $name failed", failure)
            if (internal) AppDiagnostics.failure("call $name failed", error)
        }
    }

    /** 契约 §3.1。 */
    private fun launchParams(): Map<String, Any?> = mapOf(
        "platform" to "android",
        "osVersion" to Build.VERSION.RELEASE,
        "apiLevel" to Build.VERSION.SDK_INT,
        "appVersion" to BuildConfig.VERSION_NAME,
        "flavor" to "full",
        "surface" to kind.wire,
        "deviceName" to deviceName(activity),
        "prefs" to owner.host.prefs.values.value,
        "locale" to AppLocale.selected,
        "systemLocales" to AppLocale.systemTags(),
    )

    private fun engineFailed(message: String) {
        AppDiagnostics.event("interface error: ${LogRedactor.redact(EngineFault.summary(message))}")
        if (!EngineFault.isFatal(message)) return
        if (reloads.allows(SystemClock.elapsedRealtime())) reload() else offerReload()
    }

    private fun reload() {
        release()
        scope = newScope()
        load()
    }

    /** 自动重载救不回来：由用户决定再试，或按返回离开。下载由外壳继续，不受影响。 */
    private fun offerReload() {
        if (activity.isFinishing || activity.isDestroyed || retryPrompt?.isShowing == true) return
        retryPrompt = AlertDialog.Builder(activity, WindowAppearance.dialogTheme(activity))
            .setMessage(activity.str(R.string.accountErrorUnknown))
            .setPositiveButton(activity.str(R.string.mobileRetry)) { _, _ -> reload() }
            .setOnCancelListener { activity.finish() }
            .show()
            .apply { setCanceledOnTouchOutside(false) }
    }

    /** 界面状态作废：取消它的调用，各领域放开为它保留的东西。 */
    private fun release() {
        ready = false
        scope.cancel()
        for (domain in owner.domains) domain.onSurfaceDestroyed(this)
    }

    private fun newScope(): CoroutineScope {
        val parent = owner.host.scope.coroutineContext
        return CoroutineScope(parent + SupervisorJob(parent.job))
    }

    private companion object {
        const val ASSETS = "nsh"
        const val HEAP_MB = 512
        const val CALL_MS = 4_000
        const val MAX_NODES = 200_000
    }
}
