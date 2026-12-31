package com.fluxdown.app.browser

import android.os.SystemClock
import android.webkit.MimeTypeMap
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.bridge.FluxBridge
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.browser.BrowserDownload
import com.fluxdown.core.browser.BrowserLinks
import com.fluxdown.core.browser.DataUrl
import com.fluxdown.core.browser.DownloadRefusal
import com.fluxdown.core.browser.PageFileReply
import com.fluxdown.core.browser.PageReport
import com.fluxdown.core.browser.PageTake
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.bool
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.util.UUID
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 引擎自己取不到的下载：网页在内存里生成的文件、Service Worker 拼出来的下载，以及带文件的表单换来的文件。
 * 由网页脚本一段一段交出，外壳写成临时文件，再由本机主机移进保存目录。
 *
 * 网页随时可能跳走，所以得知下载后立即开始复制，不等用户确认。只在主线程使用。
 */
internal class PageFiles(private val domain: BrowserDomain) {
    class Frame(val page: BrowserPage, val origin: String, val proxy: JavaScriptReplyProxy) {
        /** 所在的文档还在。 */
        val alive: Boolean get() = page.scripting.frames[proxy] === this
    }

    /** 向几个网页问同一个文件；[frames] 之外的答复不算。 */
    private class Ask(var frames: Set<Frame>) {
        /** 一次只要一段，多出来的都是伪造的。 */
        val replies = Channel<Pair<Frame, PageFileReply>>(MAX_ASKED * 2)
    }

    private interface Source {
        val size: Long
        val name: String?
        val mime: String?

        /** 在主线程调用；[write] 自行切换线程。 */
        suspend fun read(write: suspend (ByteArray) -> Unit)
        fun release()
    }

    private class InMemory(private val content: DataUrl) : Source {
        override val size get() = content.bytes.size.toLong()
        override val name: String? get() = null
        override val mime get() = content.mime
        override suspend fun read(write: suspend (ByteArray) -> Unit) = write(content.bytes)
        override fun release() = Unit
    }

    private inner class InPage(
        private val id: Int, private val ask: Ask, private val frame: Frame, private val found: PageFileReply.Found,
    ) : Source {
        override val size get() = found.size
        override val name get() = found.name
        override val mime get() = found.mime

        override suspend fun read(write: suspend (ByteArray) -> Unit) {
            val binary = domain.engine.canSendBytes
            val chunk = if (binary) PageFileReply.BINARY_CHUNK else PageFileReply.TEXT_CHUNK
            var offset = 0L
            while (offset < size) {
                val length = minOf(chunk.toLong(), size - offset).toInt()
                frame.proxy.postMessage(PageFileReply.read(id, offset, length, binary))
                val data = withTimeoutOrNull(READ_TIMEOUT_MS) { next(offset) } ?: throw IOException("the page did not hand over the file")
                if (data.size != length) throw IOException("the page handed over an incomplete file")
                write(data)
                offset += length
            }
        }

        private suspend fun next(offset: Long): ByteArray? {
            while (true) {
                when (val reply = ask.replies.receive().second) {
                    is PageFileReply.Bytes -> if (reply.offset == offset) return reply.data
                    is PageFileReply.Missing -> return null
                    is PageFileReply.Found, is PageFileReply.Pending -> Unit
                }
            }
        }

        override fun release() {
            if (asks.remove(id) != null && frame.alive) frame.proxy.postMessage(PageFileReply.drop(id))
        }
    }

    /** 正在写或已经写好的一个文件。 */
    private inner class Held(val id: String, val url: String, val referrer: String, val name: String, private val source: Source) {
        val size = source.size
        val written = MutableStateFlow(0L)
        val file = File(folder, id)
        val copying = domain.context.scope.async {
            try {
                emptied.await()
                val out = withContext(Dispatchers.IO) { file.outputStream() }
                try {
                    source.read { data -> append(out, data) }
                } finally {
                    withContext(Dispatchers.IO) { out.close() }
                }
            } finally {
                source.release()
            }
        }

        private suspend fun append(out: OutputStream, data: ByteArray) {
            withContext(Dispatchers.IO) { out.write(data) }
            written.value += data.size
        }

        fun discard() {
            copying.cancel()
            copying.invokeOnCompletion { file.delete() }
        }
    }

    private val folder = File(domain.context.app.cacheDir, "browser-files")

    /** 上次进程没来得及处理的文件。 */
    private val emptied = domain.context.scope.async(Dispatchers.IO, CoroutineStart.LAZY) {
        folder.deleteRecursively()
        folder.mkdirs()
    }

    private val asks = HashMap<Int, Ask>()
    private var lastAsk = 0

    /** 等用户确认的。 */
    private val waiting = LinkedHashMap<String, Held>()

    // ── 与网页脚本通信 ──

    /** @return 是不是取文件的答复；是则已经处理。 */
    fun received(page: BrowserPage, message: WebMessageCompat, origin: String, proxy: JavaScriptReplyProxy): Boolean {
        val binary = message.type == WebMessageCompat.TYPE_ARRAY_BUFFER
        if (!binary && !PageFileReply.isReply(message.data)) return false
        if (!binary && PageFileReply.isReady(message.data)) {
            page.scripting.frames[proxy] = Frame(page, BrowserLinks.originOf(origin) ?: "null", proxy)
            return true
        }
        // 没有向它要过时不解析，网页不能靠发消息拖慢界面。
        val frame = page.scripting.frames[proxy] ?: return true
        if (asks.values.none { frame in it.frames }) return true
        val reply = (if (binary) PageFileReply.parse(message.arrayBuffer) else PageFileReply.parse(message.data.orEmpty())) ?: return true
        asks[reply.id]?.takeIf { frame in it.frames }?.replies?.trySend(frame to reply)
        return true
    }

    /** 网页已经不在。 */
    fun gone(page: BrowserPage) = lost(page.scripting.frames.clear())

    /** 这些框架随文档一起没了：还在等它们的不用再等。 */
    fun lost(frames: List<Frame>) {
        // 答复会当场恢复等它的 [find]，它可能就此把自己移出 asks：遍历副本。
        for ((id, ask) in asks.toList()) for (frame in frames) {
            if (frame in ask.frames) ask.replies.trySend(frame to PageFileReply.Missing(id))
        }
    }

    /** 持有内容的多半是发起下载的网页，也可能是打开这个窗口的那个。 */
    private suspend fun find(page: BrowserPage, url: String, form: PageReport.Form?): Source? {
        // http(s) 地址到这里的是 Worker 拼出来的下载，由同源网页替外壳再取一次。
        val worker = form == null && BrowserLinks.isHttp(url)
        val origin = form?.origin ?: when {
            worker -> BrowserLinks.originOf(url)
            BrowserLinks.isBlob(url) -> BrowserLinks.blobOriginOf(url)
            else -> return withContext(Dispatchers.Default) { DataUrl.parse(url) }?.let(::InMemory)
        }
        val asked = (domain.pagesLike(page) + page).flatMap { it.scripting.frames.values }
            .filter { it.origin == origin }.takeLast(MAX_ASKED)
        if (asked.isEmpty()) return null
        val take = PageTake(asked)
        val id = ++lastAsk
        val ask = Ask(asked.toSet())
        asks[id] = ask
        asked.forEach { it.proxy.postMessage(PageFileReply.take(id, url, form != null)) }
        // 重新提交表单要等内容生成并收完；Worker 拼的内容在响应头到了之后才这样长等。
        val patience = when {
            worker -> WORKER_TIMEOUT_MS
            form == null -> TAKE_TIMEOUT_MS
            else -> FORM_TIMEOUT_MS
        }
        val started = SystemClock.elapsedRealtime()
        var found: Pair<Frame, PageFileReply.Found>? = null
        while (found == null && !take.exhausted) {
            val limit = if (take.receiving) FORM_TIMEOUT_MS else patience
            val (frame, reply) = withTimeoutOrNull(started + limit - SystemClock.elapsedRealtime()) { ask.replies.receive() }
                ?: break
            found = take.accept(frame, reply)?.let { frame to it }
        }
        // 取内容时 Worker 可能自己请求过这个地址，不能算到下一次下载头上。
        if (worker) domain.partition(page.incognito).workers.forget(url)
        for (frame in asked) if (frame !== found?.first && frame.alive) frame.proxy.postMessage(PageFileReply.drop(id))
        if (found == null) {
            asks.remove(id)
            return null
        }
        ask.frames = setOf(found.first)
        return InPage(id, ask, found.first, found.second)
    }

    // ── 下载 ──

    /**
     * 取 [url] 的内容，免打扰时直接建任务，否则请用户确认。[names] 是服务器或界面给出的名字，网页写在链接上的名字
     * 排在它们之后。[prompted]：由用户的操作引起。需要用户知道的都已交出之后调用 [done]。
     */
    fun offer(
        page: BrowserPage, url: String, names: List<String?>, mime: String?, form: PageReport.Form?, prompted: Boolean, done: () -> Unit,
    ) {
        val pageUrl = page.pageUrl
        domain.context.scope.launch {
            try {
                val source = if (waiting.size < MAX_WAITING) find(page, url, form) else null
                if (source == null) {
                    AppDiagnostics.event("browser: file is not available from the page")
                    if (prompted) page.refuse(if (form == null) DownloadRefusal.InMemory else DownloadRefusal.PostOnly)
                    return@launch
                }
                val held = Held(
                    UUID.randomUUID().toString(),
                    // `data:` 地址就是内容本身，不能存进任务。
                    if (url.startsWith("data:", ignoreCase = true)) "data:" else url,
                    pageUrl.orEmpty(),
                    BrowserDownload.pageFileName(names + source.name, extensionOf(source.mime ?: mime)),
                    source,
                )
                waiting[held.id] = held
                val inAppFolder = domain.capture.needsFolderGuide(domain.context.hosts.local.state.value)
                val silent = prompted && !inAppFolder &&
                    domain.context.hosts.current.value.state.value.preferences.bool(SilentCapture.SILENT_PREF, false)
                val taskId = if (silent) saveQuietly(held) else null
                if (taskId != null) {
                    domain.capture.announceCreated(taskId)
                } else {
                    page.emitDownload(BrowserDownload.held(held.id, pageUrl, held.name, held.size, inAppFolder))
                }
            } finally {
                done()
            }
        }
    }

    private fun extensionOf(mime: String?): String? {
        val type = mime?.substringBefore(';')?.trim()?.lowercase()
        return if (type.isNullOrEmpty() || type == "application/octet-stream") null
        else MimeTypeMap.getSingleton().getExtensionFromMimeType(type)
    }

    private suspend fun saveQuietly(held: Held): String? = try {
        save(held.id)
    } catch (e: HostException) {
        AppDiagnostics.event("browser: falling back to confirmation (${e.code.wire})")
        null
    }

    /** 建任务并在写完后移进保存目录；失败时仍可再试。@return 任务 id，在这部手机的主机上。 */
    suspend fun save(id: String): String {
        val held = waiting.remove(id) ?: throw BridgeException.notFound("file")
        val taskId = try {
            domain.context.hosts.local.session()
            FluxBridge.pageFiles.start(held.url, held.name, held.referrer, held.size)
        } catch (e: HostException) {
            waiting[id] = held
            throw e
        }
        domain.context.scope.launch { finish(held, taskId) }
        return taskId
    }

    private suspend fun finish(held: Held, taskId: String) {
        val host = FluxBridge.pageFiles
        try {
            while (!held.copying.isCompleted) {
                // 用户删除了任务。
                if (!host.progress(taskId, held.written.value, held.size)) return
                withTimeoutOrNull(PROGRESS_INTERVAL_MS) { held.copying.join() }
            }
            held.copying.await()
            host.complete(taskId, held.file.path, held.name)
        } catch (e: IOException) {
            AppDiagnostics.event("browser: file not copied (${e.javaClass.simpleName})")
            try {
                host.fail(taskId, e.message.orEmpty())
            } catch (e: HostException) {
                AppDiagnostics.event("browser: cannot report the failed file (${e.code.wire})")
            }
        } catch (e: HostException) {
            // 归档失败时主机已把任务记为失败。
            AppDiagnostics.event("browser: file not saved (${e.code.wire})")
        } finally {
            held.discard()
        }
    }

    fun discard(id: String) {
        waiting.remove(id)?.discard()
    }

    /** 主界面不在了，没有人再来确认。 */
    fun discardAll() {
        waiting.values.forEach { it.discard() }
        waiting.clear()
    }

    private companion object {
        const val MAX_ASKED = 16
        const val MAX_WAITING = 32
        const val TAKE_TIMEOUT_MS = 10_000L

        /** 网页脚本等响应头 10 秒，多留一点让它把答复送到。 */
        const val WORKER_TIMEOUT_MS = 12_000L
        const val FORM_TIMEOUT_MS = 180_000L
        const val READ_TIMEOUT_MS = 60_000L
        const val PROGRESS_INTERVAL_MS = 500L
    }
}
