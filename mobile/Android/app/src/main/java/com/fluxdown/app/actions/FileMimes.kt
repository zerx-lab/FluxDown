package com.fluxdown.app.actions

import android.content.Intent
import android.net.Uri
import android.webkit.MimeTypeMap
import com.fluxdown.core.files.FileMime

/** 打开已下载文件的 MIME：内置覆盖表优先，其次系统 MimeTypeMap，最后 `*` / `*`。 */
internal fun mimeForFile(fileName: String): String =
    FileMime.resolve(fileName) { MimeTypeMap.getSingleton().getMimeTypeFromExtension(it) }

/** 通配类型不能直接交给默认应用。通知无法在点击后重试，需预查精确类型。 */
internal inline fun fileViewIntent(
    uri: Uri,
    mime: String = FileMime.UNKNOWN,
    canOpen: (Intent) -> Boolean = { true },
): Intent {
    val view = Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime)
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    if (mime != FileMime.UNKNOWN && canOpen(view)) {
        return view.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
    view.setDataAndType(uri, FileMime.UNKNOWN)
    return Intent.createChooser(view, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
}
