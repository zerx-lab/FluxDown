package com.fluxdown.app

import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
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
            ExternalConfirmation(ExternalDownload("https://x.test/archive.zip", saveDir = dir), "source", unwritableDir)
        fun arrive(confirmation: ExternalConfirmation) {
            confirmations.offer(current?.route(), confirmation)?.let { current = it }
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
        val first = ExternalConfirmation(ExternalDownload("https://x.test/archive.zip"), "source")
        val incoming = ExternalConfirmation(ExternalIntake.fromView(
            "fluxdown://download?url=https://x.test/archive.zip&cookies=sid%3Dfirst&cookies=sid%3Dsecond",
        )!!, "source")
        assertNull(queue.offer(first.route(), incoming))
        queue.beginClosing()
        val next = queue.afterClosing()
        assertEquals(first.request.url, next?.request?.url)
        assertEquals("sid=first", next?.request?.cookies)
    }

    @Test fun confirmationFromAnotherHostCannotMergeEvenWhenTheUrlMatches() {
        val queue = ExternalConfirmationQueue()
        val request = ExternalDownload("https://x.test/archive.zip")
        val first = ExternalConfirmation(request, "first")
        val next = ExternalConfirmation(request, "second")
        val current = queue.offer(null, first)?.route()
        assertEquals("first", current?.sourceHostId)
        assertNull(queue.offer(current, next))
        queue.beginClosing()
        assertEquals("second", queue.afterClosing()?.route()?.sourceHostId)

        assertNull(queue.offer(current, first.copy(requiresTargetChoice = true)))
        queue.beginClosing()
        assertEquals(true, queue.afterClosing()?.route()?.requiresTargetChoice)
    }

    @Test(timeout = 5_000) fun captureWaitsForTheInitialSourceSnapshot() = runBlocking {
        val source = HostRef.Local("Source")
        val host = MutableStateFlow<HostRef>(source)
        val state = MutableStateFlow(HostState())
        val outcome = async(start = CoroutineStart.UNDISPATCHED) { state.awaitCaptureSource(source.id, host) }
        assertFalse(outcome.isCompleted)

        val ready = HostState(connection = Connection.Live, config = mapOf("default_save_dir" to "/source"))
        state.value = ready
        assertSame(ready, outcome.await())
    }

    @Test(timeout = 5_000) fun captureDoesNotAcceptAReplacementHostSnapshot() = runBlocking {
        val source = HostRef.Local("Source")
        val host = MutableStateFlow<HostRef>(source)
        val state = MutableStateFlow(HostState())
        val outcome = async(start = CoroutineStart.UNDISPATCHED) { state.awaitCaptureSource(source.id, host) }

        host.value = HostRef.Remote("other", "Other", "https://other.test")
        state.value = HostState(connection = Connection.Live, config = mapOf("default_save_dir" to "/other"))
        assertNull(outcome.await())
        assertNull(state.awaitCaptureSource(source.id, host))
    }
}
