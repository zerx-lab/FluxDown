package com.fluxdown.app.update

import android.annotation.SuppressLint
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import androidx.core.app.NotificationCompat
import com.fluxdown.app.R
import com.fluxdown.app.host.OpenIntents
import com.fluxdown.app.i18n.str
import com.fluxdown.core.update.AppUpdateStatus
import com.fluxdown.core.update.UpdatePhase

/** 应用更新通知。「新版本可用」与「已下载待安装」共用一个 id，后者覆盖前者。渠道与 id 沿用旧版本。 */
internal class UpdateNotifier(private val app: Context) {
    private val manager = checkNotNull(app.getSystemService(NotificationManager::class.java))

    /** @return 是否真的显示；没有权限或渠道被关闭时为 false。 */
    @SuppressLint("MissingPermission") // 没有权限时系统直接丢弃，不会抛出。
    fun notify(status: AppUpdateStatus): Boolean {
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, app.str(R.string.mobileUpdateChannelName), NotificationManager.IMPORTANCE_DEFAULT)
                .apply { description = app.str(R.string.mobileUpdateChannelDesc) },
        )
        if (!manager.areNotificationsEnabled()) return false
        if (manager.getNotificationChannel(CHANNEL)?.importance == NotificationManager.IMPORTANCE_NONE) return false
        val text = if (status.phase == UpdatePhase.Ready) R.string.mobileUpdateReady else R.string.newVersionFound
        manager.notify(
            NOTIFICATION_ID,
            NotificationCompat.Builder(app, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat_download)
                .setColor(app.getColor(R.color.brand))
                .setContentTitle(app.str(R.string.softwareUpdate))
                .setContentText(app.str(text, "v" to status.latestVersion))
                .setContentIntent(OpenIntents.update(app))
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .build(),
        )
        return true
    }

    fun cancel() = manager.cancel(NOTIFICATION_ID)

    private companion object {
        const val CHANNEL = "fluxdown_update"
        const val NOTIFICATION_ID = 3001
    }
}
