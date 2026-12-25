package com.fluxdown.core.store

import com.fluxdown.core.host.HlsFragmentProgress
import com.fluxdown.core.host.TaskStatus
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** 进度通知的聚合规则：未知大小不拖垮进度、剩余时间需全部已知、越界夹紧。 */
class TransferSummaryTest {
    private fun transfer(id: String, down: Long, total: Long, speed: Long) =
        Transfer(id, "$id.bin", down, total, speed, TaskStatus.Downloading)

    @Test fun aggregatesKnownSizesAndSpeed() {
        val s = TransferSummary.of(listOf(transfer("a", 25, 100, 5), transfer("b", 75, 100, 5)))
        assertEquals(2, s.count)
        assertEquals(0.5f, s.fraction!!, 1e-6f)
        assertEquals(10L, s.speedBps)
        // 剩余 100 B / 10 B/s
        assertEquals(10L, s.etaSeconds)
    }

    @Test fun unknownSizeKeepsProgressOfKnownButDropsEta() {
        val s = TransferSummary.of(listOf(transfer("a", 50, 100, 10), transfer("hls", 4_000, 0, 30)))
        assertEquals(0.5f, s.fraction!!, 1e-6f)
        assertEquals(40L, s.speedBps)
        assertNull(s.etaSeconds)
    }

    @Test fun allUnknownIsIndeterminate() {
        val s = TransferSummary.of(listOf(transfer("a", 10, 0, 1), transfer("b", 20, 0, 1)))
        assertNull(s.fraction)
        assertNull(s.etaSeconds)
        assertNull(TransferSummary.of(emptyList()).fraction)
    }

    @Test fun overshootIsClamped() {
        // 收尾时已下载可能短暂超过总大小：单项与聚合都不得超过 100%
        val t = transfer("a", 130, 100, 0)
        assertEquals(1f, t.fraction!!, 0f)
        val s = TransferSummary.of(listOf(t, transfer("b", 0, 100, 0)))
        assertEquals(0.5f, s.fraction!!, 1e-6f)
    }

    @Test fun aggregatesFragmentCountsButDoesNotMixThemWithBytes() {
        val a = transfer("a", 8, 80, 8).copy(hlsFragments = HlsFragmentProgress(50, 100))
        val b = transfer("b", 2, 40, 2).copy(hlsFragments = HlsFragmentProgress(10, 20))
        val c = transfer("c", 1, 0, 1).copy(hlsFragments = HlsFragmentProgress(0, 80))
        val fragmentSummary = TransferSummary.of(listOf(a, b, c))
        assertEquals(0.3f, fragmentSummary.fraction!!, 1e-6f)
        assertNull(fragmentSummary.etaSeconds)

        val mixed = TransferSummary.of(listOf(a, b.copy(hlsFragments = null)))
        assertNull(mixed.fraction)
        assertNull(mixed.etaSeconds)
        assertEquals(10L, mixed.speedBps)
    }
}
