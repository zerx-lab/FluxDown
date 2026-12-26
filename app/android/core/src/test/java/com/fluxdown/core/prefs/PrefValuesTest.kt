package com.fluxdown.core.prefs

import com.fluxdown.core.bridge.BridgeException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

/** 覆盖安装后读得到旧版写下的值，新写入的值旧格式也放得下。 */
class PrefValuesTest {
    private val color = "appearance.custom_color"

    @Test
    fun legacySignedColorReadsAsUnsignedAndIsStoredTheSameWay() {
        val legacy = 0xFF2563EB.toInt()
        val shown = PrefValues.fromStored(color, legacy)
        assertEquals(0xFF2563EBL, shown)
        assertEquals(legacy, PrefValues.toStored(color, PrefValues.normalize(color, shown)!!))
        // 只有颜色按无符号解释。
        assertEquals(-1L, PrefValues.fromStored("mobile.any", -1))
    }

    @Test
    fun numbersFromTheInterfaceKeepWholeValuesWhole() {
        assertEquals(3L, PrefValues.normalize("appearance.scale", 3.0))
        assertEquals(1.25, PrefValues.normalize("appearance.scale", 1.25))
        assertNull(PrefValues.normalize("mobile.locale", null))
    }

    @Test
    fun valuesThatCannotBeStoredAreRefused() {
        fun refused(key: String, value: Any?) {
            val error = assertThrows(BridgeException::class.java) { PrefValues.normalize(key, value) }
            assertEquals(BridgeException.Code.INVALID_ARGUMENT, error.code)
        }
        // 界面不能经偏好接口改动主机名册。
        refused("hosts.remote", "[]")
        refused("mobile.notify", 0.5)
        refused(color, 0.5)
        refused("appearance.scale", Double.NaN)
        refused("ui.draft", mapOf("a" to 1))
        refused(" ", true)
    }
}
