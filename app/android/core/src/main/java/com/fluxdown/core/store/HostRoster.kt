package com.fluxdown.core.store

import java.net.URI
import java.net.URISyntaxException

/** 主机名册的增改规则，与 iOS 的 `HostRoster` 一致。 */
object HostRoster {
    /**
     * 加入一台主机时要保存的条目。同一链路指纹已保存过，说明是同一台主机重新配对：沿用 id 与名称，只换地址。
     * 否则是新的一台，没有取名时用地址里的主机名。
     */
    fun entry(
        records: List<RemoteHostRecord>,
        name: String,
        endpoint: String,
        linkFingerprint: String?,
        newId: () -> String,
    ): SavedHost {
        val known = linkFingerprint?.let { RemoteHostCodec.idForFingerprint(records, it) }
        records.firstOrNull { it.host.id == known }?.let { return it.host.copy(endpoint = endpoint) }
        return SavedHost(newId(), name.trim().ifEmpty { displayName(endpoint) }, endpoint, linkFingerprint)
    }

    /** 改名、换地址；null 与空名称保持原样。 */
    fun update(host: SavedHost, name: String?, endpoint: String?): SavedHost =
        host.copy(name = name?.trim()?.ifEmpty { null } ?: host.name, endpoint = endpoint ?: host.endpoint)

    /** 同一 id 原位替换，没有就追加在最后。 */
    fun put(records: List<RemoteHostRecord>, record: RemoteHostRecord): List<RemoteHostRecord> =
        if (records.any { it.host.id == record.host.id }) {
            records.map { if (it.host.id == record.host.id) record else it }
        } else {
            records + record
        }

    private fun displayName(endpoint: String): String = try {
        URI(if ("://" in endpoint) endpoint else "http://$endpoint").host?.trim('[', ']')
    } catch (_: URISyntaxException) {
        null
    } ?: endpoint
}
