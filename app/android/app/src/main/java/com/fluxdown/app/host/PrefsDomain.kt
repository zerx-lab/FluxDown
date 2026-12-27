package com.fluxdown.app.host

import com.fluxdown.app.i18n.AppLocale
import com.fluxdown.core.bridge.BridgeException
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch

/** 本设备偏好与应用内语言（契约 §3.4）。 */
internal class PrefsDomain(private val host: HostContext) : HostDomain {
    override fun register(calls: CallRegistry) {
        calls.on("prefs.set") { args -> host.prefs.set(args.map("values")) }
        calls.on("locale.set") { args ->
            val tag = args.stringOrNull("tag")
            if (tag != null && AppLocale.locale(tag)?.language.isNullOrEmpty()) throw BridgeException.invalid("unknown language")
            host.prefs.set(mapOf(AppLocale.PREF to tag))
        }
    }

    override fun start() {
        host.scope.launch {
            host.prefs.values.drop(1).collect { host.ui.broadcast("prefs.changed", mapOf("values" to it)) }
        }
        host.scope.launch { host.ui.foreground.collect { visible -> if (visible) syncLocale() } }
    }

    /** 系统语言或系统设置里的「应用语言」可能变了，以系统为准。 */
    suspend fun syncLocale() {
        val chosen = AppLocale.refresh(host.app)
        if (chosen != host.prefs.string(AppLocale.PREF)) host.prefs.set(mapOf(AppLocale.PREF to chosen))
    }
}
