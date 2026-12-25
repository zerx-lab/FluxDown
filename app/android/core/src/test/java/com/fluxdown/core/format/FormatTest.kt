package com.fluxdown.core.format

import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Test

/** 速度文字与界面 `fmt.speed` 的约定一致。 */
class FormatTest {
    @After fun restoreDefaults() {
        Format.speedUnit = SpeedUnit.Bytes
    }

    @Test fun bitRatesUseDecimalSteps() {
        Format.speedUnit = SpeedUnit.Bits
        assertEquals("8 Mbps", Format.speed(1_000_000).toString())
        assertEquals("1 Kbps", Format.speed(125).toString())
        assertEquals("992 bps", Format.speed(124).toString())
        assertEquals("12.3 Mbps", Format.speed(1_540_000).toString())
        assertEquals("2 Gbps", Format.speed(250_000_000).toString())
        // 最大单位是 Gbps，再快也不换单位。
        assertEquals("1600 Gbps", Format.speed(200_000_000_000).toString())
        assertEquals("0 bps", Format.speed(0).toString())
    }

    @Test fun byteRatesKeepTheOldFormat() {
        assertEquals("977 KB/s", Format.speed(1_000_000).toString())
        assertEquals("1.50 MB/s", Format.speed(1_572_864).toString())
        assertEquals("0 B/s", Format.speed(0).toString())
    }
}
