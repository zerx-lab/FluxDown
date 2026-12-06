package com.fluxdown.app

import android.app.Application
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.os.Parcel
import androidx.activity.ComponentActivity
import androidx.lifecycle.ViewModelProvider
import com.fluxdown.app.feature.newtask.Dispatcher
import com.fluxdown.app.feature.newtask.NewDownloadWrite
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.core.capture.CaptureDeviceRules
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.host.ImportItem
import com.fluxdown.core.host.ImportSummary
import com.fluxdown.core.model.LinkDevice
import com.fluxdown.core.protocol.DispatchTarget
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import java.lang.reflect.Proxy
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(application = Application::class, manifest = Config.NONE, sdk = [34])
class ExternalCaptureLifecycleTest {
    class CaptureActivity : ComponentActivity() {
        internal val work by lazy { ViewModelProvider(this)[ExternalCaptureWork::class.java] }
        internal var launches = 0

        override fun onCreate(savedInstanceState: Bundle?) {
            super.onCreate(savedInstanceState)
            work.attach(this, restoring = savedInstanceState != null) { launches++ }
        }
    }

    @Test fun rotationDuringConfirmedDispatchKeepsTheWriteAndReoffersOnlyTheRejectedLink() = runBlocking<Unit> {
        val controller = activity()
        val old = controller.get()
        val (accepted, rejected, uncertain, later) = listOf("accepted", "rejected", "uncertain", "later").map(::url)
        val current = old.confirm(accepted, rejected, uncertain)
        val laterCapture = capture(later).also(old.work.queue::add)
        val draft = current.draft
        val form = checkNotNull(draft.initialized).second
        val items = form.dispatchItems()
        val target = DispatchTarget(DispatchTarget.Kind.Cloud, "peer", "Peer", true, null, null)
        val started = CompletableDeferred<Unit>()
        val releaseReply = CompletableDeferred<Unit>()
        var calls = 0
        val session = object : HostSession by unusedSession() {
            override suspend fun call(method: String, paramsJson: String?): String {
                when (calls++) {
                    0 -> {
                        started.complete(Unit)
                        releaseReply.await()
                    }
                    1 -> throw HostException(HostErrorCode.Unavailable, reason = "dispatchNotDelivered")
                    2 -> throw HostException(HostErrorCode.Unavailable, reason = "dispatchDeliveryUncertain")
                    else -> error("duplicate dispatch")
                }
                return "null"
            }
        }
        draft.write(this, remote = true) {
            NewDownloadWrite.Remote(Dispatcher.run(items, target, null, session, { true }, draft.onDispatchAttempt) {}, target)
        }
        started.await()

        controller.recreate()
        val replacement = controller.get()
        assertNotSame(old, replacement)
        val replacementDraft = checkNotNull(replacement.work.confirmation).draft
        assertTrue(replacementDraft.submitting)
        assertNull(replacementDraft.completion)
        assertEquals(listOf(laterCapture), buildList { replacement.work.forEachUnpresented { add(it) } })
        replacementDraft.write(this, remote = true) { error("in-flight entries were resubmitted") }

        releaseReply.complete(Unit)
        yield()
        assertEquals(3, calls)
        assertTrue(checkNotNull(replacementDraft.completion).canRetry)
        replacementDraft.consumeCompletion()
        assertFalse(replacementDraft.submitting)
        assertEquals(listOf(rejected), checkNotNull(replacementDraft.initialized).second.entries.map { it.url })
        assertEquals(listOf(rejected, later), replacement.work.queue.pending.map { it.payload.dataString })
        controller.pause().stop().destroy()
    }

    @Test fun processRestoreWhileTheFirstConfirmedDispatchIsBlockedKeepsOnlyUnsentEntries() = runBlocking<Unit> {
        val controller = activity()
        val old = controller.get()
        val (first, replaced, third) = listOf("sending", "replaced", "third").map(::url)
        val edited = url("unsent-edit")
        val draft = old.confirm(first, replaced, third).draft
        val form = checkNotNull(draft.initialized).second
        form.urlText = listOf(first, edited, third).joinToString("\n")
        val items = form.dispatchItems()
        val target = DispatchTarget(DispatchTarget.Kind.Cloud, "peer", "Peer", true, null, null)
        val started = CompletableDeferred<Unit>()
        val releaseReply = CompletableDeferred<Unit>()
        var calls = 0
        val session = object : HostSession by unusedSession() {
            override suspend fun call(method: String, paramsJson: String?): String {
                if (++calls == 1) {
                    started.complete(Unit)
                    releaseReply.await()
                }
                return "null"
            }
        }
        draft.write(this, remote = true) {
            NewDownloadWrite.Remote(Dispatcher.run(items, target, null, session, { true }, draft.onDispatchAttempt) {}, target)
        }
        started.await()
        val fresh = activity(stopAndSave(controller))
        try {
            assertEquals(1, calls)
            val restored = fresh.get().work.queue.pending
            assertEquals(listOf(edited, third), restored.map { it.payload.dataString })
            assertTrue(restored.all { (it.stage as? CaptureStage.Confirm)?.requiresTargetChoice == true })
        } finally {
            releaseReply.complete(Unit)
            yield()
            fresh.pause().stop().destroy()
            controller.destroy()
        }
    }

    @Test fun localWriteFinishingAfterSaveRestoresOnlySafeRetriesFromTheDiskCheckpoint() = runBlocking<Unit> {
        val controller = activity()
        val old = controller.get()
        val (accepted, original, uncertain, later) = listOf("accepted", "original", "uncertain", "later").map(::url)
        val rejected = url("edited-retry")
        val draft = old.confirm(accepted, original, uncertain).draft
        checkNotNull(draft.initialized).second.urlText = "$accepted\n$rejected\n  out=edited.zip\n$uncertain"
        old.work.queue.add(capture(later))
        val started = CompletableDeferred<Unit>()
        val releaseReply = CompletableDeferred<Unit>()
        draft.write(this, remote = false) {
            started.complete(Unit)
            releaseReply.await()
            val ambiguous = ImportItem(uncertain)
            NewDownloadWrite.Local(
                ImportSummary(
                    total = 3, succeeded = 1, failed = 2, notSubmitted = 0, cancelled = false,
                    firstError = HostException(HostErrorCode.InvalidArgument),
                    unfinished = listOf(ImportItem(rejected), ambiguous), uncertain = listOf(ambiguous),
                ),
                unusedSession(), startPaused = false,
            )
        }
        started.await()
        val saved = stopAndSave(controller)
        releaseReply.complete(Unit)
        yield()
        assertEquals(listOf(rejected), checkNotNull(draft.initialized).second.entries.map { it.url })

        // Build a fresh Activity and ViewModel from only the parcelled saved state, as after process death.
        val fresh = activity(saved)
        val restored = fresh.get()
        assertNull(restored.work.confirmation)
        assertEquals(0, restored.launches)
        assertEquals(listOf(rejected, later), restored.work.queue.pending.map { it.payload.dataString })
        assertEquals(listOf(CONFIRM, CaptureStage.Queued), restored.work.queue.pending.map { it.stage })
        val retryCapture = restored.work.queue.pending.first()
        val retried = ExternalConfirmation(ExternalDownload(rejected), retryCapture.sourceHostId, capture = retryCapture)
        val reopened = ExternalConfirmationSession(retried, restored.work.queue)
        reopened.draft.initialize(reopened.route, retryCapture.sourceHostId, HostState())
        assertEquals(listOf(UrlEntry(rejected, fileName = "edited.zip")), checkNotNull(reopened.draft.initialized).second.entries)
        fresh.pause().stop().destroy()
        controller.destroy()
    }

    @Test fun disablingSilentWhileWaitingForResumeLeavesMatchedNestedUrlsForConfirmation() = runBlocking<Unit> {
        val controller = activity().pause()
        val owner = controller.get()
        val policy = MutableStateFlow(routingState(silent = true))
        val links = listOf("${url("archive")}?source=magnet:?xt=urn:btih:a", "${url("archive")}?source=ed2k://file")
        val requests = links.map { checkNotNull(ExternalIntake.fromView(it)) }
        assertTrue(requests.all { policy.value.suffixCaptureRoute(it)?.silentTarget != null })

        val resumed = async(start = CoroutineStart.UNDISPATCHED) {
            checkNotNull(owner.lifecycle.resumedCaptureSource(policy) { true })
        }
        assertFalse(resumed.isCompleted)
        policy.value = routingState(silent = false)
        controller.resume()
        val latest = resumed.await()
        for ((link, request) in links.zip(requests)) {
            val routing = checkNotNull(latest.suffixCaptureRoute(request))
            assertNull(routing.silentTarget)
            val capture = capture(link, CaptureStage.Confirm(routing.id, routing.target?.id, null, false))
            val confirmation = ExternalConfirmation(
                request.copy(routingTargetId = routing.id), capture.sourceHostId, targetId = routing.target?.id, capture = capture,
            )
            val session = ExternalConfirmationSession(confirmation, owner.work.queue)
            session.draft.initialize(session.route, capture.sourceHostId, latest)
            val form = checkNotNull(session.draft.initialized).second
            assertEquals(listOf(UrlEntry(link)), form.entries)
            assertTrue(form.requiresCaptureDestination)
            assertEquals("link:peer", form.target(latest)?.id)
        }
        controller.pause().stop().destroy()
    }

    private fun routingState(silent: Boolean) = HostState(
        connection = Connection.Live,
        linkDevices = listOf(LinkDevice("peer", "Peer", null, true)),
        sections = mapOf(HostSection.agentPreferences to """
            {"values":{"${CaptureDeviceRules.PREFERENCE_KEY}":"zip=link:peer","${SilentCapture.SILENT_PREF}":$silent}}
        """.trimIndent()),
    )

    @Test fun savedStateStaysSmallAndHeavyCapturesRestoreInArrivalOrder() {
        val controller = activity()
        val work = controller.get().work
        val cookie = "sid=" + "c".repeat(65_500)
        val headers = (1..16).joinToString(",", "{", "}") { "\"X-Header-$it\":\"${"h".repeat(8_000)}\"" }
        val urls = (1..6).map { url("capture$it") }
        for ((index, link) in urls.withIndex()) {
            val entry = capture(link, stage = if (index % 2 == 0) CONFIRM else CaptureStage.Queued)
            entry.payload.putExtra("Cookie", cookie).putExtra("com.fluxdown.extra.HEADERS", headers)
            work.queue.add(entry)
        }
        val saved = stopAndSave(controller)
        val fresh = activity(saved)
        val restored = fresh.get().work.queue.pending
        assertEquals(urls, restored.map { it.payload.dataString })
        assertEquals((0..5).map { if (it % 2 == 0) CONFIRM else CaptureStage.Queued }, restored.map { it.stage })
        for (entry in restored) {
            val request = checkNotNull(ExternalIntake.fromView(
                entry.payload.dataString, cookie = entry.payload.getStringExtra("Cookie"),
                headersJson = entry.payload.getStringExtra("com.fluxdown.extra.HEADERS"),
            ))
            assertEquals(cookie, request.cookies)
            assertEquals("h".repeat(8_000), request.headers["X-Header-16"])
        }
        fresh.pause().stop().destroy()
        controller.destroy()
    }

    private fun activity(saved: Bundle? = null): ActivityController<CaptureActivity> =
        Robolectric.buildActivity(CaptureActivity::class.java).let { if (saved == null) it.setup() else it.setup(saved) }

    private fun stopAndSave(controller: ActivityController<CaptureActivity>): Bundle {
        val state = Bundle()
        controller.pause().stop().saveInstanceState(state)
        val parcel = Parcel.obtain()
        return try {
            parcel.writeBundle(state)
            assertTrue("saved state must not contain the capture payloads", parcel.dataSize() < 16_384)
            parcel.setDataPosition(0)
            checkNotNull(parcel.readBundle(CaptureActivity::class.java.classLoader))
        } finally {
            parcel.recycle()
        }
    }

    private fun CaptureActivity.confirm(vararg urls: String): ExternalConfirmationSession {
        val confirmations = urls.map { link ->
            val capture = capture(link, CONFIRM).also(work.queue::add)
            ExternalConfirmation(ExternalDownload(link), capture.sourceHostId, capture = capture)
        }
        return ExternalConfirmationSession(confirmations.first(), work.queue).also { active ->
            confirmations.drop(1).forEach(active::append)
            work.confirmation = active
            active.draft.initialize(active.route, "source", HostState())
        }
    }

    private fun capture(url: String, stage: CaptureStage = CaptureStage.Queued) =
        ExternalCapture(Intent(Intent.ACTION_VIEW, Uri.parse(url)), "source", stage)

    private fun url(name: String) = "https://example.test/$name.zip"

    private fun unusedSession() = Proxy.newProxyInstance(HostSession::class.java.classLoader, arrayOf(HostSession::class.java)) { _, method, _ ->
        error(method.name)
    } as HostSession

    private companion object {
        val CONFIRM = CaptureStage.Confirm(null, null, null, false)
    }
}
