package com.fluxdown.app.export

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import androidx.activity.result.contract.ActivityResultContracts
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.diag.SharedDiagnosticLogs
import com.fluxdown.app.files.isResultDeleted
import com.fluxdown.app.files.publicDownloadSaveDir
import com.fluxdown.app.files.storageLayout
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.failure
import com.fluxdown.app.host.string
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeErrors
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.BridgeException.Code
import com.fluxdown.core.diag.LogRedactor
import com.fluxdown.core.export.ExportEntry
import com.fluxdown.core.export.ExportFailureReason
import com.fluxdown.core.export.ExportFailures
import com.fluxdown.core.export.ExportLedger
import com.fluxdown.core.export.ExportLedgerFile
import com.fluxdown.core.export.ExportSafety
import com.fluxdown.core.export.ExportSource
import com.fluxdown.core.export.ExportState
import com.fluxdown.core.files.DocumentLocation
import com.fluxdown.core.files.DocumentPaths
import com.fluxdown.core.files.isPathInStorageRoot
import com.fluxdown.core.files.isSharedStorageAccessPath
import com.fluxdown.core.files.sharedStoragePath
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.notify.ExportActivity
import com.fluxdown.core.store.HostOccurrence
import com.fluxdown.core.store.NotificationBatch
import com.fluxdown.core.store.NotificationEvent
import java.io.File
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * 契约 §3.5 的 `export.*`：本机任务完成后，把成品复制到用户授权的文件夹。
 *
 * 引擎只按路径写入，所以先下载到自己能写的目录再复制。进行情况全部记在 [ExportLedger] 并落盘，
 * 与下载状态无关；同一时刻只复制一个。复制期间 [HostContext.export] 非空，前台服务据此保活。
 * 除标明的 IO 操作外，状态只在主线程读写。
 */
class ExportDomain(private val host: HostContext) : HostDomain {
    private val app = host.app
    private val resolver = app.contentResolver

    /** 授权不随备份迁移，台账也不进备份。 */
    private val file = ExportLedgerFile(File(app.noBackupFilesDir, "export-ledger.json"))
    private val writing = Mutex()

    @Volatile
    private var ledger = ExportLedger()
    private val restored = CompletableDeferred<Unit>()
    private val arrivals = Channel<HostOccurrence>(Channel.UNLIMITED)

    private class Running(val taskId: String, val job: Job)

    private var runner: Job? = null
    private var running: Running? = null

    /** 本进程建立、内容还没写完的半成品；重启后只能按名字判断。 */
    private val unfinished: MutableSet<String> = ConcurrentHashMap.newKeySet()

    /** 没有存好、需要告诉用户的文件，随台账更新。 */
    private val failures = MutableStateFlow<List<ExportFailures>>(emptyList())
    private val notices = ExportNotices(host)

    /** 刚授权、还没写进偏好的文件夹。 */
    private var choosing: Uri? = null

    override fun register(calls: CallRegistry) {
        calls.on("export.pickTree") { pickTree() }
        calls.on("export.clearTree") { clearTree() }
        calls.on("export.retry") { args -> retry(args.string("taskId")) }
    }

    override fun start() {
        host.scope.launch {
            host.hosts.notices.collect { notice ->
                if (notice.hostId == LOCAL_HOST_ID) arrivals.send(notice.occurrence)
            }
        }
        host.scope.launch {
            restore()
            // 读完台账才开始，否则会撤回上个进程留下、仍然有效的通知。
            launch { announceFailures() }
            for (occurrence in arrivals) handle(occurrence)
        }
    }

    /** 稍等片刻再发：授权失效时排队的文件会接连失败，合成一次。 */
    private suspend fun announceFailures() {
        failures.collect {
            delay(NotificationBatch.WINDOW_MS)
            val announced = notices.show(failures.value)
            if (announced.isEmpty()) return@collect
            ledger = ledger.announced(announced)
            commit()
        }
    }

    /** 等已发生的失败都通知到用户；前台服务停止之前调用，否则熄屏后通知会迟到。 */
    internal suspend fun awaitFailuresAnnounced() {
        failures.first { all -> all.none { it.unannounced } }
    }

    override fun onSurfaceReady(surface: HostSurface) {
        // 还没读完台账时，读完后会发给全部界面。
        if (restored.isCompleted) surface.send(EVENT, items())
    }

    /** 上次复制到一半的删除半成品后从头再来。 */
    private suspend fun restore() {
        val text = try {
            withContext(Dispatchers.IO) { file.read() }
        } catch (e: IOException) {
            AppDiagnostics.event("export ledger unreadable: ${e.javaClass.simpleName}")
            null
        }
        ledger = ExportLedger.decode(text).recover()
        // 先进入保活状态，再清理。
        host.export.value = activity()
        for (entry in ledger.entries) discardPartial(entry.taskId)
        restored.complete(Unit)
        commit()
        kick()
    }

    // ── 任务 ──

    private suspend fun handle(occurrence: HostOccurrence) {
        when (occurrence) {
            is HostOccurrence.Finished -> if (occurrence.event.kind == NotificationEvent.Kind.Completed) {
                val task = occurrence.event.task
                // 重新下载后再次完成：正在复制的是旧内容。
                interrupt(task.taskId)
                offer(listOf(task), through = maxOf(now(), task.completedAt))
            }
            is HostOccurrence.Synced -> {
                val present = occurrence.tasks.mapTo(HashSet()) { it.taskId }
                for (entry in ledger.entries) if (entry.taskId !in present) onRecordRemoved(entry)
                offer(ledger.missed(occurrence.tasks), through = now())
            }
            is HostOccurrence.TaskRemoved -> ledger[occurrence.taskId]?.let { onRecordRemoved(it) }
            is HostOccurrence.TaskReopened, is HostOccurrence.PauseEnded, is HostOccurrence.SelectionRaised,
            is HostOccurrence.SelectionCleared,
            -> Unit
        }
    }

    private suspend fun onRecordRemoved(entry: ExportEntry) {
        val deleted = withContext(Dispatchers.IO) { isResultDeleted(entry.source) }
        if (ledger.endsWithRecord(entry.taskId, deleted)) drop(entry.taskId)
    }

    private suspend fun offer(tasks: List<TaskInfo>, through: Long) {
        val tree = tree() ?: return
        val move = host.prefs.string(PREF_MODE) == MODE_MOVE
        val outside = withContext(Dispatchers.IO) { tasks.filterNot { isInside(tree, it) } }
        for (task in outside) {
            val entry = ExportEntry(
                taskId = task.taskId,
                name = task.fileName.substringAfterLast('/'),
                source = task.path ?: continue,
                tree = tree.toString(),
                move = move,
                shared = task.sharesAfterCompletion,
            )
            ledger = ledger.enqueue(entry)
        }
        ledger = ledger.handled(through)
        commit()
        kick()
    }

    /** 已经直接下载到授权文件夹里：不再存一份。应用专属目录即使在它下面，用户也看不到，仍要复制。 */
    private fun isInside(tree: Uri, task: TaskInfo): Boolean {
        val layout = storageLayout(app)
        val location = DocumentPaths.resolve(
            authority = tree.authority,
            documentId = DocumentsContract.getTreeDocumentId(tree),
            primary = layout.primary,
            publicDownload = publicDownloadSaveDir(),
            volumes = layout.volumeFiles,
        )
        val folder = (location as? DocumentLocation.Local)?.path ?: return false
        val source = task.path?.let { sharedStoragePath(it, layout.primary) } ?: return false
        return isPathInStorageRoot(source.path, File(folder)) &&
            isSharedStorageAccessPath(source.path, layout.primary, layout.volumeFiles, layout.appRoots)
    }

    /** 停止正在进行的复制；半成品仍记在台账里。 */
    private suspend fun interrupt(taskId: String) {
        val current = running?.takeIf { it.taskId == taskId } ?: return
        // 先离开「复制中」，后面的条目才能接着处理。
        ledger = ledger.fail(taskId, "the task was removed", ExportFailureReason.Other, silent = true)
        current.job.cancelAndJoin()
    }

    /** 不再复制。半成品暂时删不掉（存储卡已拔出）时保留条目，下次启动再清理。 */
    private suspend fun drop(taskId: String) {
        if (ledger[taskId] == null) return
        interrupt(taskId)
        ledger = if (discardPartial(taskId)) {
            ledger.remove(taskId)
        } else {
            ledger.fail(taskId, "the partial file cannot be deleted yet", ExportFailureReason.FolderUnavailable, silent = true)
        }
        commit()
    }

    private suspend fun discardPartial(taskId: String): Boolean {
        val uri = ledger[taskId]?.partial ?: return true
        val settled = withContext(Dispatchers.IO) {
            val partial = Uri.parse(uri)
            TreeFolder.containing(resolver, partial).discard(partial) { name ->
                ExportSafety.isPartial(taskId, name, unfinished = uri in unfinished)
            }
        }
        if (settled) {
            unfinished.remove(uri)
            ledger = ledger.partial(taskId, null)
        } else {
            AppDiagnostics.event("export partial file cannot be deleted yet")
        }
        return settled
    }

    // ── 复制 ──

    private fun kick() {
        // 发现没有下一个之后不再挂起，因此不会有条目落在「还没结束但不再取」的间隙里。
        if (runner?.isActive == true) return
        runner = host.scope.launch {
            while (true) {
                val entry = ledger.next ?: break
                val job = host.scope.launch(start = CoroutineStart.LAZY) { export(entry) }
                running = Running(entry.taskId, job)
                job.join()
                running = null
            }
            releaseUnusedTrees()
        }
    }

    private suspend fun export(entry: ExportEntry) {
        val taskId = entry.taskId
        val folder = TreeFolder(resolver, Uri.parse(entry.tree))
        try {
            if (!discardPartial(taskId)) {
                if (TreeFolder.treeOf(Uri.parse(ledger[taskId]?.partial)) == folder.tree) {
                    throw ExportFailure(ExportFailureReason.FolderUnavailable)
                }
                // 旧文件夹所在的卡不在了，不能因此挡住新文件夹。
                ledger = ledger.partial(taskId, null)
            }
            val source = withContext(Dispatchers.IO) {
                if (!folder.isAvailable()) throw ExportFailure(ExportFailureReason.FolderUnavailable)
                ExportSource.scan(File(entry.source))
            }
            ledger = ledger.start(taskId, source.total)
            commit()
            val saved = copy(entry, source, folder)
            withContext(NonCancellable) { finish(taskId, source, saved) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            val reason = withContext(Dispatchers.IO) { reasonOf(e, entry, folder) }
            val message = LogRedactor.redact(BridgeErrors.describe(e))
            AppDiagnostics.event("export failed: $reason (${(e.cause ?: e).javaClass.simpleName}): $message")
            discardPartial(taskId)
            ledger = ledger.fail(taskId, message, reason)
            commit()
        }
    }

    private suspend fun copy(entry: ExportEntry, source: ExportSource, folder: TreeFolder): SavedCopy = coroutineScope {
        val progress = Progress()
        val ticker = launch {
            while (true) {
                delay(PROGRESS_MS)
                ledger = ledger.progress(entry.taskId, progress.copied)
                host.export.value = activity()
                if (host.ui.foreground.value) host.ui.broadcast(EVENT, items())
            }
        }
        try {
            withContext(Dispatchers.IO) {
                folder.save(
                    source = source,
                    name = entry.name,
                    temporaryName = ExportSafety.temporaryName(entry.taskId),
                    onPartial = { uri ->
                        unfinished.add(uri.toString())
                        withContext(Dispatchers.Main.immediate) { ledger = ledger.partial(entry.taskId, uri.toString()) }
                        persist()
                    },
                    onProgress = { progress.copied = it },
                    onWritten = { ledger[entry.taskId]?.partial?.let(unfinished::remove) },
                )
            }
        } finally {
            ticker.cancel()
        }
    }

    private class Progress {
        @Volatile
        var copied = 0L
    }

    /** 先把结果写进磁盘上的台账，再决定能否删除原文件，最后才告诉界面。 */
    private suspend fun finish(taskId: String, source: ExportSource, saved: SavedCopy) {
        val target = saved.uri.toString()
        ledger = ledger.finish(taskId, target)
        val recorded = save()
        val mayDelete =
            ExportSafety.mayDeleteSource(ledger[taskId], target, saved.uri.authority, saved.sizeVerified, recorded)
        val deleted = mayDelete && withContext(Dispatchers.IO) { source.unchanged() && source.delete() }
        if (deleted) {
            ledger = ledger.sourceDeleted(taskId)
            save()
        }
        publish()
        AppDiagnostics.event("export done: ${source.total} bytes, recorded=$recorded, original deleted=$deleted")
    }

    private fun reasonOf(error: Exception, entry: ExportEntry, folder: TreeFolder): ExportFailureReason = when {
        error is ExportFailure -> error.reason
        BridgeErrors.isOutOfSpace(error) -> ExportFailureReason.NoSpace
        !File(entry.source).exists() -> ExportFailureReason.SourceMissing
        !folder.isAvailable() -> ExportFailureReason.FolderUnavailable
        else -> ExportFailureReason.Other
    }

    // ── 调用 ──

    private suspend fun pickTree(): Map<String, String> {
        restored.await()
        val previous = tree()
        val picked = try {
            host.ui.launch(ActivityResultContracts.OpenDocumentTree(), previous)
        } catch (e: ActivityNotFoundException) {
            throw app.failure(Code.UNSUPPORTED, "no system folder picker", R.string.mobileNoFilePicker, cause = e)
        } ?: throw BridgeException.cancelled()
        // 选定之后即使界面关闭也要做完，否则授权与偏好会不一致。
        return withContext(NonCancellable) {
            choosing = picked
            try {
                val label = accept(picked)
                if (previous == null) ledger = ledger.handled(now())
                ledger = ledger.retarget(picked.toString())
                host.prefs.set(mapOf(PREF_TREE to picked.toString(), PREF_TREE_LABEL to label))
                commit()
                mapOf("uri" to picked.toString(), "label" to label)
            } finally {
                choosing = null
                releaseUnusedTrees()
            }
        }
    }

    /** 持久保存授权，重启后仍有效。@return 文件夹的显示名。 */
    private suspend fun accept(tree: Uri): String {
        try {
            resolver.takePersistableUriPermission(tree, ACCESS)
        } catch (e: SecurityException) {
            throw app.failure(Code.PERMISSION_DENIED, "cannot keep access to the folder", R.string.appExportFolderReadOnly, cause = e)
        }
        return withContext(Dispatchers.IO) {
            val folder = TreeFolder(resolver, tree)
            if (!folder.isAvailable()) {
                throw app.failure(Code.PERMISSION_DENIED, "the folder is not writable", R.string.appExportFolderReadOnly)
            }
            folder.displayName()?.takeIf { it.isNotBlank() }
                ?: DocumentsContract.getTreeDocumentId(tree).trimEnd('/').substringAfterLast('/').substringAfterLast(':')
        }
    }

    /** 关闭完成后复制：放弃没有完成的条目，已存好的文件不动。 */
    private suspend fun clearTree() {
        restored.await()
        withContext(NonCancellable) {
            host.prefs.set(mapOf(PREF_TREE to null, PREF_TREE_LABEL to null))
            for (entry in ledger.entries) if (entry.state != ExportState.Done) drop(entry.taskId)
            releaseUnusedTrees()
        }
    }

    private suspend fun retry(taskId: String) {
        restored.await()
        val entry = ledger[taskId] ?: throw BridgeException.notFound("export")
        if (entry.state != ExportState.Failed) return
        val tree = tree()
        if (tree == null || !withContext(Dispatchers.IO) { TreeFolder(resolver, tree).isGranted() }) {
            throw app.failure(Code.PERMISSION_DENIED, "no access to the export folder", R.string.appExportFolderUnavailable)
        }
        ledger = ledger.retry(taskId, tree.toString())
        commit()
        kick()
    }

    /** 系统限制每个应用持有的授权数，放弃导出不再用到的文件夹。共享诊断日志目录的授权不归本领域管，要留着。 */
    private fun releaseUnusedTrees() {
        val used = buildSet {
            tree()?.let(::add)
            choosing?.let(::add)
            for (entry in ledger.entries) {
                if (entry.state == ExportState.Waiting || entry.state == ExportState.Copying) add(Uri.parse(entry.tree))
                entry.partial?.let { add(TreeFolder.treeOf(Uri.parse(it))) }
            }
        }
        for (permission in resolver.persistedUriPermissions) {
            if (!DocumentsContract.isTreeUri(permission.uri) || permission.uri in used ||
                SharedDiagnosticLogs.isLogTree(permission.uri)
            ) continue
            val held = (if (permission.isReadPermission) Intent.FLAG_GRANT_READ_URI_PERMISSION else 0) or
                (if (permission.isWritePermission) Intent.FLAG_GRANT_WRITE_URI_PERMISSION else 0)
            resolver.releasePersistableUriPermission(permission.uri, held)
        }
    }

    // ── 状态 ──

    private fun tree(): Uri? = host.prefs.string(PREF_TREE)?.let(Uri::parse)?.takeIf(DocumentsContract::isTreeUri)

    private fun items(): Map<String, Any?> =
        mapOf("items" to ledger.entries.map { entry -> entry.toWire(entry.failure?.let { app.str(textOf(it)) }) })

    private fun activity(): ExportActivity? = ledger.active?.let { entry ->
        val others = if (entry.state == ExportState.Waiting) ledger.waitingCount - 1 else ledger.waitingCount
        ExportActivity(entry.name, entry.copied, entry.total, others)
    }

    private suspend fun commit() {
        publish()
        save()
    }

    private fun publish() {
        host.export.value = activity()
        failures.value = ExportFailures.of(ledger.entries)
        host.ui.broadcast(EVENT, items())
    }

    /** 写不下台账时复制仍可继续，只是重启后不记得。@return 当前台账是否确实落盘。 */
    private suspend fun save(): Boolean = try {
        persist()
        true
    } catch (e: IOException) {
        AppDiagnostics.event("export ledger write failed: ${e.javaClass.simpleName}")
        false
    }

    private suspend fun persist() = withContext(NonCancellable + Dispatchers.IO) {
        // 排队写入，每次都写最新的台账，旧内容不会盖掉新内容。
        writing.withLock { file.save(ledger.encode()) }
    }

    private fun now(): Long = System.currentTimeMillis() / 1000

    private companion object {
        const val EVENT = "export.changed"
        const val PREF_TREE = "mobile.export_tree"
        const val PREF_TREE_LABEL = "mobile.export_tree_label"
        const val PREF_MODE = "mobile.export_mode"

        /** 其余取值（含未设置）都是复制。 */
        const val MODE_MOVE = "move"
        const val PROGRESS_MS = 1_000L
        const val ACCESS = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
    }
}
