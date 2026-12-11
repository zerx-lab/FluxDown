package com.fluxdown.app

import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.jsonObject
import com.fluxdown.core.protocol.preferences
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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
            awaitExternalSnapshot(origin, selected, states)?.preferences?.bool(SilentCapture.SILENT_PREF, false)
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
        assertNull(waiting.await())
    }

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
}
