package com.fluxdown.core.diag

import org.junit.Assert.assertEquals
import org.junit.Test

/** 发热诊断：每次变化一行并带时长，没有变化就不写。 */
class PowerTraceTest {
    private var now = 5_000L
    private val lines = ArrayList<String>()
    private val trace = PowerTrace({ now }, lines::add)

    @Test fun eachPeriodIsWrittenWithItsDuration() {
        now += 2_000
        trace.visible(true)
        trace.discovery(true)
        trace.multicastLock(true)
        now += 61_000
        trace.multicastLock(false)
        now += 1_000
        trace.discovery(false)
        trace.visible(false)
        now += 1_800_000
        trace.visible(true)
        assertEquals(
            listOf(
                "app visible after 2s in background",
                "lan: discovery started",
                "lan: multicast lock acquired",
                "lan: multicast lock released after 61s",
                "lan: discovery stopped after 62s",
                "app in background after 62s visible",
                "app visible after 1800s in background",
            ),
            lines,
        )
    }

    @Test fun repeatedReportsWriteNothing() {
        trace.visible(false)
        trace.multicastLock(false)
        trace.discovery(false)
        trace.thermal(0)
        assertEquals(emptyList<String>(), lines)
        trace.discovery(true)
        now += 3_000
        // 又一个界面开始查找，时长仍从第一次算起。
        trace.discovery(true)
        trace.discovery(false)
        assertEquals(listOf("lan: discovery started", "lan: discovery stopped after 3s"), lines)
    }

    @Test fun thermalChangesNameBothStates() {
        for (status in listOf(1, 1, 3, 0, 9)) trace.thermal(status)
        assertEquals(
            listOf(
                "thermal status: none -> light",
                "thermal status: light -> severe",
                "thermal status: severe -> none",
                "thermal status: none -> unknown(9)",
            ),
            lines,
        )
    }
}
