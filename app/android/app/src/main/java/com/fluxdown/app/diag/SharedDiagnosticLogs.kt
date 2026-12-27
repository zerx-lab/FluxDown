package com.fluxdown.app.diag

import android.content.Context
import android.net.Uri
import android.os.Environment
import android.os.FileObserver
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.provider.DocumentsContract
import android.util.Log
import com.fluxdown.bridge.FluxBridge
import com.fluxdown.core.diag.LogPublisher
import com.fluxdown.core.diag.SharedLogFiles
import com.fluxdown.core.files.DocumentLocation
import com.fluxdown.core.files.DocumentPaths
import java.io.File
import java.io.IOException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 把本机已脱敏的日志持续复制到用户授权的共享目录 [FOLDER]：应用一启动就崩溃时，用户仍能用文件管理器取到。
 *
 * 发布都在自己的线程上进行，与界面和引擎是否存活无关。这里的失败只写系统日志：写进事件日志会再次触发发布。
 *
 * @param nativeRoots 引擎与 agent 可能写入的日志根目录，只用来监听变化；读取以 Rust 报告的实际目录为准，
 *   不比较修改时间（时钟回拨后旧目录会盖过当前日志）。
 * @param eventDir 外壳事件日志当前写入的目录。
 */
internal class SharedDiagnosticLogs(
    private val context: Context,
    private val nativeRoots: List<File>,
    eventDir: () -> File?,
) {
    enum class State(val wire: String) {
        NeedsPermission("needsPermission"),
        Available("available"),

        /** 已授权，但目录不在、不可写，或最近一次写入失败。 */
        Unavailable("unavailable"),
    }

    private val events = publisher("app-events.txt") {
        eventDir()?.let { SharedLogFiles.snapshot(SharedLogFiles.rotated(it, AppDiagnostics.EVENTS)) }
    }
    private val agent = publisher("agent.txt") {
        FluxBridge.androidLogDirectory(engine = false)?.let { SharedLogFiles.snapshot(SharedLogFiles.rotated(File(it), "agent.log")) }
    }
    private val engine = publisher("engine.txt") {
        FluxBridge.androidLogDirectory(engine = true)?.let { SharedLogFiles.snapshot(SharedLogFiles.engineLogs(File(it))) }
    }

    /** 进程可能随时结束，先发布最能说明崩溃原因的事件日志。 */
    private val sources = listOf(events, agent, engine)

    private val worker = HandlerThread("FluxDown shared logs").apply { start() }
    private val handler = Handler(worker.looper)

    /** 系统只弱引用监听器，必须一直持有。 */
    private val observers = mutableListOf<FileObserver>()

    /** 进程启动时调用一次：清理旧版本未脱敏的日志，监听引擎日志，并发布上次留下的内容。 */
    fun start() {
        handler.post {
            SharedLogFiles.removeLegacy(context.noBackupFilesDir, context.filesDir) {
                Log.w(TAG, "cannot remove legacy diagnostic logs", it)
            }
            for (root in nativeRoots) {
                watch(File(root, "agent"), agent)
                watch(File(root, "engine"), engine)
            }
            // 不等合批：原生崩溃不经过 [publishCrash]，反复在启动时崩溃也要留下记录。
            sources.forEach { it.publishPending() }
        }
    }

    /** 事件日志有了新内容。任意线程可用。 */
    fun eventsChanged() = events.changed()

    /** 立即发布还没发布的内容，不等待。应用退到后台时调用：之后随时可能被系统结束。 */
    fun flush() {
        handler.post { sources.forEach { it.publishPending() } }
    }

    /** 用户刚刚授权：全部重新发布，等到有结果再返回状态。 */
    suspend fun authorized(): State {
        val finished = CompletableDeferred<Unit>()
        handler.post {
            try {
                sources.forEach { it.restart() }
            } finally {
                finished.complete(Unit)
            }
        }
        if (withTimeoutOrNull(AUTHORIZED_TIMEOUT_MS) { finished.await() } == null) return State.Unavailable
        return withContext(Dispatchers.IO) { state() }
    }

    /** 未捕获异常交回系统之前调用，至多等待 1 秒。 */
    fun publishCrash() {
        if (Thread.currentThread() === worker) return
        val finished = CountDownLatch(1)
        val posted = handler.postAtFrontOfQueue {
            try {
                // 最后一次写入的文件通知可能还没有送达；进程即将结束，也等不到最短间隔之后。
                sources.forEach { it.publishNow() }
            } finally {
                finished.countDown()
            }
        }
        if (!posted) return
        try {
            finished.await(1, TimeUnit.SECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }

    /**
     * 每次都重新读取授权并查看目录：用户可以随时撤销授权或删除目录，没有新日志时不会有写入来发现。
     * 会阻塞，在后台线程调用。
     */
    fun state(): State {
        val tree = authorizedTree() ?: return State.NeedsPermission
        return if (sources.none { it.failed } && isWritable(tree)) State.Available else State.Unavailable
    }

    private fun isWritable(tree: Uri): Boolean = try {
        context.contentResolver.query(
            DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree)),
            arrayOf(DocumentsContract.Document.COLUMN_FLAGS),
            null,
            null,
            null,
        )?.use { cursor ->
            cursor.moveToFirst() && cursor.getInt(0) and DocumentsContract.Document.FLAG_DIR_SUPPORTS_CREATE != 0
        } ?: false
    } catch (e: RuntimeException) {
        // 目录已删除或提供者崩溃时，各版本抛出的异常不同。
        Log.w(TAG, "cannot check the shared log directory", e)
        false
    }

    // ── 触发 ──

    private fun watch(directory: File, source: LogPublisher) {
        try {
            if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) return
            observers += observer(directory, source).apply { startWatching() }
        } catch (e: SecurityException) {
            Log.w(TAG, "cannot watch a diagnostic directory", e)
        }
    }

    @Suppress("DEPRECATION") // 接受 File 的构造函数自 API 29 才有。
    private fun observer(directory: File, source: LogPublisher) =
        object : FileObserver(directory.path, CREATE or MODIFY or CLOSE_WRITE or MOVED_TO) {
            override fun onEvent(event: Int, path: String?) {
                if (path?.endsWith(".log") == true) source.changed()
            }
        }

    // ── 发布（只在 [worker] 上） ──

    /** 共享目录里的一份文本 [document]。 */
    private fun publisher(document: String, snapshot: () -> ByteArray?): LogPublisher = LogPublisher(
        clock = SystemClock::uptimeMillis,
        later = { delay, action -> handler.postDelayed(action, delay) },
        onFailure = { Log.w(TAG, "cannot publish $document", it) },
        // 目录又能写了：其余几份可能不会再有新内容，一并补上。
        onRecovered = { sources.filter { it.failed }.forEach { it.publishPending() } },
        publish = {
            val tree = authorizedTree()
            if (tree == null) sources.forEach { it.forgetFailure() } else snapshot()?.let { write(tree, document, it) }
        },
    )

    /** 先写完暂存文件再轮换，强制终止时目录里总有一份完整的。 */
    private fun write(tree: Uri, name: String, bytes: ByteArray) {
        val resolver = context.contentResolver
        val id = DocumentsContract.getTreeDocumentId(tree)
        // 文件名与旧版本一致，覆盖安装后继续轮换同一组文件。
        val stagingName = ".$name.pending.txt"
        val previousName = "$name.previous.txt"
        val documents = resolver.query(
            DocumentsContract.buildChildDocumentsUriUsingTree(tree, id),
            arrayOf(DocumentsContract.Document.COLUMN_DOCUMENT_ID, DocumentsContract.Document.COLUMN_DISPLAY_NAME),
            null,
            null,
            null,
        )?.use { cursor ->
            buildMap<String, Uri> {
                while (cursor.moveToNext()) {
                    val displayName = cursor.getString(1)
                    if (displayName == name || displayName == stagingName || displayName == previousName) {
                        put(displayName, DocumentsContract.buildDocumentUriUsingTree(tree, cursor.getString(0)))
                    }
                }
            }
        } ?: throw IOException("cannot list the shared log directory")
        val delete = { document: Uri ->
            if (!DocumentsContract.deleteDocument(resolver, document)) throw IOException("cannot delete a shared log")
        }

        documents[stagingName]?.let(delete)
        val staged = DocumentsContract.createDocument(
            resolver, DocumentsContract.buildDocumentUriUsingTree(tree, id), "text/plain", stagingName,
        ) ?: throw IOException("cannot create a staged shared log")
        val stream = resolver.openOutputStream(staged, "w") ?: throw IOException("cannot open a staged shared log")
        stream.use { it.write(bytes) }
        SharedLogFiles.promote(staged, documents[name], documents[previousName], name, previousName, delete) { document, target ->
            DocumentsContract.renameDocument(resolver, document, target) ?: throw IOException("cannot rename a shared log")
        }
    }

    /** 同一个文件夹可能以两种 id 各授权过一次，用最近的。 */
    private fun authorizedTree(): Uri? = context.contentResolver.persistedUriPermissions
        .filter { it.isReadPermission && it.isWritePermission && isLogTree(it.uri) }
        .maxByOrNull { it.persistedTime }?.uri

    companion object {
        /** 内部共享存储里的位置，也是给用户看的路径。 */
        const val FOLDER = "Documents/FluxDown/Logs"

        private const val TAG = "FluxSharedLogs"
        private const val AUTHORIZED_TIMEOUT_MS = 10_000L

        /** [FOLDER] 的本机路径。只用来在授权之前建好目录，写日志都经用户授权的地址。 */
        val directory: File get() = File(Environment.getExternalStorageDirectory(), FOLDER)

        /** 选择器直接停在 [FOLDER] 上，用户只需确认；要先建好它，否则会停在别处。 */
        val pickerStart: Uri
            get() = DocumentsContract.buildDocumentUri(DocumentPaths.EXTERNAL_STORAGE, "primary:$FOLDER")

        /**
         * 是不是共享日志目录的授权。其他领域清理持久授权时要跳过它。
         * 按路径比较：Android 8 的选择器把它写成 `home:FluxDown/Logs`，新系统写成 `primary:Documents/FluxDown/Logs`。
         */
        fun isLogTree(uri: Uri): Boolean = uri.authority == DocumentPaths.EXTERNAL_STORAGE &&
            DocumentsContract.isTreeUri(uri) &&
            DocumentPaths.externalStorage(
                DocumentsContract.getTreeDocumentId(uri), Environment.getExternalStorageDirectory(), emptyList(),
            ) == DocumentLocation.Local(directory.path)
    }
}
