package com.fluxdown.core.diag

/**
 * 判断发热与耗电原因所需的记录：系统温度状态、前后台、组播锁与局域网发现，结束时带上持续时长。
 * 只在状态变化时写一行，重复的报告不写。非线程安全，由调用方在同一线程使用。
 *
 * @param clock 单调时钟，毫秒；休眠期间也要前进，否则时长偏短。
 */
class PowerTrace(private val clock: () -> Long, private val write: (String) -> Unit) {
    private var visible = false
    private var visibleChangedAt = clock()
    private var multicastSince: Long? = null
    private var discoverySince: Long? = null
    private var thermalStatus = 0

    fun visible(shown: Boolean) {
        if (shown == visible) return
        val seconds = secondsSince(visibleChangedAt)
        write(if (shown) "app visible after ${seconds}s in background" else "app in background after ${seconds}s visible")
        visible = shown
        visibleChangedAt = clock()
    }

    fun multicastLock(held: Boolean) {
        multicastSince = span(multicastSince, held, "lan: multicast lock acquired", "lan: multicast lock released")
    }

    fun discovery(running: Boolean) {
        discoverySince = span(discoverySince, running, "lan: discovery started", "lan: discovery stopped")
    }

    /** [status] 是 `PowerManager.THERMAL_STATUS_*`；进程启动时视为正常。 */
    fun thermal(status: Int) {
        if (status == thermalStatus) return
        write("thermal status: ${thermalName(thermalStatus)} -> ${thermalName(status)}")
        thermalStatus = status
    }

    private fun span(since: Long?, active: Boolean, started: String, stopped: String): Long? = when {
        active && since == null -> {
            write(started)
            clock()
        }
        !active && since != null -> {
            write("$stopped after ${secondsSince(since)}s")
            null
        }
        else -> since
    }

    private fun secondsSince(start: Long): Long = (clock() - start) / 1000

    private fun thermalName(status: Int): String = THERMAL_NAMES.getOrNull(status) ?: "unknown($status)"

    private companion object {
        /** 下标即系统常量的值。 */
        val THERMAL_NAMES = listOf("none", "light", "moderate", "severe", "critical", "emergency", "shutdown")
    }
}
