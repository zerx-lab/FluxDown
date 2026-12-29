package com.fluxdown.core.capture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CaptureResultTest {
    @Test fun anUnansweredRequestKeepsItsTorrentsAndIsNotShownAgain() {
        val result = CaptureResult.of("uncertain")!!
        assertFalse(result.releasesTorrents)

        val queue = CaptureQueue()
        val opening = OpeningCapture()
        queue.offer(CaptureRequest("a", CaptureSource.Share, emptyList(), torrents = listOf(TorrentToken("t", "a.torrent", 1))))
        opening.offered("window", "a")
        queue.next()
        assertTrue(queue.finish("a"))
        assertNull(queue.next())
        assertTrue(queue.isEmpty)
        // 系统带着原来的 Intent 重建窗口时，按已处理过跳过。
        assertEquals("window", opening.finished("a"))
    }

    @Test fun onlyGivingUpReleasesTorrents() {
        assertEquals(listOf(CaptureResult.Dismissed), CaptureResult.entries.filter { it.releasesTorrents })
        assertNull(CaptureResult.of("sent"))
    }
}
