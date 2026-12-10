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
            confirmations.offer(current, confirmation, appendable = true)?.let { current = it }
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
        assertNull(queue.offer(first, incoming, appendable = true))
        queue.beginClosing()
        val next = queue.afterClosing()
        assertEquals(first.request.url, next?.request?.url)
        assertEquals("sid=first", next?.request?.cookies)
    }

    @Test fun confirmationFromAnotherHostOrWithoutATargetChoiceCannotMerge() {
        val queue = ExternalConfirmationQueue()
        val first = ExternalConfirmation(ExternalDownload("https://x.test/archive.zip"), "first")
        val next = ExternalConfirmation(ExternalDownload("https://x.test/another.zip"), "second")
        assertSame(first, queue.offer(null, first, appendable = true))
        assertNull(queue.offer(first, next, appendable = true))
        queue.beginClosing()
        assertEquals("second", queue.afterClosing()?.route()?.sourceHostId)

        val needsChoice = next.copy(sourceHostId = first.sourceHostId, requiresTargetChoice = true)
        assertNull(queue.offer(first, needsChoice, appendable = true))
        queue.beginClosing()
        assertEquals(true, queue.afterClosing()?.route()?.requiresTargetChoice)
    }

    @Test fun ruleConfirmationsQueueSeparateTransportsFailuresAndRequestContextInArrivalOrder() {
        val queue = ExternalConfirmationQueue()
        val target = "link:desktop"
        val first = ExternalConfirmation(
            ExternalDownload("https://x.test/first.zip", routingTargetId = target), "source", targetId = target,
        )
        val sameRoute = first.copy(request = first.request.copy(url = "https://x.test/next.zip"))
        assertSame(sameRoute, queue.offer(first, sameRoute, appendable = true))

        val separate = listOf(
            sameRoute.copy(request = sameRoute.request.copy(routingTargetId = "cloud:desktop"), targetId = "cloud:desktop"),
            sameRoute.copy(retry = true),
            sameRoute.copy(targetId = null),
            sameRoute.copy(request = sameRoute.request.copy(cookies = "sid=private")),
            sameRoute.copy(request = sameRoute.request.copy(hasUnusableRoutingContext = true)),
            sameRoute.copy(request = sameRoute.request.copy(routingTargetId = null), targetId = null),
        )
        for (incoming in separate) {
            // Drain between pairs so each incompatibility is tested without the FIFO guard.
            assertNull(queue.offer(first, incoming, appendable = true))
            assertNull(queue.offer(first, sameRoute, appendable = true))
            queue.beginClosing()
            assertSame(incoming, queue.afterClosing())
            queue.beginClosing()
            assertSame(sameRoute, queue.afterClosing())
        }
    }

    @Test fun capturesWithTheSameSyntheticBrowserUserAgentCanShareAForm() {
        val queue = ExternalConfirmationQueue()
        val first = ExternalConfirmation(ExternalDownload(
            "https://x.test/first.zip",
            headers = mapOf("User-Agent" to "Browser A"),
            browserUserAgentFallback = true,
        ), "source")
        val next = first.copy(request = first.request.copy(url = "https://x.test/next.zip"))
        assertSame(next, queue.offer(first, next, appendable = true))

        val otherUa = next.copy(request = next.request.copy(headers = mapOf("User-Agent" to "Browser B")))
        assertNull(queue.offer(first, otherUa, appendable = true))
        queue.beginClosing()
        assertSame(otherUa, queue.afterClosing())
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
