package com.fluxdown.app.browser

import android.app.role.RoleManager
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.SystemClock
import android.provider.Settings
import androidx.activity.result.contract.ActivityResultContracts
import com.fluxdown.app.R
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException.Code

/** 内置浏览器在系统里的入口：默认浏览器，以及桌面上单独的图标。 */
internal class BrowserEntry(private val context: HostContext) {
    private val app = context.app
    private val packages: PackageManager get() = app.packageManager

    fun status(): Map<String, Any> = mapOf("isDefault" to isDefault, "icon" to hasIcon)

    private val isDefault: Boolean
        get() {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) return roles?.isRoleHeld(RoleManager.ROLE_BROWSER) == true
            val page = Intent(Intent.ACTION_VIEW, Uri.parse("http://example.com")).addCategory(Intent.CATEGORY_BROWSABLE)
            return packages.resolveActivity(page, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo?.packageName == app.packageName
        }

    /** 系统没有「默认浏览器」这一项时为 null。 */
    private val roles: RoleManager?
        get() = if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) null
        else app.getSystemService(RoleManager::class.java)?.takeIf { it.isRoleAvailable(RoleManager.ROLE_BROWSER) }

    /** 请用户把 FluxDown 设为默认浏览器；回到应用后返回现在的状态。 */
    suspend fun requestDefault(): Map<String, Any> {
        val roles = roles
        if (roles != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val asked = SystemClock.elapsedRealtime()
            context.ui.launch(ActivityResultContracts.StartActivityForResult(), roles.createRequestRoleIntent(RoleManager.ROLE_BROWSER))
            // 用户拒绝过两次之后系统不再显示询问，立即返回；改去系统设置里选。
            if (isDefault || SystemClock.elapsedRealtime() - asked > UNSEEN_MS) return status()
        }
        try {
            context.ui.launch(
                ActivityResultContracts.StartActivityForResult(), Intent(Settings.ACTION_MANAGE_DEFAULT_APPS_SETTINGS),
            )
        } catch (e: ActivityNotFoundException) {
            throw app.failure(Code.UNSUPPORTED, "no default apps settings page", R.string.mobileNoSettingsApp, cause = e)
        }
        return status()
    }

    private val icon = ComponentName(app, LAUNCHER_ALIAS)

    /** 清单里默认停用。 */
    private val hasIcon: Boolean
        get() = packages.getComponentEnabledSetting(icon) == PackageManager.COMPONENT_ENABLED_STATE_ENABLED

    fun setIcon(on: Boolean): Map<String, Any> {
        val state = if (on) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DEFAULT
        packages.setComponentEnabledSetting(icon, state, PackageManager.DONT_KILL_APP)
        return status()
    }

    companion object {
        /** 清单里两个别名的全名：桌面图标与打开网页链接。发布后不能改，桌面与系统按名字记住它们。 */
        private const val LAUNCHER_ALIAS = "com.fluxdown.app.BrowserLauncher"
        private const val LINK_ALIAS = "com.fluxdown.app.BrowserLinks"
        private const val UNSEEN_MS = 400L

        fun isEntry(source: Intent): Boolean = source.component?.className.let { it == LAUNCHER_ALIAS || it == LINK_ALIAS }

        /** 不是 FluxDown 的浏览器；本应用是默认浏览器时，「用系统浏览器打开」要交给它们。 */
        fun openElsewhere(context: Context, page: Intent): Intent? {
            val manager = context.packageManager
            val chosen = manager.resolveActivity(page, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo
            if (chosen?.packageName != context.packageName) return page
            val all = manager.queryIntentActivities(Intent(page).addCategory(Intent.CATEGORY_BROWSABLE), PackageManager.MATCH_ALL)
            val (own, others) = all.map { it.activityInfo }.partition { it.packageName == context.packageName }
            val names = others.map { it.packageName }.distinct()
            return when (names.size) {
                0 -> null
                1 -> Intent(page).setPackage(names.single())
                else -> Intent.createChooser(page, null).putExtra(
                    Intent.EXTRA_EXCLUDE_COMPONENTS, own.map { ComponentName(it.packageName, it.name) }.toTypedArray(),
                )
            }
        }
    }
}
