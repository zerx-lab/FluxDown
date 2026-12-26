package com.fluxdown.app.tile

import android.annotation.SuppressLint
import android.app.Activity
import android.app.PendingIntent
import android.app.StatusBarManager
import android.content.ComponentName
import android.content.Intent
import android.graphics.drawable.Icon
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import androidx.annotation.RequiresApi
import com.fluxdown.app.R
import com.fluxdown.app.host.failure
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeException
import kotlin.coroutines.resume
import kotlinx.coroutines.suspendCancellableCoroutine

/** 快捷设置磁贴「下载已复制的链接」。这里读不到剪贴板，由打开的窗口读取。 */
class DownloadTileService : TileService() {
    override fun onStartListening() {
        val tile = qsTile ?: return
        tile.state = Tile.STATE_INACTIVE
        tile.label = str(R.string.appTileDownloadCopied)
        tile.updateTile()
    }

    override fun onClick() {
        if (isLocked) unlockAndRun(::open) else open()
    }

    @SuppressLint("StartActivityAndCollapseDeprecated")
    private fun open() {
        val intent = Intent(this, ClipboardDownloadActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION")
            startActivityAndCollapse(intent)
        }
    }
}

/** 请系统询问用户是否添加磁贴；取值见契约 §3.6。 */
internal suspend fun requestDownloadTile(activity: Activity): String =
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) requestAddTile(activity) else "unsupported"

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
private suspend fun requestAddTile(activity: Activity): String {
    val result = suspendCancellableCoroutine { continuation ->
        activity.getSystemService(StatusBarManager::class.java).requestAddTileService(
            ComponentName(activity, DownloadTileService::class.java),
            activity.str(R.string.appTileDownloadCopied),
            Icon.createWithResource(activity, R.drawable.ic_stat_download),
            activity.mainExecutor,
        ) { continuation.resume(it) }
    }
    return when (result) {
        StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ADDED -> "added"
        StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ALREADY_ADDED -> "alreadyAdded"
        StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_NOT_ADDED -> "dismissed"
        StatusBarManager.TILE_ADD_REQUEST_ERROR_NO_STATUS_BAR_SERVICE -> "unsupported"
        else -> throw activity.failure(BridgeException.Code.UNAVAILABLE, "tile request failed: $result", R.string.appTileAddFailed)
    }
}
