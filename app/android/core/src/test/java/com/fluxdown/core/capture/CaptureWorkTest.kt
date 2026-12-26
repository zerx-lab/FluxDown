package com.fluxdown.core.capture

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withTimeoutOrNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

/** 一次唤起出错或来源没有响应时，不拖住后面的唤起。 */
@OptIn(ExperimentalCoroutinesApi::class)
class CaptureWorkTest {
    @Test fun anyFailureIsReturnedSoTheLoopGoesOn() = runTest {
        val full = OutOfMemoryError()
        assertSame(full, attempt { throw full })
        // 等待的对象被别处取消，不等于自己被取消。
        val closed = CompletableDeferred<Unit>().apply { cancel() }
        assertTrue(attempt { closed.await() } is CancellationException)
        assertNull(attempt { })
    }

    @Test fun ownCancellationStillStops() = runTest {
        var wentOn = false
        val job = launch {
            attempt { delay(1_000) }
            wentOn = true
        }
        runCurrent()
        job.cancel()
        job.join()
        assertFalse(wentOn)
    }

    @Test fun timeLimitStartsWhenAReadStarts() = runTest {
        var running = 0
        var most = 0
        val done = ArrayList<Int>()
        inSlots(count = 12, slots = 4, mayStart = { true }) { index ->
            running++
            most = maxOf(most, running)
            val read = withTimeoutOrNull(15_000) {
                delay(10_000)
                index
            }
            running--
            read?.let(done::add) != null
        }
        assertEquals(4, most)
        assertEquals((0 until 12).toList(), done.sorted())
    }

    @Test fun aSourceThatNeverAnswersCostsOneTimeout() = runTest {
        val started = ArrayList<Int>()
        inSlots(count = 60, slots = 4, mayStart = { true }) { index ->
            started += index
            withTimeoutOrNull(15_000) { delay(Long.MAX_VALUE) } != null
        }
        assertEquals(listOf(0, 1, 2, 3), started)
        assertEquals(15_000, currentTime)
    }

    @Test fun oneStuckReadLeavesTheOthersGoing() = runTest {
        val done = ArrayList<Int>()
        inSlots(count = 20, slots = 4, mayStart = { true }) { index ->
            withTimeoutOrNull(15_000) {
                delay(if (index == 1) Long.MAX_VALUE else 100)
                done += index
            } != null
        }
        assertEquals((0 until 20).filter { it != 1 }, done.sorted())
    }

    @Test fun nothingNewStartsAfterTheDeadline() = runTest {
        val started = ArrayList<Int>()
        inSlots(count = 10, slots = 2, mayStart = { currentTime < 2_000 }) { index ->
            started += index
            delay(1_000)
            true
        }
        assertEquals(listOf(0, 1, 2, 3), started)
    }
}
