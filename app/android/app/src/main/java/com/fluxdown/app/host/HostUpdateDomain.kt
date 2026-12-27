package com.fluxdown.app.host

import com.fluxdown.bridge.FluxBridge
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.CallArgs
import com.fluxdown.core.host.HostUpdateLink
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import kotlinx.coroutines.launch
import java.util.UUID

/** 协议版本不同、打不开会话的主机：只能更新它的连接（契约 §3.2）。每条归一个界面所有。 */
internal class HostUpdateDomain(private val host: HostContext) : HostDomain {
    private class Entry(val surface: HostSurface, val link: HostUpdateLink)

    private val entries = HashMap<String, Entry>()

    override fun register(calls: CallRegistry) {
        calls.on("hostUpdate.open") { args -> connect(this, args.string("hostId")) }
        calls.on("hostUpdate.check") { args ->
            val channel = args.stringOrNull("channel")
            status(args) { check(channel) }
        }
        calls.on("hostUpdate.install") { args -> status(args) { install() } }
        calls.on("hostUpdate.cancel") { args -> status(args) { cancel() } }
        calls.on("hostUpdate.close") { args -> entries.remove(args.string("linkId"))?.link?.disconnect() }
    }

    override fun onSurfaceDestroyed(surface: HostSurface) {
        for (id in entries.filterValues { it.surface === surface }.keys) entries.remove(id)?.link?.disconnect()
    }

    private suspend fun connect(surface: HostSurface, hostId: String): Map<String, Any?> {
        val (endpoint, key) = host.hosts.credentials(hostId)
        val link = FluxBridge.openHostUpdate(endpoint, key)
        val id = UUID.randomUUID().toString()
        entries[id] = Entry(surface, link)
        host.scope.launch { follow(id, surface, link) }
        return mapOf("linkId" to id, "hostVersion" to link.hostVersion, "hostIsNewer" to link.hostIsNewer)
    }

    private suspend fun follow(id: String, surface: HostSurface, link: HostUpdateLink) {
        try {
            while (true) {
                val status = link.nextStatus() ?: break
                surface.send("hostUpdate.status", mapOf("linkId" to id, "status" to Json.parse(status)))
            }
        } finally {
            link.close()
            // 主机重启或断开。界面主动关闭的已经不在表里，不再通知。
            if (entries.remove(id) != null) surface.send("hostUpdate.closed", mapOf("linkId" to id))
        }
    }

    private suspend fun status(args: CallArgs, command: suspend HostUpdateLink.() -> String): JsonValue {
        val link = entries[args.string("linkId")]?.link
            ?: throw BridgeException(BridgeException.Code.UNAVAILABLE, "the update link is closed")
        return Json.parse(link.command())
    }
}
