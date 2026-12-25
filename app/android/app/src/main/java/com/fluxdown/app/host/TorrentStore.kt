package com.fluxdown.app.host

import com.fluxdown.core.capture.TorrentToken
import java.util.UUID

/** 已通过校验、等待界面提交的种子内容；界面只拿到 token。只放内存：进程结束时等待它的界面也不在了。 */
class TorrentStore {
    class Entry(val name: String, val data: ByteArray)

    private val entries = LinkedHashMap<String, Entry>()
    private var bytes = 0L

    @Synchronized
    fun add(name: String, data: ByteArray): TorrentToken {
        val token = UUID.randomUUID().toString()
        entries[token] = Entry(name, data)
        bytes += data.size
        // 界面放弃的种子没有回收通知，由总量上限淘汰最早的。
        while (bytes > MAX_BYTES && entries.size > 1) remove(entries.keys.first())
        return TorrentToken(token, name, data.size.toLong())
    }

    @Synchronized
    fun get(token: String): Entry? = entries[token]

    @Synchronized
    fun remove(token: String) {
        entries.remove(token)?.let { bytes -= it.data.size }
    }

    private companion object {
        const val MAX_BYTES = 64L * 1024 * 1024
    }
}
