package com.fluxdown.app

import com.fluxdown.app.feature.newtask.DispatchSummary
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ExternalCaptureWorkTest {
    @Test fun recreationAfterCancellationDoesNotReplayTheInFlightCaptureOrLoseLaterIntents() = runBlocking {
        val queue = ExternalCaptureQueue<String>()
        val inFlight = ExternalCapture("https://example.test/file.zip", "firstHost")
        val duplicate = ExternalCapture(inFlight.payload, "secondHost")
        val following = ExternalCapture("https://example.test/other.zip", "secondHost")
        queue.add(inFlight)
        queue.add(duplicate)
        queue.add(following)

        val oldActivity = launch(start = CoroutineStart.UNDISPATCHED) {
            queue.dispatchSilently(inFlight, send = { awaitCancellation() }, onNotDelivered = { error("no reply arrived") })
        }
        oldActivity.cancelAndJoin()

        assertTrue(queue.removeInterruptedWrites())
        assertEquals(listOf(duplicate, following), queue.pending)
        assertEquals(CaptureStage.Queued, duplicate.stage)
        assertEquals("secondHost", duplicate.sourceHostId)
        assertFalse(queue.removeInterruptedWrites())
    }

    @Test fun recreationKeepsDefiniteFailureAsConfirmationButNeverReplaysSuccessOrUncertainty() = runBlocking {
        val queue = ExternalCaptureQueue<String>()
        val delivered = ExternalCapture("https://example.test/delivered.zip", "source")
        val uncertain = ExternalCapture("https://example.test/uncertain.zip", "source")
        val rejected = ExternalCapture("https://example.test/rejected.zip", "source")
        for (capture in listOf(delivered, uncertain, rejected)) queue.add(capture)
        val confirmation = CaptureStage.Confirm("link:peer", "link:peer", null, false)

        assertFalse(queue.dispatchSilently(delivered, { DispatchSummary(1, 0, null, emptyList()) }) { error("delivered") })
        assertTrue(queue.dispatchSilently(uncertain, { DispatchSummary(0, 0, null, emptyList(), uncertain = 1) }) { error("uncertain") })
        val error = HostException(HostErrorCode.Unavailable, reason = "dispatchNotDelivered")
        assertFalse(queue.dispatchSilently(rejected, { DispatchSummary(0, 1, error, listOf(UrlEntry(rejected.payload))) }) { confirmation })
        assertFalse(queue.removeInterruptedWrites())
        assertEquals(listOf(rejected), queue.pending)
        assertEquals(confirmation.copy(retry = true), rejected.stage)
    }
}
