package com.fluxdown.app.data

import android.app.Application
import android.content.Context
import android.content.SharedPreferences
import androidx.datastore.core.DataStore
import androidx.datastore.core.handlers.ReplaceFileCorruptionHandler
import androidx.datastore.preferences.core.MutablePreferences
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.doublePreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.emptyPreferences
import androidx.datastore.preferences.core.intPreferencesKey
import androidx.datastore.preferences.core.longPreferencesKey
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.DevicePrefs
import com.fluxdown.app.i18n.AppLocale
import com.fluxdown.core.prefs.PrefValues
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.IOException

/** 旧版沿用至今的文件 `datastore/fluxdown.preferences_pb`：主机名册，以及 `mobile.*` 以外的偏好。 */
internal val Context.appDataStore: DataStore<Preferences> by preferencesDataStore(
    name = "fluxdown",
    corruptionHandler = ReplaceFileCorruptionHandler { error ->
        AppDiagnostics.failure("preferences file is corrupted, starting empty", error)
        emptyPreferences()
    },
)

/**
 * 进程启动时读一次，主线程同步等待：主机与外观决定首屏，文件只有几 KB。
 * 读不出来时先按空处理；之后的写入以文件里的实际内容为准，不会覆盖它。
 */
internal fun DataStore<Preferences>.readAtStart(): Preferences = runBlocking {
    try {
        data.first()
    } catch (e: IOException) {
        AppDiagnostics.failure("cannot read preferences", e)
        emptyPreferences()
    }
}

/** 本设备偏好。`mobile.*` 在 SharedPreferences [FILE]，其余在 [appDataStore]。 */
internal class StoredPrefs(
    private val app: Application,
    private val device: SharedPreferences,
    private val store: DataStore<Preferences>,
    initial: Preferences,
) : DevicePrefs {
    private val writing = Mutex()
    private val current = MutableStateFlow(
        buildMap<String, Any> {
            for ((key, value) in device.all) {
                if (PrefValues.isDevice(key)) PrefValues.fromStored(key, value)?.let { put(key, it) }
            }
            for ((key, value) in initial.asMap()) {
                if (!PrefValues.isRoster(key.name)) PrefValues.fromStored(key.name, value)?.let { put(key.name, it) }
            }
        },
    )

    override val values: StateFlow<Map<String, Any>> = current.asStateFlow()

    override suspend fun set(changes: Map<String, Any?>) {
        val normalized = changes.map { (key, value) -> key to PrefValues.normalize(key, value) }
        val (deviceChanges, storeChanges) = normalized.partition { (key, _) -> PrefValues.isDevice(key) }
        // 界面常在关闭前一刻写入（草稿），已经收到的改动不随它取消。
        withContext(NonCancellable) {
            writing.withLock {
                if (deviceChanges.isNotEmpty()) {
                    writeDevice(deviceChanges)
                    publish(deviceChanges)
                }
                if (storeChanges.isNotEmpty()) {
                    store.edit { prefs ->
                        for ((key, value) in storeChanges) prefs.put(key, value?.let { PrefValues.toStored(key, it) })
                    }
                    publish(storeChanges)
                }
            }
        }
    }

    private suspend fun writeDevice(changes: List<Pair<String, Any?>>) = withContext(Dispatchers.IO) {
        val editor = device.edit()
        for ((key, value) in changes) {
            when (value) {
                null -> editor.remove(key)
                is Boolean -> editor.putBoolean(key, value)
                is String -> editor.putString(key, value)
                is Long -> editor.putLong(key, value)
                else -> error("unexpected preference type: ${value.javaClass.simpleName}")
            }
        }
        if (!editor.commit()) throw IOException("cannot save device preferences")
    }

    private fun publish(changes: List<Pair<String, Any?>>) {
        val next = HashMap(current.value)
        for ((key, value) in changes) if (value == null) next.remove(key) else next[key] = value
        // 先换原生文案的语言，再通知订阅者：通知渠道会立即按新语言重建。
        changes.firstOrNull { (key, _) -> key == AppLocale.PREF }?.let { (_, tag) -> AppLocale.apply(app, tag as? String) }
        current.value = next
    }

    /** 键只按名字区分，换了类型也会覆盖旧值。 */
    private fun MutablePreferences.put(key: String, value: Any?) {
        when (value) {
            null -> this -= stringPreferencesKey(key)
            is Boolean -> this[booleanPreferencesKey(key)] = value
            is String -> this[stringPreferencesKey(key)] = value
            is Int -> this[intPreferencesKey(key)] = value
            is Long -> this[longPreferencesKey(key)] = value
            is Double -> this[doublePreferencesKey(key)] = value
            else -> error("unexpected preference type: ${value.javaClass.simpleName}")
        }
    }

    companion object {
        const val FILE = "fluxdown_device"
    }
}
