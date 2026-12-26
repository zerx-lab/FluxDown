package com.fluxdown.app.files

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.util.Log
import com.fluxdown.app.R
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException.Code
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream

// 用户经系统选择器或其他应用交来的 content / file 地址。全部在 IO 线程调用。

/** 文件显示名：content 地址取 `DISPLAY_NAME`，否则取路径末段。 */
fun displayName(context: Context, uri: Uri): String {
    if (uri.scheme == ContentResolver.SCHEME_CONTENT) {
        try {
            context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) cursor.getString(0)?.takeIf { it.isNotBlank() }?.let { return it }
            }
        } catch (e: SecurityException) {
            Log.i(TAG, "document name is not readable: ${e.javaClass.simpleName}")
        } catch (e: IllegalArgumentException) {
            Log.i(TAG, "document name is not available: ${e.javaClass.simpleName}")
        }
    }
    return uri.lastPathSegment?.substringAfterLast('/')?.takeIf { it.isNotBlank() } ?: "file"
}

/** [read] 必须限量：来源可能给出很大的文件。 */
internal fun readDocument(context: Context, uri: Uri, name: String, read: (InputStream) -> ByteArray): ByteArray {
    fun unreadable(code: String, cause: Exception) =
        context.failure(code, "cannot read the document", R.string.torrentImportReadFailed, "name" to name, cause = cause)
    return try {
        val input = context.contentResolver.openInputStream(uri) ?: throw FileNotFoundException("provider returned no stream")
        input.use(read)
    } catch (e: FileNotFoundException) {
        throw unreadable(Code.NOT_FOUND, e)
    } catch (e: IOException) {
        throw unreadable(Code.IO_ERROR, e)
    } catch (e: SecurityException) {
        throw unreadable(Code.PERMISSION_DENIED, e)
    }
}

/** 写入刚由系统「保存到」创建的文件；失败时删除它，不留下半个文件。 */
internal fun writeDocument(context: Context, uri: Uri, name: String, text: String) {
    try {
        val output = context.contentResolver.openOutputStream(uri, "wt") ?: throw IOException("provider returned no stream")
        output.use { it.write(text.toByteArray()) }
    } catch (e: Exception) {
        deletePartial(context, uri)
        val code = if (e is SecurityException) Code.PERMISSION_DENIED else Code.IO_ERROR
        throw context.failure(code, "cannot write the document", R.string.appFileSaveFailed, "name" to name, cause = e)
    }
}

private fun deletePartial(context: Context, uri: Uri) {
    try {
        DocumentsContract.deleteDocument(context.contentResolver, uri)
    } catch (e: Exception) {
        // 来源可能不支持删除；原始失败照常上报。
        Log.w(TAG, "partial document not removed: ${e.javaClass.simpleName}")
    }
}

private const val TAG = "FluxDown"
