package com.fluxdown.app.system

import android.app.Activity
import android.app.ActivityManager
import android.app.KeyguardManager
import android.app.NotificationManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.view.WindowManager
import androidx.activity.result.contract.ActivityResultContracts
import com.fluxdown.app.R
import com.fluxdown.app.browser.BrowserEntry
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.BridgeException.Code

/** 契约 §3.6 的权限与系统设置，以及 §3.4 的 `secure.authenticate`。 */
class SystemDomain(private val host: HostContext) : HostDomain {
    private val app = host.app
    private val permissions = Permissions(host)

    override fun register(calls: CallRegistry) {
        calls.on("permission.status") { args -> mapOf("state" to permissions.status(activity, args.string("name"))) }
        calls.on("permission.request") { args -> mapOf("state" to permissions.request(activity, args.string("name"))) }
        calls.on("system.openSettings") { args -> openSettings(activity, args.string("page")) }
        calls.on("system.openUrl") { args -> openUrl(activity, args.string("url")) }
        calls.on("system.leave") { activity.moveTaskToBack(true) }
        calls.on("system.keepAwake") { args -> keepAwake(activity, args.bool("on")) }
        calls.on("system.background") { background() }
        calls.on("secure.authenticate") { args -> mapOf("ok" to authenticate(args.string("reason"))) }
    }

    override fun onSurfaceDestroyed(surface: HostSurface) = keepAwake(surface.activity, false)

    /** 从最具体的页面开始尝试；旧系统和精简系统缺少的页面退到应用详情。 */
    private fun openSettings(activity: Activity, page: String) {
        val details = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri(app))
        val notifications = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, app.packageName)
        val pages = when (page) {
            "app" -> listOf(details)
            "notifications" -> listOf(notifications, details)
            "promoted" ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) {
                    val promoted = Intent(Settings.ACTION_APP_NOTIFICATION_PROMOTION_SETTINGS)
                        .putExtra(Settings.EXTRA_APP_PACKAGE, app.packageName)
                    listOf(promoted, notifications, details)
                } else {
                    throw BridgeException.unsupported("promoted notifications")
                }
            "defaultLinks" ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    listOf(Intent(Settings.ACTION_APP_OPEN_BY_DEFAULT_SETTINGS, packageUri(app)), details)
                } else {
                    listOf(details)
                }
            "battery" -> listOf(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS), details)
            else -> throw BridgeException.invalid("unknown settings page: $page")
        }
        if (pages.none { start(activity, it) }) {
            throw app.failure(Code.UNSUPPORTED, "no settings page can be opened: $page", R.string.mobileNoSettingsApp)
        }
    }

    /** 只打开网页与邮件地址：其他协议可能启动任意应用组件。 */
    private fun openUrl(activity: Activity, url: String) {
        val uri = Uri.parse(url.trim()).normalizeScheme()
        if (uri.scheme !in WEB_SCHEMES) throw BridgeException.invalid("url scheme is not allowed")
        val intent = BrowserEntry.openElsewhere(activity, Intent(Intent.ACTION_VIEW, uri))
        if (intent == null || !start(activity, intent)) {
            throw app.failure(Code.NOT_FOUND, "no app can open the link", R.string.mobileNoBrowser)
        }
    }

    private fun start(activity: Activity, intent: Intent): Boolean = try {
        activity.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        true
    } catch (_: ActivityNotFoundException) {
        false
    }

    /** 只在这个窗口可见时保持亮屏，窗口销毁后系统自动恢复。 */
    private fun keepAwake(activity: Activity, on: Boolean) {
        if (on) {
            activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    private fun background(): Map<String, Any> = mapOf(
        // 只有 iOS 有；Android 由前台服务继续下载。
        "continuedProcessing" to false,
        "promoted" to when {
            Build.VERSION.SDK_INT < Build.VERSION_CODES.BAKLAVA -> "unsupported"
            app.getSystemService(NotificationManager::class.java).canPostPromotedNotifications() -> "on"
            else -> "off"
        },
        // Android 9 起用户可以限制应用后台运行，此时前台服务会被系统停止。
        "restricted" to (
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
                app.getSystemService(ActivityManager::class.java).isBackgroundRestricted
            ),
    )

    /** 系统的设备验证界面，生物识别与锁屏密码都可用。没有设置锁屏时无从验证，直接放行；用户取消为 false。 */
    private suspend fun authenticate(reason: String): Boolean {
        val keyguard = app.getSystemService(KeyguardManager::class.java)
        if (!keyguard.isDeviceSecure) return true
        @Suppress("DEPRECATION") // 替代品 BiometricPrompt 在 Android 10 及以下不能可靠地退到锁屏密码。
        val confirm = keyguard.createConfirmDeviceCredentialIntent(reason, null) ?: return true
        val result = try {
            host.ui.launch(ActivityResultContracts.StartActivityForResult(), confirm)
        } catch (e: ActivityNotFoundException) {
            throw BridgeException(Code.UNSUPPORTED, "device credential screen is missing", cause = e)
        }
        return result.resultCode == Activity.RESULT_OK
    }

    private companion object {
        val WEB_SCHEMES = setOf("http", "https", "mailto")
    }
}
