package com.fluxdown.app.host

import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.WireStream
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.UUID

/**
 * 界面打开的会话。每个归一个界面所有，同一主机的多个会话共用一个底层会话。
 * 底层会话失效后，事件流仍等批量导入有结果才结束，在那之前不主动停掉它。只在主线程使用。
 */
internal class UiSessions(private val scope: CoroutineScope, private val links: HostLinks) {
    private class Entry(
        val surface: HostSurface,
        val link: SharedLink,
        val shared: SharedSession,
        val wire: WireStream,
        val pump: Job,
    )

    private val entries = HashMap<String, Entry>()

    suspend fun open(surface: HostSurface, hostId: String): String {
        val link = links.acquire(hostId)
        try {
            val shared = link.share()
            try {
                val id = UUID.randomUUID().toString()
                val wire = shared.session.attachWire()
                val pump = scope.launch(Dispatchers.Default, CoroutineStart.LAZY) { pump(id, surface, wire) }
                // 还没轮到运行就被取消的协程不会进入函数体，释放不能写在里面。
                pump.invokeOnCompletion { wire.close() }
                entries[id] = Entry(surface, link, shared, wire, pump)
                pump.start()
                return id
            } catch (e: HostException) {
                shared.release()
                throw e
            }
        } catch (e: Exception) {
            links.release(link)
            throw e
        }
    }

    /** 已经结束或关闭过的会话不算错误。 */
    fun close(id: String) {
        val entry = entries.remove(id) ?: return
        entry.wire.stop()
        entry.pump.cancel()
        letGo(entry)
    }

    fun closeAll(surface: HostSurface) {
        for (id in entries.filterValues { it.surface === surface }.keys) close(id)
    }

    fun retry(id: String) = entry(id).shared.session.retryNow()

    fun link(id: String): SharedLink = entry(id).link

    /** @return 协议 JSON 文本，原样交给界面。 */
    suspend fun invoke(id: String, method: String, paramsJson: String?): String {
        val session = entry(id).shared.session
        // 已经发出的操作不随界面关闭中断；结果可能很大，解码不占主线程。
        return scope.async(Dispatchers.Default) { session.invoke(method, paramsJson) }.await()
    }

    private fun entry(id: String): Entry = entries[id] ?: throw HostException.sessionClosed()

    /** 界面不可见时不再取：积压由核心折叠成快照，恢复后一次补上。 */
    private suspend fun pump(id: String, surface: HostSurface, wire: WireStream) {
        try {
            while (true) {
                surface.visible.first { it }
                val batch = wire.nextBatch() ?: break
                surface.send("wire", mapOf("sessionId" to id, "batch" to batch))
            }
        } finally {
            withContext(NonCancellable + Dispatchers.Main) { ended(id) }
        }
    }

    /** 事件流自己结束或出错；界面关闭的会话已经不在表里。先放开底层会话再通知：界面随即重新打开时得到新会话。 */
    private fun ended(id: String) {
        val entry = entries.remove(id) ?: return
        entry.link.retire(entry.shared)
        letGo(entry)
        entry.surface.send("wire.end", mapOf("sessionId" to id))
    }

    private fun letGo(entry: Entry) {
        entry.shared.release()
        links.release(entry.link)
    }
}
