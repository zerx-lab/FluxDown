package com.fluxdown.app.system

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.edit
import com.fluxdown.app.R
import com.fluxdown.app.files.hasSharedStorageAccess
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException

/** 契约 §3.6 的四种权限。系统没有这项权限时如实返回 `unsupported`，不冒充已授予。 */
internal class Permissions(private val host: HostContext) {
    private val app = host.app

    /** 与旧版本同一个文件；系统不提供「有没有问过」，只能自己记。 */
    private val asked = app.getSharedPreferences("fluxdown_service", Context.MODE_PRIVATE)

    fun status(activity: Activity, name: String): String = when (name) {
        "notifications" -> when {
            NotificationManagerCompat.from(app).areNotificationsEnabled() -> GRANTED
            // Android 12 及以下没有授权框，只能由用户在系统设置里打开。
            Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU -> DENIED
            else -> refusal(activity, Manifest.permission.POST_NOTIFICATIONS, ASKED_NOTIFICATIONS)
        }
        "allFiles" -> when {
            hasSharedStorageAccess(app) -> GRANTED
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.R -> DENIED
            else -> refusal(activity, Manifest.permission.WRITE_EXTERNAL_STORAGE, ASKED_STORAGE)
        }
        "localNetwork" -> when {
            Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN -> UNSUPPORTED
            !host.localNetwork.isMissing -> GRANTED
            else -> refusal(activity, LocalNetworkAccess.PERMISSION, LocalNetworkAccess.ASKED)
        }
        "batteryUnrestricted" ->
            if (app.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(app.packageName)) GRANTED else DENIED
        else -> throw BridgeException.invalid("unknown permission: $name")
    }

    /** 询问并返回新的状态；已授予或系统没有这项权限时不打扰用户。 */
    suspend fun request(activity: Activity, name: String): String {
        val before = status(activity, name)
        if (before == GRANTED || before == UNSUPPORTED) return before
        when (name) {
            "notifications" ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    ask(Manifest.permission.POST_NOTIFICATIONS, ASKED_NOTIFICATIONS)
                }
            "allFiles" -> when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.R -> visit(
                    Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, packageUri(app)),
                    Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION),
                )
                // 问过、又不必再解释：用户选过「不再询问」，再问系统也不会弹出来。
                before == DENIED && !activity.shouldShowRequestPermissionRationale(Manifest.permission.WRITE_EXTERNAL_STORAGE) ->
                    visit(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri(app)))
                else -> ask(Manifest.permission.WRITE_EXTERNAL_STORAGE, ASKED_STORAGE)
            }
            "localNetwork" -> host.localNetwork.request()
            "batteryUnrestricted" -> visit(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
        }
        return status(activity, name)
    }

    private suspend fun ask(permission: String, key: String) {
        host.ui.launch(ActivityResultContracts.RequestPermission(), permission)
        // 询问期间窗口被关闭会抛出，不算问过。
        asked.edit { putBoolean(key, true) }
    }

    /** 打开系统设置页并等用户返回；精简系统可能缺少前面的页面。 */
    private suspend fun visit(vararg pages: Intent) {
        for (page in pages) {
            try {
                host.ui.launch(ActivityResultContracts.StartActivityForResult(), page)
                return
            } catch (_: ActivityNotFoundException) {
                continue
            }
        }
        throw app.failure(BridgeException.Code.UNSUPPORTED, "no settings page can be opened", R.string.mobileNoSettingsApp)
    }

    private fun refusal(activity: Activity, permission: String, key: String): String =
        if (asked.getBoolean(key, false) || activity.shouldShowRequestPermissionRationale(permission)) DENIED else UNDETERMINED

    private companion object {
        const val GRANTED = "granted"
        const val DENIED = "denied"
        const val UNDETERMINED = "undetermined"
        const val UNSUPPORTED = "unsupported"

        /** 通知领域首次下载时的自动询问也读写这个键。 */
        const val ASKED_NOTIFICATIONS = "notif_permission_asked"
        const val ASKED_STORAGE = "storage_permission_asked"
    }
}

internal fun packageUri(context: Context): Uri = Uri.fromParts("package", context.packageName, null)
