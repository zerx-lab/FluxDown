package com.fluxdown.core.prefs

import com.fluxdown.core.bridge.BridgeException

/**
 * 本设备偏好的键与取值规则。沿用旧版的两处落盘：`mobile.*` 在 SharedPreferences，其余在 DataStore。
 * 界面与外壳看到的值只有 Boolean、String、Long 与 Double。
 */
object PrefValues {
    /** 旧版以有符号 32 位整数保存的 ARGB 颜色；界面与协议用无符号数。 */
    private const val CUSTOM_COLOR = "appearance.custom_color"
    private const val DEVICE_PREFIX = "mobile."
    private const val ROSTER_PREFIX = "hosts."

    /** 存在 SharedPreferences 里。 */
    fun isDevice(key: String): Boolean = key.startsWith(DEVICE_PREFIX)

    /** 与偏好同在一个 DataStore 的主机名册：不是偏好，不给出也不接受。 */
    fun isRoster(key: String): Boolean = key.startsWith(ROSTER_PREFIX)

    /** 要写入的值；null 表示删除。键或类型不对以 `invalidArgument` 失败。 */
    fun normalize(key: String, value: Any?): Any? {
        if (key.isBlank() || isRoster(key)) throw BridgeException.invalid("not a preference: $key")
        val plain = when (value) {
            null, is Boolean, is String -> value
            is Double, is Float -> (value as Number).toDouble().let { if (it.isWhole()) it.toLong() else it }
            is Number -> value.toLong()
            else -> throw BridgeException.invalid("unsupported preference value: $key")
        }
        val integerOnly = isDevice(key) || key == CUSTOM_COLOR
        if (plain is Double && (integerOnly || !plain.isFinite())) throw BridgeException.invalid("unsupported number: $key")
        return plain
    }

    /** [normalize] 之后的值 → 落盘的值。 */
    fun toStored(key: String, value: Any): Any = if (key == CUSTOM_COLOR && value is Long) value.toInt() else value

    /** 落盘的值 → 界面看到的值；不属于偏好的类型为 null。 */
    fun fromStored(key: String, value: Any?): Any? = when (value) {
        is Boolean, is String, is Long, is Double -> value
        is Int -> if (key == CUSTOM_COLOR) value.toLong() and 0xFFFFFFFFL else value.toLong()
        is Float -> value.toDouble()
        else -> null
    }

    private fun Double.isWhole(): Boolean = this == Math.rint(this) && Math.abs(this) < MAX_SAFE_INTEGER

    private const val MAX_SAFE_INTEGER = 9_007_199_254_740_992.0
}
