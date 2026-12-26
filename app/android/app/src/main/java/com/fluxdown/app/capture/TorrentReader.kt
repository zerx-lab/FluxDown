package com.fluxdown.app.capture

import android.content.Context
import android.net.Uri
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.files.displayName
import com.fluxdown.app.files.readDocument
import com.fluxdown.app.host.failureOf
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.capture.TorrentFile

/** 其他应用交来的种子文件。临时读取权限随来源窗口结束，因此收到后立即读进内存。 */
internal sealed interface TorrentRead {
    class Loaded(val name: String, val data: ByteArray) : TorrentRead

    /** [text] 可以直接显示。 */
    class Rejected(val text: String) : TorrentRead

    companion object {
        /** 在 IO 线程调用。 */
        fun from(context: Context, uri: Uri): TorrentRead = try {
            read(context, uri)
        } catch (e: RuntimeException) {
            // 提供方是其他应用，它的异常会原样抛到这里，不能让它拖垮本应用。
            AppDiagnostics.event("capture: provider failed (${e.javaClass.simpleName})")
            unreadable(context, uri)
        }

        /** 不访问提供方，来源没有响应时也能用。 */
        fun unreadable(context: Context, uri: Uri) =
            Rejected(context.str(R.string.torrentImportReadFailed, "name" to (uri.lastPathSegment ?: "file")))

        private fun read(context: Context, uri: Uri): TorrentRead {
            val name = displayName(context, uri)
            val data = try {
                readDocument(context, uri, name, TorrentFile::read)
            } catch (e: BridgeException) {
                val failure = context.failureOf(e)
                AppDiagnostics.rejected("capture: torrent not readable", failure)
                return failure.text?.let(::Rejected) ?: unreadable(context, uri)
            }
            val text = when (TorrentFile.validate(data)) {
                null -> return Loaded(name, data)
                TorrentFile.Issue.Empty -> R.string.torrentImportEmpty
                TorrentFile.Issue.TooLarge -> R.string.torrentImportTooLarge
                TorrentFile.Issue.NotTorrent -> R.string.torrentImportNotTorrent
            }
            return Rejected(context.str(text, "name" to name))
        }
    }
}
