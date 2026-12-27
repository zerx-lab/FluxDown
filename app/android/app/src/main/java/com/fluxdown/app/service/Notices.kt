package com.fluxdown.app.service

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.net.Uri
import androidx.annotation.StringRes
import androidx.core.app.NotificationCompat
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str

/** 通知渠道；id 沿用旧版本，用户在系统里对渠道的设置继续有效。 */
internal enum class NoticeChannel(
    val id: String,
    val importance: Int,
    @StringRes val title: Int,
    @StringRes val description: Int? = null,
) {
    Downloads(
        "fluxdown_downloads", NotificationManager.IMPORTANCE_LOW,
        R.string.mobileDlNotifChannel, R.string.mobileDlNotifChannelDesc,
    ),
    TaskProgress(
        "fluxdown_task_progress", NotificationManager.IMPORTANCE_LOW,
        R.string.mobileDlNotifTaskChannel, R.string.mobileDlNotifTaskChannelDesc,
    ),
    Completed("fluxdown_completed", NotificationManager.IMPORTANCE_DEFAULT, R.string.mobileNotifChannelCompleted),
    Failed("fluxdown_failed", NotificationManager.IMPORTANCE_HIGH, R.string.mobileNotifChannelFailed),
    Selection("fluxdown_selection", NotificationManager.IMPORTANCE_HIGH, R.string.mobileNotifChannelSelection),
}

/** 发布与撤回通知。没有通知权限或渠道被关闭时不发，下载不受影响。 */
internal class Notices(private val app: Context) {
    private val manager = checkNotNull(app.getSystemService(NotificationManager::class.java))

    /** 创建渠道；已存在的只更新名称，重要程度保持用户的选择。 */
    fun ensureChannels() {
        manager.createNotificationChannels(
            NoticeChannel.entries.map { channel ->
                NotificationChannel(channel.id, app.str(channel.title), channel.importance).apply {
                    description = channel.description?.let { app.str(it) }
                    if (channel.importance == NotificationManager.IMPORTANCE_LOW) setShowBadge(false)
                }
            },
        )
    }

    fun allows(channel: NoticeChannel): Boolean =
        manager.areNotificationsEnabled() &&
            manager.getNotificationChannel(channel.id)?.importance != NotificationManager.IMPORTANCE_NONE

    fun builder(channel: NoticeChannel): NotificationCompat.Builder =
        NotificationCompat.Builder(app, channel.id)
            .setSmallIcon(R.drawable.ic_stat_download)
            .setColor(app.getColor(R.color.brand))

    /** 没有权限时系统直接丢弃，不会抛出。 */
    @SuppressLint("MissingPermission")
    fun post(tag: String?, id: Int, notification: Notification) = manager.notify(tag, id, notification)

    fun cancel(tag: String?, id: Int) = manager.cancel(tag, id)

    /** 这条通知还在通知栏里，没有被用户划掉。 */
    fun isShown(tag: String?, id: Int): Boolean = shown(tag, id) != null

    /** 还在通知栏里的这条通知，包括上个进程发的；没有时为 null。 */
    fun shown(tag: String?, id: Int): Notification? =
        manager.activeNotifications.firstOrNull { it.tag == tag && it.id == id }?.notification

    /** 上个进程留下的单任务卡片：没有服务会再更新它们。 */
    fun clearOrphanedCards() {
        for (entry in manager.activeNotifications) {
            if (entry.id == CARD_ID && entry.notification.channelId == NoticeChannel.TaskProgress.id) {
                manager.cancel(entry.tag, entry.id)
            }
        }
    }

    companion object {
        /** 前台服务的总进度。 */
        const val SUMMARY_ID = 1001

        /** 单任务进度卡片，以任务 id 为 tag。 */
        const val CARD_ID = 1002

        /** 完成、失败、选择与已暂停，以 tag 区分。 */
        const val EVENT_ID = 2001

        /** 通知的身份。Intent extras 不参与 PendingIntent 的比较，用 URI 区分，不压成可能碰撞的整数。 */
        fun identity(kind: String, id: String): Uri =
            Uri.Builder().scheme(SCHEME).authority(kind).appendPath(id).build()

        const val SCHEME = "fluxdown"
    }
}
