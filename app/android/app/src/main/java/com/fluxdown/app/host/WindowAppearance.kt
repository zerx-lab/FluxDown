package com.fluxdown.app.host

import android.content.Context
import android.content.res.Configuration
import android.content.res.Resources
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.os.Build
import android.view.WindowInsetsController
import android.view.inspector.WindowInspector
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import com.fluxdown.app.R

/**
 * 窗口底色、系统栏图标与启动画面，跟随应用内的明暗选择。底色与界面的页面底一致，
 * 首帧之前以及小窗、折叠变化时不露黑边。
 */
internal class WindowAppearance(private val activity: ComponentActivity, private val kind: HostSurface.Kind) {
    private var applied: Pair<String?, Boolean>? = null

    fun apply(mode: String?) {
        val dark = isDark(activity, mode)
        val previous = applied
        if (previous == mode to dark) return
        applied = mode to dark
        // 外部下载确认窗是透明的，下方露出来源应用：导航栏也不能有底色。
        if (kind != HostSurface.Kind.Main) {
            if (previous == null) WindowCompat.enableEdgeToEdge(activity.window)
            setIcons(dark)
            return
        }
        if (previous == null) scrimOnlyBehindButtons()
        if (previous?.second != dark) {
            // 系统在配置变化时用最初传入的样式再设一次，所以样式要读现在的值。
            val current = { _: Resources -> applied?.second == true }
            val lightBackground = activity.getColor(R.color.window_background_light)
            val darkBackground = activity.getColor(R.color.window_background_dark)
            activity.enableEdgeToEdge(
                statusBarStyle = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT, current),
                // Android 9 及以下的三键导航栏不能透明且保证图标对比度，用页面底色。
                navigationBarStyle = SystemBarStyle.auto(lightBackground, darkBackground, current),
            )
            activity.window.setBackgroundDrawable(ColorDrawable(if (dark) darkBackground else lightBackground))
            setIcons(dark)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && (previous == null || previous.first != mode)) {
            // 系统会记住，下次冷启动生效。跟随系统时清除，回到清单主题。
            activity.splashScreen.setSplashScreenTheme(
                when (mode) {
                    LIGHT -> R.style.Theme_FluxDown_Splash_Light
                    DARK -> R.style.Theme_FluxDown_Splash_Dark
                    else -> Resources.ID_NULL
                },
            )
        }
    }

    /**
     * `enableEdgeToEdge` 总让系统给导航栏垫底色，部分厂商在手势导航下也照垫，页面底部多出一条白边并盖住底部栏的投影。
     * 只有三键导航的按钮需要它。`enableEdgeToEdge` 每次重设都会再派发一次 insets，所以在这里改就够。
     */
    private fun scrimOnlyBehindButtons() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        val window = activity.window
        ViewCompat.setOnApplyWindowInsetsListener(window.decorView) { view, insets ->
            val buttons = insets.getInsets(WindowInsetsCompat.Type.tappableElement())
            val hasButtons = buttons.bottom > 0 || buttons.left > 0 || buttons.right > 0
            if (window.isNavigationBarContrastEnforced != hasButtons) window.isNavigationBarContrastEnforced = hasButtons
            ViewCompat.onApplyWindowInsets(view, insets)
        }
    }

    /**
     * 系统栏图标的颜色。NSH 载入时用系统控制器设过，此后系统忽略 `enableEdgeToEdge` 用的旧标志位，要用同一个控制器再设。
     * 面板是单独的窗口，打开期间系统栏跟它走，也一起改。
     */
    private fun setIcons(dark: Boolean) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            val bars = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
            bars.isAppearanceLightStatusBars = !dark
            bars.isAppearanceLightNavigationBars = !dark
            return
        }
        val appearance = if (dark) 0 else DARK_ICONS
        activity.window.insetsController?.setSystemBarsAppearance(appearance, DARK_ICONS)
        for (root in WindowInspector.getGlobalWindowViews()) {
            root.windowInsetsController?.setSystemBarsAppearance(appearance, DARK_ICONS)
        }
    }

    companion object {
        /** 应用现在是深色：应用内选了明暗就以它为准，否则看系统。 */
        private fun isDark(context: Context, mode: String?): Boolean = when (mode) {
            LIGHT -> false
            DARK -> true
            else -> {
                val night = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
                night == Configuration.UI_MODE_NIGHT_YES
            }
        }

        /** 系统对话框与其中控件的主题。不指定时只跟随系统，与应用内选的明暗不一致。 */
        fun dialogTheme(context: Context): Int =
            if (isDark(context, context.host.prefs.string(MODE))) {
                android.R.style.Theme_DeviceDefault_Dialog_Alert
            } else {
                android.R.style.Theme_DeviceDefault_Light_Dialog_Alert
            }

        /** 偏好键；取值与 TSX 的 `ColorScheme` 一致，没有存过即跟随系统。 */
        const val MODE = "appearance.theme_mode"
        private const val LIGHT = "light"
        private const val DARK = "dark"

        private const val DARK_ICONS = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
            WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
    }
}
