package com.fluxdown.app

import com.fluxdown.app.feature.newtask.NewDownloadState
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.jsonObject
import com.fluxdown.core.protocol.preferences
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ExternalConfirmationQueueTest {
    @Test(timeout = 5_000)
    fun aSilentResultMustNotCloseTheWindowWhileTheNextIntentIsQueued() = runBlocking {
        val incoming = ExternalIntentQueue<String>()
        val silent = CompletableDeferred<Unit>()
        val handled = mutableListOf<String>()
        val closed = CompletableDeferred<List<String>>()
        val torrents = ExternalTorrentQueue<Any>(
            closeNow = { closed.complete(handled.toList()) },
            closeAfterToast = {},
            cancelClose = {},
            hasOtherSheet = { incoming.hasWork },
        )
        incoming.enqueue("silent")
        val worker = launch(start = CoroutineStart.UNDISPATCHED) {
            incoming.consume(onProcessed = torrents::closeIfIdle) {
                if (it == "silent") silent.await()
                handled.add(it)
            }
        }
        incoming.enqueue("queued")
        torrents.closeIfIdle()
        assertFalse(closed.isCompleted)
        silent.complete(Unit)
        val handledBeforeClose = closed.await()
        worker.cancelAndJoin()
        assertEquals(listOf("silent", "queued"), handledBeforeClose)
    }

    @Test(timeout = 5_000)
    fun initialPreferencesAreNotReadUntilTheOriginPublishesASnapshot() = runBlocking {
        val origin = Any()
        val selected = MutableStateFlow<Any?>(origin)
        val states = MutableStateFlow(HostState(connection = Connection.Stale))
        val silentEnabled = async(start = CoroutineStart.UNDISPATCHED) {
            val result = awaitExternalSnapshot(origin, selected, states) as ExternalSnapshot.Available
            result.state.preferences.bool(SilentCapture.SILENT_PREF, false)
        }
        assertFalse(silentEnabled.isCompleted)
        states.value = HostState(
            connection = Connection.Live,
            sections = mapOf(HostSection.agentPreferences to jsonObject(
                "revision" to 1, "values" to mapOf(SilentCapture.SILENT_PREF to true),
            ).toJson()),
        )
        assertEquals(true, silentEnabled.await())
    }

    @Test(timeout = 5_000)
    fun aReplacementSessionCannotSupplyTheOriginPreferences() = runBlocking {
        val origin = Any()
        val selected = MutableStateFlow<Any?>(origin)
        val states = MutableStateFlow(HostState())
        val waiting = async(start = CoroutineStart.UNDISPATCHED) { awaitExternalSnapshot(origin, selected, states) }
        selected.value = Any()
        states.value = HostState(connection = Connection.Live)
        assertEquals(ExternalSnapshot.HostChanged, waiting.await())
    }

    @Test fun sameTargetQueuedCapturesKeepNamesHintsAndRetryIndependentlyInTheDraft() {
        val queue = ExternalConfirmationQueue()
        val first = routed("first")
        val second = routed("second").let {
            it.copy(request = it.request.copy(url = "https://x.test/second.zip?next=magnet:?xt=urn:btih:abc"))
        }
        val otherTarget = routed("third", "cloud:other")
        val last = routed("last")
        listOf(first, second, otherTarget, last).forEach(queue::offer)
        assertEquals(3, queue.remainingGroups)

        val route = queue.afterClosing()!!.route
        assertEquals(listOf(first.request, second.request), route.externalRequests)
        val form = NewDownloadState.create(route.prefill, HostState(), route.externalRequests, route.targetId)
        assertTrue(form.remoteContextSupported())
        assertEquals(listOf(first.request.fileName, second.request.fileName), form.dispatchItems().map { it.fileName })
        assertEquals(route.externalRequests.map { it.url }, form.dispatchItems().map { it.entry.url })
        val localRequests = form.buildRequests(false, "", "")
        assertEquals(route.externalRequests.map { it.referrer }, localRequests.map { it.referrer })
        assertEquals(route.externalRequests.map { it.headers["User-Agent"] }, localRequests.map { it.userAgent })

        form.retain(form.entries.drop(1))
        assertTrue(form.hasInferredTarget)
        assertTrue(form.remoteContextSupported())
        assertEquals(second.request.fileName, form.dispatchItems().single().fileName)
        form.appendText("https://x.test/manual.zip")
        assertFalse(form.remoteContextSupported())

        assertEquals(listOf(otherTarget.request), queue.afterClosing()?.route?.externalRequests)
        assertEquals(listOf(last.request), queue.afterClosing()?.route?.externalRequests)
        assertNull(queue.afterClosing())
    }

    @Test fun sameTargetCapturesWithOverlappingUrlsOrIncompatibleContextAreNotMerged() {
        val first = routed("first")
        val base = routed("other")
        val incompatible = listOf(
            first.copy(request = first.request.copy(fileName = "another-name.zip")),
            base.copy(request = base.request.copy(cookies = "session=private"), targetId = null),
            base.copy(request = base.request.copy(hasUnusableRoutingContext = true), targetId = null),
            base.copy(request = base.request.copy(headers = mapOf("User-Agent" to "Different browser"))),
            base.copy(request = base.request.copy(autoStart = false)),
            base.copy(request = base.request.copy(routingDispatchFailed = true)),
        )
        for (other in incompatible) {
            val queue = ExternalConfirmationQueue()
            queue.offer(first)
            queue.offer(other)
            assertEquals(2, queue.remainingGroups)
            assertEquals(listOf(first.request), queue.afterClosing()?.route?.externalRequests)
            assertEquals(listOf(other.request), queue.afterClosing()?.route?.externalRequests)
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun staggeredBrowserHandoffCoalescesAtMostThreeSecondsWithoutChangingTheOpenDraft() = runTest {
        val queue = ExternalConfirmationQueue()
        val burst = listOf("first", "second", "third", "fourth").map { routed(it) }
        queue.offer(burst.first())
        val opening = async(start = CoroutineStart.UNDISPATCHED) {
            queue.awaitBurst()
            queue.afterClosing()!!
        }
        for (capture in burst.drop(1)) {
            advanceTimeBy(800)
            runCurrent()
            assertFalse(opening.isCompleted)
            queue.offer(capture)
            runCurrent()
        }
        advanceTimeBy(599)
        runCurrent()
        assertFalse(opening.isCompleted)
        advanceTimeBy(1)
        runCurrent()
        assertTrue(opening.isCompleted)

        val open = opening.await()
        val next = routed("after")
        queue.offer(next)
        assertEquals(burst.map { it.request }, open.route.externalRequests)
        assertEquals(listOf(next.request), queue.afterClosing()?.route?.externalRequests)
    }

    private fun routed(name: String, target: String = "link:peer") = ExternalConfirmation(
        ExternalDownload(
            url = "https://x.test/$name.zip",
            fileName = "$name-captured.zip",
            referrer = "https://x.test/page/$name",
            headers = mapOf("User-Agent" to "Browser"),
            routingTargetId = target,
            pageReferrerHint = true,
            fallbackUserAgentHint = true,
        ),
        targetId = target,
    )

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun staleSnapshotTimesOutOnlyTheCurrentIntentAndReconnectUnblocksLaterIntents() = runTest {
        val origin = Any()
        val selected = MutableStateFlow<Any?>(origin)
        val states = MutableStateFlow(HostState(connection = Connection.Stale))
        val incoming = ExternalIntentQueue<String>()
        val outcomes = mutableListOf<Pair<String, ExternalSnapshot<Any>>>()
        listOf("first", "second", "third").forEach(incoming::enqueue)
        backgroundScope.launch(start = CoroutineStart.UNDISPATCHED) {
            incoming.consume(onProcessed = {}) {
                outcomes.add(it to awaitExternalSnapshot(origin, selected, states))
            }
        }

        advanceTimeBy(EXTERNAL_SNAPSHOT_TIMEOUT_MS - 1)
        states.value = HostState(connection = Connection.Connecting)
        runCurrent()
        assertTrue(outcomes.isEmpty())
        advanceTimeBy(1)
        runCurrent()
        assertEquals(listOf("first" to ExternalSnapshot.TimedOut), outcomes)
        assertTrue(incoming.hasWork)

        advanceTimeBy(EXTERNAL_SNAPSHOT_TIMEOUT_MS - 1)
        val live = HostState(connection = Connection.Live)
        states.value = live
        runCurrent()
        assertEquals(listOf(
            "first" to ExternalSnapshot.TimedOut,
            "second" to ExternalSnapshot.Available(origin, live),
            "third" to ExternalSnapshot.Available(origin, live),
        ), outcomes)
        assertFalse(incoming.hasWork)
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun unpublishedOriginUsesTheSameWaitDeadlineAsTheSnapshot() = runTest {
        val selected = MutableStateFlow<Any?>(null)
        val states = MutableStateFlow(HostState(connection = Connection.Stale))
        val first = async(start = CoroutineStart.UNDISPATCHED) { awaitExternalSnapshot(null, selected, states) }
        advanceTimeBy(EXTERNAL_SNAPSHOT_TIMEOUT_MS - 1)
        assertFalse(first.isCompleted)
        selected.value = Any()
        runCurrent()
        assertFalse(first.isCompleted)
        advanceTimeBy(1)
        assertEquals(ExternalSnapshot.TimedOut, first.await())
    }

    @Test fun differentDirectoriesAreConfirmedInOrderAndTorrentCannotCloseTheExitingSheet() {
        val confirmations = ExternalConfirmationQueue()
        var current: ExternalConfirmationGroup? = null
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
            confirmations.offer(confirmation)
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
        current = confirmations.afterClosing()
        arrive(request("/second", unwritableDir = "/second"))
        assertEquals("/first", current?.route?.externalRequests?.single()?.saveDir)
        closeSheet()
        arrive(request("/third"))
        torrents.closeIfIdle()
        assertNull(current)
        assertEquals(0, windowCloses)

        finishExit()
        assertEquals("/second", current?.route?.externalRequests?.single()?.saveDir)
        assertEquals("/second", current?.unwritableDir)
        closeSheet()
        finishExit()
        assertEquals("/third", current?.route?.externalRequests?.single()?.saveDir)
        assertNull(current?.unwritableDir)
        closeSheet()
        torrents.closeIfIdle()
        assertEquals(0, windowCloses)

        finishExit()
        assertNull(current)
        assertEquals(1, windowCloses)
    }
}
