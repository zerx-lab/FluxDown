package com.fluxdown.core.diag

import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 共享日志的发布时机：目录写不了时不自己反复重试。 */
class LogPublisherTest {
    private var now = 0L
    private val timers = ArrayList<Pair<Long, () -> Unit>>()
    private val attempts = ArrayList<Long>()
    private var writable = true
    private var recoveries = 0

    private val publisher = LogPublisher(
        clock = { now },
        later = { delay, action -> timers += (now + delay) to action },
        onFailure = {},
        onRecovered = { recoveries++ },
        publish = {
            attempts += now
            if (!writable) throw IOException("folder is gone")
        },
    )

    /** 时间走到 [until]，依次执行到点的定时。 */
    private fun advanceTo(until: Long) {
        while (true) {
            val next = timers.filter { it.first <= until }.minByOrNull { it.first } ?: break
            timers -= next
            now = next.first
            next.second()
        }
        now = until
    }

    @Test fun changesAreBatchedAndNothingRunsWithoutThem() {
        publisher.publishPending()
        advanceTo(1_000)
        publisher.changed()
        advanceTo(15_000)
        publisher.changed()
        advanceTo(3_600_000)
        assertEquals(listOf(0L, 21_000L), attempts)
        publisher.publishPending()
        assertEquals(2, attempts.size)
    }

    @Test fun idleAfterAFailureNeverRetries() {
        writable = false
        publisher.publishPending()
        assertTrue(publisher.failed)
        assertTrue(timers.isEmpty())
        advanceTo(3_600_000)
        assertEquals(listOf(0L), attempts)
        // 退到后台时再试一次，仍然失败就又停下。
        publisher.publishPending()
        advanceTo(7_200_000)
        assertEquals(listOf(0L, 3_600_000L), attempts)
    }

    @Test fun newLogsAfterAFailureRetryNoSoonerThanTheMinimumInterval() {
        writable = false
        publisher.publishPending()
        for (at in 1_000L..50_000L step 7_000) {
            advanceTo(at)
            publisher.changed()
            publisher.publishPending()
        }
        advanceTo(59_999)
        assertEquals(listOf(0L), attempts)
        advanceTo(3_600_000)
        assertEquals(listOf(0L, 60_000L), attempts)

        // 间隔早已过去：照常合批，成功后不再算失败。
        writable = true
        publisher.changed()
        advanceTo(3_700_000)
        assertEquals(3_620_000L, attempts.last())
        assertFalse(publisher.failed)
        assertEquals(1, recoveries)
    }

    @Test fun authorizingAgainPublishesAtOnce() {
        writable = false
        publisher.publishPending()
        advanceTo(5_000)
        writable = true
        publisher.restart()
        assertEquals(listOf(0L, 5_000L), attempts)
        assertFalse(publisher.failed)
        // 之后的新日志不再受上次失败的间隔限制。
        publisher.changed()
        advanceTo(60_000)
        assertEquals(25_000L, attempts.last())
    }

    @Test fun aCrashIgnoresTheMinimumInterval() {
        writable = false
        publisher.publishPending()
        advanceTo(1_000)
        publisher.publishNow()
        assertEquals(listOf(0L, 1_000L), attempts)
    }
}
