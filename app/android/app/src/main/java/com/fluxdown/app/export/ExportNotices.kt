package com.fluxdown.app.export

import androidx.annotation.StringRes
import androidx.core.app.NotificationCompat
import com.fluxdown.app.R
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.OpenIntents
import com.fluxdown.app.host.bool
import com.fluxdown.app.i18n.str
import com.fluxdown.app.service.NoticeChannel
import com.fluxdown.app.service.Notices
import com.fluxdown.core.export.ExportFailureReason
import com.fluxdown.core.export.ExportFailures

/**
 * 「没有存到目标文件夹」的通知：任务本身已完成，不提示的话用户不会发现。每种原因至多一条，
 * 用「下载失败」渠道，听从「失败时通知」设置。只在主线程使用。
 */
internal class ExportNotices(private val host: HostContext) {
    private val app = host.app
    private val notices = Notices(app)
    private val shown = HashMap<ExportFailureReason, List<String>>()

    /**
     * 让通知与 [failures] 一致，已经没有失败的原因撤回。
     * @return 这次告诉用户的任务；用户关闭了失败通知时也算，重新打开后不补发旧的。
     */
    fun show(failures: List<ExportFailures>): List<String> {
        val wanted = host.prefs.bool("mobile.notify_on_fail", true)
        val announced = ArrayList<String>()
        for (reason in ExportFailureReason.entries) {
            val current = failures.firstOrNull { it.reason == reason }
            if (current == null) {
                shown -= reason
                notices.cancel(tag(reason), Notices.EVENT_ID)
                continue
            }
            if (current.unannounced) {
                announced += current.taskIds
                if (wanted) post(current)
            } else if (shown[reason] != current.taskIds && notices.isShown(tag(reason), Notices.EVENT_ID)) {
                // 只更新还留着的，用户划掉的不再出现。
                post(current)
            }
            shown[reason] = current.taskIds
        }
        return announced
    }

    private fun post(failures: ExportFailures) {
        val reason = app.str(textOf(failures.reason))
        val names = failures.names.take(NAMES).joinToString("\n") + if (failures.names.size > NAMES) "\n…" else ""
        val builder = notices.builder(NoticeChannel.Failed)
            .setContentIntent(OpenIntents.export(app))
            .setAutoCancel(true)
            // 同一原因又有文件失败时只更新内容，不再响。
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_ERROR)
            .setContentTitle(app.str(R.string.appExportNotSaved, "n" to failures.names.size))
            .setContentText(reason)
            .setStyle(NotificationCompat.BigTextStyle().bigText("$reason\n$names"))
        notices.post(tag(failures.reason), Notices.EVENT_ID, builder.build())
    }

    private fun tag(reason: ExportFailureReason): String = "export.${reason.wire}"

    private companion object {
        /** 展开后最多列出的文件名。 */
        const val NAMES = 5
    }
}

/** 失败原因的文案，界面与通知共用。 */
@StringRes
internal fun textOf(reason: ExportFailureReason): Int = when (reason) {
    ExportFailureReason.FolderUnavailable -> R.string.appExportFolderUnavailable
    ExportFailureReason.NoSpace -> R.string.appExportNoSpace
    ExportFailureReason.SourceMissing -> R.string.mobileFileNotFound
    ExportFailureReason.SourceChanged -> R.string.appExportSourceChanged
    ExportFailureReason.Other -> R.string.appExportFailed
}
