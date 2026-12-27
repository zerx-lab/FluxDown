package com.fluxdown.app.i18n

import android.app.Application
import android.app.LocaleManager
import android.content.Context
import android.content.SharedPreferences
import android.content.res.Configuration
import android.content.res.Resources
import android.os.Build
import android.os.LocaleList
import androidx.annotation.RequiresApi
import androidx.core.content.edit
import com.fluxdown.core.i18n.LocaleTags
import java.util.Locale

/**
 * 应用内语言。偏好 [PREF] 是界面与原生文案共用的选择，null 表示跟随系统；Android 13 起与系统设置里的
 * 「应用语言」双向一致，更低版本只有偏好。
 */
object AppLocale {
    const val PREF = "mobile.locale"

    private const val STATE_FILE = "fluxdown_service"
    private const val KEY_SYNCED = "locale_synced"

    /** 用户选定的语言，`assets/i18n` 的标签；null = 跟随系统。 */
    @Volatile
    var selected: String? = null
        private set

    /** 系统的首选语言，不受应用内选择影响。 */
    @Volatile
    private var systemLocales: LocaleList = LocaleList.getEmptyLocaleList()

    @Volatile
    private var localized: Pair<LocaleList, Resources>? = null

    /**
     * 进程启动时、读取偏好之前调用。旧版只有系统设置这一处，因此沿用系统里已有的选择；
     * 设备升级到 Android 13 后首次启动时反过来，把应用内已有的选择写给系统。
     */
    fun restore(app: Application, prefs: SharedPreferences) {
        systemLocales = readSystemLocales(app)
        val stored = prefs.getString(PREF, null)
        selected = stored
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val state = app.getSharedPreferences(STATE_FILE, Context.MODE_PRIVATE)
        val chosen = chosenInSystem(app)
        if (stored != null && chosen == null && !state.getBoolean(KEY_SYNCED, false)) {
            writeToSystem(app, stored)
        } else if (chosen != stored) {
            prefs.edit { if (chosen == null) remove(PREF) else putString(PREF, chosen) }
            selected = chosen
        }
        if (!state.getBoolean(KEY_SYNCED, false)) state.edit { putBoolean(KEY_SYNCED, true) }
    }

    /** 偏好里的选择变化后调用：原生文案立即更换，Android 13 起同时写给系统。 */
    fun apply(context: Context, tag: String?) {
        selected = tag
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && chosenInSystem(context) != tag) writeToSystem(context, tag)
    }

    /** 系统语言，或系统设置里的「应用语言」可能变了。@return 现在应当生效的选择，由调用方写回偏好。 */
    fun refresh(context: Context): String? {
        systemLocales = readSystemLocales(context)
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) chosenInSystem(context) else selected
    }

    fun systemTags(): List<String> = systemLocales.let { list -> List(list.size()) { list[it].toLanguageTag() } }

    /** NSH 视图与系统组件用的 [Locale]；null = 跟随系统。 */
    fun locale(tag: String?): Locale? = tag?.let { Locale.forLanguageTag(LocaleTags.toSystem(it)) }

    /**
     * 按当前选择取文案的资源，任意线程可用。不直接用 Context 自己的配置：Android 12 及以下它是系统语言，
     * Android 13 起刚切换时系统还没有把新配置送到。
     */
    fun resources(context: Context): Resources {
        val locales = locale(selected)?.let { LocaleList(it) } ?: systemLocales
        localized?.let { (key, resources) -> if (key == locales) return resources }
        val override = Configuration().apply { setLocales(locales) }
        val resources = context.applicationContext.createConfigurationContext(override).resources
        localized = locales to resources
        return resources
    }

    private fun readSystemLocales(context: Context): LocaleList =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.getSystemService(LocaleManager::class.java).systemLocales
        } else {
            Resources.getSystem().configuration.locales
        }

    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    private fun chosenInSystem(context: Context): String? =
        LocaleTags.fromSystem(context.getSystemService(LocaleManager::class.java).applicationLocales[0]?.toLanguageTag())

    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    private fun writeToSystem(context: Context, tag: String?) {
        context.getSystemService(LocaleManager::class.java).applicationLocales =
            locale(tag)?.let { LocaleList(it) } ?: LocaleList.getEmptyLocaleList()
    }
}
