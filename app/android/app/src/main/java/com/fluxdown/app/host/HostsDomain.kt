package com.fluxdown.app.host

import com.fluxdown.app.R
import com.fluxdown.app.data.SavedHosts
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.bridge.FluxBridge
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.store.SavedHost
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch

/** 主机名册（契约 §3.3）。名册变化后的断开与切换由 [HostLinks] 完成。 */
internal class HostsDomain(private val host: HostContext, private val roster: SavedHosts) : HostDomain {
    override fun register(calls: CallRegistry) {
        calls.on("hosts.list") { wire(roster.roster.value) }
        calls.on("hosts.add") { args ->
            val endpoint = filled("endpoint", args.string("endpoint"))
            val accessKey = filled("accessKey", args.string("accessKey"))
            val name = args.stringOrNull("name").orEmpty()
            val fingerprint = args.stringOrNull("linkFingerprint")
            // 先真实连接再保存：地址、密钥或协议不对时名册不变，原因直接交给界面。
            // 协议版本不同的主机要先存下来才能更新它，界面这时以 `verify: false` 再调一次。
            if (args.boolOrNull("verify") != false) {
                host.localNetwork.request()
                FluxBridge.openRemote(endpoint, accessKey).close()
            }
            mapOf("host" to wire(roster.add(name, endpoint, accessKey, fingerprint)))
        }
        // 不带 `verify` 时不要求主机在线：关机时也能改地址或密钥。带上时先真实连接，失败则名册不变。
        calls.on("hosts.update") { args ->
            val id = args.string("id")
            val endpoint = args.stringOrNull("endpoint")?.let { filled("endpoint", it) }
            val accessKey = args.stringOrNull("accessKey")?.let { filled("accessKey", it) }
            if (args.boolOrNull("verify") == true) {
                val saved = host.hosts.saved(id) ?: throw BridgeException.notFound("host")
                val key = accessKey ?: host.hosts.accessKey(id)
                    ?: throw host.app.failure(
                        HostErrorCode.Unauthorized.wire, "the access key is not on this device", R.string.appHostKeyUnreadable,
                    )
                host.localNetwork.request()
                FluxBridge.openRemote(endpoint ?: saved.endpoint, key).close()
            }
            mapOf("host" to wire(roster.update(id, args.stringOrNull("name"), endpoint, accessKey)))
        }
        calls.on("hosts.remove") { args -> remove(args.string("id")) }
        calls.on("hosts.setCurrent") { args -> roster.select(args.string("id")) }
    }

    override fun start() {
        host.scope.launch { roster.roster.drop(1).collect { host.ui.broadcast("hosts.changed", wire(it)) } }
    }

    private suspend fun remove(id: String) {
        val fingerprint = host.hosts.saved(id)?.linkFingerprint
        roster.remove(id)
        if (fingerprint != null) host.scope.launch { revokeTrust(fingerprint) }
    }

    /** 配对加入的主机移除后，撤销它对这台手机的信任。尽力而为：失败只记日志，不影响移除。 */
    private suspend fun revokeTrust(fingerprint: String) {
        try {
            host.hosts.local.session().invoke("agent.link.remove", jsonObject("fingerprint" to fingerprint).toJson())
        } catch (e: HostException) {
            AppDiagnostics.event("cannot revoke the trust of a removed host: ${e.code.wire} ${e.reason ?: "-"}")
        }
    }

    private fun wire(roster: SavedHosts.Roster): Map<String, Any?> =
        mapOf("hosts" to roster.records.map { wire(it.host) }, "currentId" to roster.currentId)

    private fun wire(host: SavedHost): Map<String, Any?> = mapOf(
        "id" to host.id,
        "name" to host.name,
        "endpoint" to host.endpoint,
        "linkFingerprint" to host.linkFingerprint,
    )

    private fun filled(name: String, value: String): String =
        value.trim().ifEmpty { throw BridgeException.invalid("$name is required") }
}
