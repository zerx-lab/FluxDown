package com.fluxdown.app.files

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.util.Log
import androidx.activity.result.contract.ActivityResultContract
import androidx.activity.result.contract.ActivityResultContracts
import com.fluxdown.app.R
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.BridgeException.Code
import com.fluxdown.core.bridge.CallArgs
import com.fluxdown.core.capture.TorrentFile
import com.fluxdown.core.files.FolderNameError
import com.fluxdown.core.files.ImportText
import com.fluxdown.core.files.createChildDirectory
import com.fluxdown.core.files.isLocalDirectoryWritable
import com.fluxdown.core.files.isPathInStorageRoot
import com.fluxdown.core.files.isProtectedAppDataPath
import com.fluxdown.core.files.listLocalDirectories
import com.fluxdown.core.files.nearestExistingDirectory
import com.fluxdown.core.files.sharedStoragePath
import com.fluxdown.core.files.validateFolderName
import com.fluxdown.core.host.HostErrorCode
import java.io.File
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** 契约 §3.5 的 `files.*`。路径都是本机路径，磁盘操作都在 IO 线程。 */
class FilesDomain(private val host: HostContext) : HostDomain {
    private val app = host.app
    private val torrents = TorrentImports(host)

    override fun register(calls: CallRegistry) {
        calls.on("files.open") { args -> open(activity, args.string("path")) }
        calls.on("files.openFolder") { args -> openFolder(activity, args.string("path")) }
        calls.on("files.share") { args -> mapOf("completed" to share(args)) }
        calls.on("files.canOpen") { args -> canOpen(args.string("path")) }
        calls.on("files.listDirectories") { args -> listDirectories(args.string("path")) }
        calls.on("files.createDirectory") { args -> mapOf("path" to createDirectory(args.string("parent"), args.string("name"))) }
        calls.on("files.checkDirectory") { args -> checkDirectory(args.string("path")) }
        calls.on("files.storage") { storage() }
        calls.on("files.pickTorrents") { mapOf("files" to pickTorrents()) }
        calls.on("files.submitTorrents") { args ->
            torrents.submit(
                link = host.hosts.link(args.string("sessionId")),
                tokens = args.strings("tokens"),
                saveDir = args.string("saveDir").trim(),
                queueId = args.string("queueId"),
                startPaused = args.bool("startPaused"),
            )
        }
        calls.on("files.readText") { args -> readText(args.strings("mimeTypes")) }
        calls.on("files.exportText") { args ->
            mapOf("completed" to exportText(args.string("name"), args.string("mime"), args.string("text")))
        }
    }

    // ── 打开与分享 ──

    private suspend fun open(activity: Activity, path: String) {
        val intent = io(path) {
            val entry = app.localEntry(path)
            if (entry.isDirectory) return@io folderIntent(entry)
            app.requireReadable(entry.file)
            val view = viewFileIntent(app, entry.file) ?: throw notShareable()
            if (!hasViewer(app, entry.file)) throw noApp(R.string.mobileNoAppToOpen)
            view
        }
        start(activity, intent, R.string.mobileNoAppToOpen)
    }

    private suspend fun openFolder(activity: Activity, path: String) {
        val intent = io(path) { folderIntent(app.localEntry(path)) }
        start(activity, intent, R.string.appNoFolderViewer)
    }

    /** 显示目录；给的是文件时显示它所在的目录。 */
    private fun folderIntent(entry: LocalEntry): Intent {
        val folder = if (entry.isDirectory) entry.file else entry.file.parentFile ?: entry.file
        val documentId = documentId(folder.path)
            ?: throw app.failure(Code.UNSUPPORTED, "the system hides this folder", R.string.appFolderHidden)
        val intent = viewFolderIntent(documentId)
        if (intent.resolveActivity(app.packageManager) == null) {
            throw noApp(R.string.appNoFolderViewer)
        }
        return intent
    }

    /** Android 11+ 的系统文件管理器不显示 `Android/data` 等目录。 */
    private fun documentId(path: String): String? =
        storageLayout(app).folderDocumentId(path, restrictAppDirectories = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)

    private fun start(activity: Activity, intent: Intent, noApp: Int) {
        try {
            activity.startActivity(intent)
        } catch (e: ActivityNotFoundException) {
            throw noApp(noApp, e)
        }
    }

    private fun noApp(text: Int, cause: Throwable? = null) =
        app.failure(Code.NOT_FOUND, "no app can handle the request", text, cause = cause)

    private suspend fun canOpen(path: String): Map<String, Boolean> = io(path) {
        val entry = try {
            app.localEntry(path)
        } catch (_: BridgeException) {
            return@io mapOf("file" to false, "folder" to false)
        }
        mapOf(
            "file" to (!entry.isDirectory && succeeds { app.requireReadable(entry.file) } && hasViewer(app, entry.file)),
            "folder" to succeeds { folderIntent(entry) },
        )
    }

    private inline fun succeeds(check: () -> Unit): Boolean = try {
        check()
        true
    } catch (_: BridgeException) {
        false
    }

    private suspend fun share(args: CallArgs): Boolean {
        val send = if ("paths" in args) {
            val paths = args.strings("paths").distinct()
            if (paths.isEmpty()) throw BridgeException.invalid("paths must not be empty")
            // 有一个不能分享就整体拒绝，不悄悄少发。
            io(paths.first()) { sendIntent(paths.map(::sharedFile)) }
        } else {
            Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, args.string("text"))
        }
        return try {
            host.shareAndAwait(send)
        } catch (e: ActivityNotFoundException) {
            throw noApp(R.string.mobileNoAppToOpen, e)
        }
    }

    private fun sharedFile(path: String): SharedFile = try {
        val entry = app.localEntry(path)
        if (entry.isDirectory) throw notShareable()
        app.requireReadable(entry.file)
        SharedFile(entry.file.name, contentUri(app, entry.file) ?: throw notShareable())
    } catch (e: BridgeException) {
        val reason = e.text ?: throw e
        val name = File(path).name.ifEmpty { path }
        throw app.failure(e.code, "cannot share a file", R.string.torrentImportFailed, "name" to name, "error" to reason, cause = e)
    }

    private fun notShareable() =
        app.failure(Code.UNSUPPORTED, "the file cannot be handed to other apps", R.string.mobileOpenFileFailed)

    // ── 目录 ──

    /** 目录已不存在时列出最近的上级；返回的 `path` 是实际列出的目录。 */
    private suspend fun listDirectories(path: String): Map<String, Any?> = io(path) {
        val directory = app.localPath(path)
        app.requireMounted(directory.path)
        val layout = storageLayout(app)
        val access = when {
            layout.isProtected(directory.path) -> "protected"
            canRequestStorageAccess(app, layout, directory.path) -> "needsAccess"
            else -> null
        }
        if (access != null) return@io listing(layout, directory, emptyList(), access)
        val existing = nearestExistingDirectory(directory.path)
            ?: throw app.failure(Code.NOT_FOUND, "no existing parent folder", R.string.mobileLocalFolderReadFailed)
        val children = try {
            listLocalDirectories(existing.path)
        } catch (e: IOException) {
            // 列到一半被拔出的卡要报成存储不可用。
            app.requireMounted(existing.path)
            throw app.failure(Code.IO_ERROR, "cannot list the folder", R.string.mobileLocalFolderReadFailed, cause = e)
        }
        listing(layout, existing, children, "ok")
    }

    private fun listing(layout: StorageLayout, directory: File, children: List<File>, access: String): Map<String, Any?> {
        val shared = sharedStoragePath(directory.path, layout.primary) ?: directory
        // 卷根之上是系统目录，列不出来；界面从那里回到存储位置列表。
        val isVolumeRoot = layout.volumes.any { it.path == shared.path }
        return mapOf(
            "path" to directory.path,
            "parent" to if (isVolumeRoot) null else directory.parent,
            "entries" to children.map { mapOf("name" to it.name, "path" to it.path) },
            "access" to access,
        )
    }

    private suspend fun createDirectory(parent: String, name: String): String = io(parent, WRITE_TIMEOUT_MS) {
        when (validateFolderName(name)) {
            null -> Unit
            FolderNameError.TooLong ->
                throw app.failure(Code.INVALID_ARGUMENT, "the folder name is too long", R.string.mobileLocalFolderNameTooLong)
            FolderNameError.Blank, FolderNameError.Invalid ->
                throw app.failure(Code.INVALID_ARGUMENT, "the folder name is not valid", R.string.mobileLocalFolderNameInvalid)
        }
        val base = app.localPath(parent)
        app.requireMounted(base.path)
        val layout = storageLayout(app)
        if (layout.isProtected(base.path)) {
            throw app.failure(Code.PERMISSION_DENIED, "the system protects this folder", R.string.mobileLocalFolderProtected)
        }
        if (canRequestStorageAccess(app, layout, base.path)) throw app.storageAccessDenied()
        if (!base.isDirectory) {
            throw app.failure(Code.NOT_FOUND, "the parent folder does not exist", R.string.mobileLocalFolderReadFailed)
        }
        try {
            createChildDirectory(base.path, name)
        } catch (e: IOException) {
            app.requireMounted(base.path)
            throw app.failure(
                Code.IO_ERROR, "cannot create the folder", R.string.mobileLocalFolderCreateFailed, "name" to name.trim(), cause = e,
            )
        }
    }

    /** 实际写一个探针文件；目录不存在时按能否创建判断，不留下新目录。 */
    private suspend fun checkDirectory(path: String): Map<String, Any?> = io(path, WRITE_TIMEOUT_MS) {
        val directory = app.localPath(path)
        app.requireMounted(directory.path)
        val layout = storageLayout(app)
        val needsAccess = canRequestStorageAccess(app, layout, directory.path)
        val writable = !needsAccess && !layout.isProtected(directory.path) && isLocalDirectoryWritable(directory.path)
        if (!writable) app.requireMounted(directory.path)
        val shared = sharedStoragePath(directory.path, layout.primary) ?: directory
        mapOf(
            "writable" to writable,
            "needsAccess" to needsAccess,
            "removable" to layout.volumes.any { it.removable && isPathInStorageRoot(shared.path, File(it.path)) },
            "freeBytes" to nearestExistingDirectory(directory.path)?.let(::storageSpace)?.free,
        )
    }

    private fun StorageLayout.isProtected(path: String): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && isProtectedAppDataPath(path, primary, volumeFiles, appRoots)

    /** 每次都重新读取，拔出的卷不会留在结果里。 */
    private suspend fun storage(): Map<String, Any?> {
        val (defaultDir, layout) = io(publicDownloadSaveDir().path) { defaultLocalSaveDir(app).path to storageLayout(app) }
        val volumes = coroutineScope {
            // 逐卷限时：一张没有响应的卡不影响其他卷。
            layout.volumes.map { volume -> async { volumeInfo(volume) } }.awaitAll().filterNotNull()
        }
        return mapOf(
            "defaultDir" to defaultDir,
            "publicDir" to publicDownloadSaveDir().path.takeIf { volumes.any { it["path"] == layout.primary.path } },
            "volumes" to volumes,
        )
    }

    private suspend fun volumeInfo(volume: StorageRoot): Map<String, Any?>? = try {
        io(volume.path) {
            val root = File(volume.path)
            val space = if (isMounted(root)) storageSpace(root) else null
            space?.let {
                mapOf(
                    "label" to volume.label,
                    "path" to volume.path,
                    "removable" to volume.removable,
                    "freeBytes" to it.free,
                    "totalBytes" to it.total,
                )
            }
        }
    } catch (e: BridgeException) {
        Log.w(TAG, "storage volume is not responding: ${e.code}")
        null
    }

    // ── 系统选择器 ──

    private suspend fun pickTorrents(): List<Map<String, Any?>> {
        // 不少文件管理器把种子标成 octet-stream。
        val uris = pick(ActivityResultContracts.OpenMultipleDocuments(), arrayOf(TorrentFile.MIME_TYPE, "application/octet-stream"))
        if (uris.isEmpty()) throw BridgeException.cancelled()
        return torrents.read(uris).map { it.toWire() }
    }

    private suspend fun readText(mimeTypes: List<String>): Map<String, String> {
        val types = mimeTypes.ifEmpty { listOf("*/*") }.toTypedArray()
        val uri = pick(ActivityResultContracts.OpenDocument(), types) ?: throw BridgeException.cancelled()
        return withContext(Dispatchers.IO) {
            val name = displayName(app, uri)
            val data = readDocument(app, uri, name) { ImportText.readAtMost(it, ImportText.MAX_BYTES) }
            if (data.size > ImportText.MAX_BYTES) {
                throw app.failure(Code.INVALID_ARGUMENT, "the import file is too large", R.string.appImportTooLarge, "name" to name)
            }
            val text = ImportText.decode(data)
                ?: throw app.failure(Code.INVALID_ARGUMENT, "the import file is not UTF-8", R.string.appImportNotText, "name" to name)
            mapOf("name" to name, "text" to text)
        }
    }

    private suspend fun exportText(name: String, mime: String, text: String): Boolean {
        val uri: Uri = pick(ActivityResultContracts.CreateDocument(mime), name) ?: return false
        withContext(Dispatchers.IO) { writeDocument(app, uri, name, text) }
        return true
    }

    /** 精简系统可能没有文件选择器。 */
    private suspend fun <I, O> pick(contract: ActivityResultContract<I, O>, input: I): O = try {
        host.ui.launch(contract, input)
    } catch (e: ActivityNotFoundException) {
        throw app.failure(Code.UNSUPPORTED, "no system file picker", R.string.mobileNoFilePicker, cause = e)
    }

    /**
     * 在 IO 线程限时执行：没有响应的存储卡不能让界面一直等待。超时后阻塞的线程自行结束，结果丢弃。
     */
    private suspend fun <T> io(path: String, timeoutMs: Long = READ_TIMEOUT_MS, block: () -> T): T {
        val work = host.scope.async(Dispatchers.IO) { runCatching(block) }
        val result = try {
            withTimeoutOrNull(timeoutMs) { work.await() }
        } finally {
            work.cancel()
        }
        if (result == null) {
            throw app.failure(
                HostErrorCode.Timeout.wire, "the storage did not respond in ${timeoutMs}ms", R.string.mobileLocalFolderTimeout, "dir" to path,
            )
        }
        return result.getOrThrow()
    }

    private companion object {
        const val TAG = "FluxDown"
        const val READ_TIMEOUT_MS = 8_000L
        const val WRITE_TIMEOUT_MS = 10_000L
    }
}
