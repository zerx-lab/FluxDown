package com.fluxdown.app.files

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import com.fluxdown.core.files.DocumentPaths
import com.fluxdown.core.files.FileMime
import java.io.File

// 由本机路径得到交给其他应用的 Intent。FileProvider 会解析真实路径，在 IO 线程调用。

/** 只读授权用的地址；文件不在 `res/xml/file_paths.xml` 声明的根目录内时为 null。 */
fun contentUri(context: Context, file: File): Uri? = try {
    FileProvider.getUriForFile(context, "${context.packageName}.files", file)
} catch (e: IllegalArgumentException) {
    Log.w(TAG, "file is outside the FileProvider roots: ${e.message}")
    null
}

fun mimeForFile(fileName: String): String =
    FileMime.resolve(fileName) { MimeTypeMap.getSingleton().getMimeTypeFromExtension(it) }

/**
 * 打开文件：有应用能处理精确类型时直接交给它（APK 由此进入系统安装确认），否则让用户从全部应用里选。
 * 无法授权时为 null。
 */
fun viewFileIntent(context: Context, file: File): Intent? {
    val uri = contentUri(context, file) ?: return null
    // 通配类型不直接交给默认应用。
    return directViewIntent(context, file, uri)
        ?: Intent.createChooser(viewIntent(uri, FileMime.UNKNOWN), null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
}

/** 直接交给能处理精确类型的应用；没有这样的应用或无法授权时为 null。 */
internal fun directViewIntent(context: Context, file: File): Intent? =
    contentUri(context, file)?.let { directViewIntent(context, file, it) }

private fun directViewIntent(context: Context, file: File, uri: Uri): Intent? {
    val mime = mimeForFile(file.name)
    if (mime == FileMime.UNKNOWN) return null
    val view = viewIntent(uri, mime)
    return if (view.resolveActivity(context.packageManager) == null) null else view.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
}

/** 系统里有没有能打开这个文件的应用；选择器自己不会报告「没有」。 */
internal fun hasViewer(context: Context, file: File): Boolean {
    val uri = contentUri(context, file) ?: return false
    return sequenceOf(mimeForFile(file.name), FileMime.UNKNOWN)
        .any { viewIntent(uri, it).resolveActivity(context.packageManager) != null }
}

/** 分享文件的系统面板；无法授权时为 null。 */
fun shareFileIntent(context: Context, file: File): Intent? {
    val send = sendFileIntent(context, file) ?: return null
    return Intent.createChooser(send, null)
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
}

internal fun sendFileIntent(context: Context, file: File): Intent? =
    contentUri(context, file)?.let { sendIntent(listOf(SharedFile(file.name, it))) }

internal class SharedFile(val name: String, val uri: Uri)

/** 分享一个或多个文件，[files] 不为空。读权限随 `ClipData` 授予，多个文件时必须全部列在里面。 */
internal fun sendIntent(files: List<SharedFile>): Intent {
    val first = files.first()
    val send = if (files.size == 1) {
        Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, first.uri)
    } else {
        Intent(Intent.ACTION_SEND_MULTIPLE)
            .putParcelableArrayListExtra(Intent.EXTRA_STREAM, files.mapTo(ArrayList(files.size)) { it.uri })
    }
    send.clipData = ClipData.newRawUri(first.name, first.uri).apply {
        for (file in files.drop(1)) addItem(ClipData.Item(file.uri))
    }
    return send
        .setType(FileMime.common(files.map { mimeForFile(it.name) }))
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
}

/** 在系统文件管理器里显示外部存储的目录；[documentId] 来自 [folderDocumentId]。 */
internal fun viewFolderIntent(documentId: String): Intent =
    Intent(Intent.ACTION_VIEW)
        .setDataAndType(
            DocumentsContract.buildDocumentUri(DocumentPaths.EXTERNAL_STORAGE, documentId),
            DocumentsContract.Document.MIME_TYPE_DIR,
        )
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

private fun viewIntent(uri: Uri, mime: String): Intent =
    Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)

private const val TAG = "FluxDown"
