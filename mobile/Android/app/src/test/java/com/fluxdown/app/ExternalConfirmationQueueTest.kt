package com.fluxdown.app

import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ExternalConfirmationQueueTest {
    @Test fun differentDirectoriesAreConfirmedInOrderAndTorrentCannotCloseTheExitingSheet() {
        val confirmations = ExternalConfirmationQueue()
        var current: ExternalConfirmation? = null
        var windowCloses = 0
        val torrents = ExternalTorrentQueue<Any>(
            closeNow = { windowCloses++ },
            closeAfterToast = {},
            cancelClose = {},
            hasOtherSheet = { confirmations.hasOtherSheet(current != null) },
        )
        fun request(dir: String, unwritableDir: String? = null) =
            ExternalConfirmation(ExternalDownload("https://x.test/archive.zip", saveDir = dir), unwritableDir)
        fun arrive(confirmation: ExternalConfirmation) {
            confirmations.offer(current?.request, confirmation)?.let { current = it }
        }
        fun closeSheet() {
            confirmations.beginClosing()
            current = null
        }
        fun finishExit() {
            current = confirmations.afterClosing()
            if (current == null) torrents.closeIfIdle()
        }

        arrive(request("/first"))
        arrive(request("/second", unwritableDir = "/second"))
        assertEquals("/first", current?.request?.saveDir)
        closeSheet()
        arrive(request("/third"))
        torrents.closeIfIdle()
        assertNull(current)
        assertEquals(0, windowCloses)

        finishExit()
        assertEquals("/second", current?.request?.saveDir)
        assertEquals("/second", current?.unwritableDir)
        closeSheet()
        finishExit()
        assertEquals("/third", current?.request?.saveDir)
        assertNull(current?.unwritableDir)
        closeSheet()
        torrents.closeIfIdle()
        assertEquals(0, windowCloses)

        finishExit()
        assertNull(current)
        assertEquals(1, windowCloses)
    }

    @Test fun lossyCaptureOfTheSameUrlKeepsItsOwnConfirmation() {
        val queue = ExternalConfirmationQueue()
        val first = ExternalDownload("https://x.test/archive.zip")
        val incoming = ExternalConfirmation(ExternalIntake.fromView(
            "fluxdown://download?url=https://x.test/archive.zip&cookies=sid%3Dfirst&cookies=sid%3Dsecond",
        )!!)
        assertNull(queue.offer(first, incoming))
        queue.beginClosing()
        val next = queue.afterClosing()
        assertEquals(first.url, next?.request?.url)
        assertEquals("sid=first", next?.request?.cookies)
    }
}
