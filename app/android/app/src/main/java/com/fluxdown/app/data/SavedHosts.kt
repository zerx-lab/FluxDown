package com.fluxdown.app.data

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.store.HostRoster
import com.fluxdown.core.store.RemoteHostCodec
import com.fluxdown.core.store.RemoteHostRecord
import com.fluxdown.core.store.SavedHost
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.util.UUID

/**
 * 远端主机名册。键与格式沿用旧版：记录在 `hosts.remote`，当前的远端主机在 `hosts.lastRemote`（没有即本机），
 * 访问密钥由 [SecretBox] 加密。
 */
internal class SavedHosts(private val store: DataStore<Preferences>, initial: Preferences) {
    data class Roster(val records: List<RemoteHostRecord>, val currentId: String) {
        fun record(id: String): RemoteHostRecord? = records.firstOrNull { it.host.id == id }
    }

    private val box = SecretBox()
    private val writing = Mutex()
    private val current = MutableStateFlow(read(initial))

    val roster: StateFlow<Roster> = current.asStateFlow()

    /** 主机不存在或密钥已不可读时为 null。 */
    suspend fun accessKey(id: String): String? {
        val record = current.value.record(id) ?: return null
        return withContext(Dispatchers.IO) { box.open(record.sealedKey, aad = id) }
    }

    /** 同一链路指纹已经保存过时原位更新，不多出一台。 */
    suspend fun add(name: String, endpoint: String, accessKey: String, linkFingerprint: String?): SavedHost {
        lateinit var host: SavedHost
        edit { roster ->
            host = HostRoster.entry(roster.records, name, endpoint, linkFingerprint) { UUID.randomUUID().toString() }
            roster.copy(records = HostRoster.put(roster.records, RemoteHostRecord(host, box.seal(accessKey, aad = host.id))))
        }
        return host
    }

    suspend fun update(id: String, name: String?, endpoint: String?, accessKey: String?): SavedHost {
        lateinit var host: SavedHost
        edit { roster ->
            val record = roster.record(id) ?: throw BridgeException.notFound("host")
            host = HostRoster.update(record.host, name, endpoint)
            val sealedKey = accessKey?.let { box.seal(it, aad = id) } ?: record.sealedKey
            roster.copy(records = HostRoster.put(roster.records, RemoteHostRecord(host, sealedKey)))
        }
        return host
    }

    /** 移除当前主机时换回本机。 */
    suspend fun remove(id: String) = edit { roster ->
        if (roster.record(id) == null) throw BridgeException.notFound("host")
        Roster(
            records = roster.records.filter { it.host.id != id },
            currentId = if (roster.currentId == id) LOCAL_HOST_ID else roster.currentId,
        )
    }

    suspend fun select(id: String) = edit { roster ->
        if (id != LOCAL_HOST_ID && roster.record(id) == null) throw BridgeException.notFound("host")
        roster.copy(currentId = id)
    }

    private suspend fun edit(change: (Roster) -> Roster) = withContext(NonCancellable) {
        writing.withLock {
            // 密钥库操作可能要几十毫秒，随写入一起放在 IO 线程。
            val saved = withContext(Dispatchers.IO) {
                store.edit { prefs ->
                    val next = change(read(prefs))
                    prefs[RECORDS] = RemoteHostCodec.encode(next.records)
                    if (next.currentId == LOCAL_HOST_ID) prefs -= LAST_REMOTE else prefs[LAST_REMOTE] = next.currentId
                }
            }
            current.value = read(saved)
        }
    }

    private companion object {
        val RECORDS = stringPreferencesKey("hosts.remote")
        val LAST_REMOTE = stringPreferencesKey("hosts.lastRemote")

        fun read(prefs: Preferences): Roster {
            val records = RemoteHostCodec.decode(prefs[RECORDS])
            val last = prefs[LAST_REMOTE]
            return Roster(records, if (records.any { it.host.id == last }) last!! else LOCAL_HOST_ID)
        }
    }
}
