package com.fluxdown.app.export

import android.content.ContentResolver
import android.database.Cursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.webkit.MimeTypeMap
import com.fluxdown.core.export.ExportFailureReason
import com.fluxdown.core.export.ExportSource
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

/** 复制失败、并且能给出具体原因。 */
internal class ExportFailure(val reason: ExportFailureReason, cause: Throwable? = null) : IOException(reason.name, cause)

/**
 * 存好的成品；[sizeVerified] = 目标是普通文件，已同步并核对过大小。只给管道的来源无法核对；
 * 网盘给出本地缓存文件时也会通过，不代表已经上传。
 */
internal class SavedCopy(val uri: Uri, val sizeVerified: Boolean)

/** 用户授权的一个文件夹。除构造外都会访问文档提供者，在 IO 线程调用。 */
internal class TreeFolder(private val resolver: ContentResolver, val tree: Uri) {
    private val root: Uri = DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree))

    fun isGranted(): Boolean = resolver.persistedUriPermissions.any { it.uri == tree && it.isReadPermission && it.isWritePermission }

    /** 授权有效、文件夹还在，并且可以新建文件。 */
    fun isAvailable(): Boolean = isGranted() && flags(root) and Document.FLAG_DIR_SUPPORTS_CREATE != 0

    fun displayName(): String? = nameOf(root)

    /**
     * 删除半成品，文件夹连同下级。[isPartial] 按它现在的名字判断是否确实没写完，不是就原样留下。
     * @return 不用再管它：已不存在、不是半成品，或授权已失效；false = 现在删不掉，以后再试。
     */
    fun discard(partial: Uri, isPartial: (String) -> Boolean): Boolean {
        if (!isGranted()) return true
        // 文件夹可用而它查不到，就是不在了。
        val name = nameOf(partial) ?: return isAvailable()
        if (!isPartial(name)) return true
        return try {
            provider { DocumentsContract.deleteDocument(resolver, partial) }
        } catch (_: IOException) {
            nameOf(partial) == null && isAvailable()
        }
    }

    private fun nameOf(document: Uri): String? = query(document, Document.COLUMN_DISPLAY_NAME) { it.getString(0) }

    /**
     * 以隐藏的临时名写完全部内容，再改成 [name]；重名由提供者另取名字。
     * [onPartial] 在写入内容之前调用，返回之后半成品已有记录。[onProgress] 给出累计字节数。
     * [onWritten] 在内容全部写完、改名之前调用：此后它可能已是成品，不能再当作没写完的删除。
     */
    suspend fun save(
        source: ExportSource,
        name: String,
        temporaryName: String,
        onPartial: suspend (Uri) -> Unit,
        onProgress: (Long) -> Unit,
        onWritten: () -> Unit,
    ): SavedCopy {
        // 新建与记录之间不能被取消，否则半成品没有人清理。
        suspend fun begin(name: String, mime: String): Uri = withContext(NonCancellable) {
            create(root, name, if (source.isDirectory) Document.MIME_TYPE_DIR else mime).also { onPartial(it) }
        }
        var top = begin(temporaryName, UNKNOWN_MIME)
        val renames = flags(top) and Document.FLAG_SUPPORTS_RENAME != 0
        if (!renames) {
            if (!discard(top) { true }) throw IOException("temporary document cannot be deleted")
            top = begin(name, mimeOf(name))
        }

        val folders = HashMap<String, Uri>()
        var copied = 0L
        var verified = true
        val total = source.total
        for (item in source.items) {
            currentCoroutineContext().ensureActive()
            val target = when {
                item.path.isEmpty() -> top
                item.isDirectory -> create(folders.getValue(item.parent), item.name, Document.MIME_TYPE_DIR)
                else -> create(folders.getValue(item.parent), item.name, mimeOf(item.name))
            }
            if (item.isDirectory) {
                folders[item.path] = target
                continue
            }
            val start = copied
            verified = write(source, item, target, remaining = total - start) { onProgress(start + it) } && verified
            copied += item.length
        }
        if (!source.unchanged()) throw ExportFailure(ExportFailureReason.SourceChanged)
        currentCoroutineContext().ensureActive()
        onWritten()
        val saved = if (renames) {
            provider { DocumentsContract.renameDocument(resolver, top, name) } ?: throw IOException("document was not renamed")
        } else {
            top
        }
        return SavedCopy(saved, verified)
    }

    /** @return 是否已落盘并核对大小。 */
    private suspend fun write(
        source: ExportSource,
        item: ExportSource.Item,
        target: Uri,
        remaining: Long,
        onProgress: (Long) -> Unit,
    ): Boolean {
        val descriptor: ParcelFileDescriptor =
            provider { resolver.openFileDescriptor(target, "w") } ?: throw IOException("provider returned no file")
        return descriptor.use {
            val fd = it.fileDescriptor
            val regular = system { OsConstants.S_ISREG(Os.fstat(fd).st_mode) }
            if (regular) {
                val space = system { Os.fstatvfs(fd) }
                if (space.f_bavail * space.f_frsize < remaining) throw ExportFailure(ExportFailureReason.NoSpace)
            }
            var written = 0L
            FileInputStream(source.file(item)).use { input ->
                val output = FileOutputStream(fd)
                val buffer = ByteArray(BUFFER_BYTES)
                while (true) {
                    currentCoroutineContext().ensureActive()
                    val count = input.read(buffer)
                    if (count < 0) break
                    output.write(buffer, 0, count)
                    written += count
                    onProgress(written)
                }
            }
            if (written != item.length) throw ExportFailure(ExportFailureReason.SourceChanged)
            if (regular) {
                fd.sync()
                if (system { Os.fstat(fd).st_size } != item.length) throw IOException("saved file has the wrong size")
            }
            regular
        }
    }

    private fun create(parent: Uri, name: String, mime: String): Uri =
        provider { DocumentsContract.createDocument(resolver, parent, mime, name) } ?: throw IOException("document was not created")

    /** 查不到时为 0。 */
    private fun flags(document: Uri): Int = query(document, Document.COLUMN_FLAGS) { it.getInt(0) } ?: 0

    private fun <T> query(document: Uri, column: String, read: (Cursor) -> T?): T? = try {
        provider {
            resolver.query(document, arrayOf(column), null, null, null)?.use { if (it.moveToFirst()) read(it) else null }
        }
    } catch (_: IOException) {
        null
    }

    /** 与提供者按扩展名推断的结果一致，否则它会在文件名后再加一个扩展名。 */
    private fun mimeOf(name: String): String =
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: UNKNOWN_MIME

    companion object {
        private const val UNKNOWN_MIME = "application/octet-stream"
        private const val BUFFER_BYTES = 256 * 1024

        /** 半成品所在的授权文件夹。 */
        fun containing(resolver: ContentResolver, document: Uri): TreeFolder = TreeFolder(resolver, treeOf(document))

        fun treeOf(document: Uri): Uri =
            DocumentsContract.buildTreeDocumentUri(document.authority, DocumentsContract.getTreeDocumentId(document))

        /** 提供者在另一个进程，授权失效、卷被拔出、不支持的操作都以各种运行时异常返回。 */
        private inline fun <T> provider(call: () -> T): T = try {
            call()
        } catch (e: RuntimeException) {
            throw IOException("document provider failed", e)
        }

        private inline fun <T> system(call: () -> T): T = try {
            call()
        } catch (e: ErrnoException) {
            throw IOException(e)
        }
    }
}
