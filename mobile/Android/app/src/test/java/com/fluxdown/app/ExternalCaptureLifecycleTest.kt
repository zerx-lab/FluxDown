package com.fluxdown.app

import android.app.Application
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.os.Parcel
import androidx.activity.ComponentActivity
import androidx.lifecycle.ViewModelProvider
import com.fluxdown.app.feature.newtask.Dispatcher
import com.fluxdown.app.feature.newtask.ImportCenter
import com.fluxdown.app.feature.newtask.NewDownloadDraft
import com.fluxdown.app.feature.newtask.NewDownloadState
import com.fluxdown.app.feature.newtask.NewDownloadWrite
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.app.nav.SheetRoute
import com.fluxdown.core.capture.CaptureDeviceRules
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.host.ImportBatch
import com.fluxdown.core.host.ImportCheckpoint
import com.fluxdown.core.host.ImportItem
import com.fluxdown.core.host.ImportNotice
import com.fluxdown.core.host.ImportJob
import com.fluxdown.core.host.ImportRules
import com.fluxdown.core.host.ImportSummary
import com.fluxdown.core.host.ImportUpdate
import com.fluxdown.core.host.groupImportBatches
import com.fluxdown.core.host.notice
import com.fluxdown.core.model.CloudDevice
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.model.LinkDevice
import com.fluxdown.core.protocol.DispatchTarget
import com.fluxdown.core.protocol.HostMethod
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import java.lang.reflect.Proxy
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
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
        form.chooseTarget(target.id)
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
        draft.write(this, target) {
            NewDownloadWrite.Remote(Dispatcher.run(items, target, null, session, { true }, draft.onDispatchAttempt) {}, target)
        }
        started.await()

        controller.recreate()
        val replacement = controller.get()
        assertNotSame(old, replacement)
        val active = checkNotNull(replacement.work.confirmation)
        val replacementDraft = active.draft
        assertTrue(replacementDraft.submitting)
        assertNull(replacementDraft.completion)
        assertEquals(listOf(laterCapture), buildList { replacement.work.forEachUnpresented { add(it) } })
        replacementDraft.write(this, target) { error("in-flight entries were resubmitted") }

        releaseReply.complete(Unit)
        yield()
        assertEquals(3, calls)
        assertTrue(checkNotNull(replacementDraft.completion).canRetry)
        replacementDraft.consumeCompletion()
        assertFalse(replacementDraft.submitting)
        assertEquals(listOf(rejected), checkNotNull(replacementDraft.initialized).second.entries.map { it.url })
        assertEquals(listOf(rejected, later), replacement.work.queue.pending.map { it.payload.dataString })

        replacement.work.queue.setStage(laterCapture, CONFIRM)
        val incoming = ExternalConfirmation.from(laterCapture, ExternalDownload(later), CONFIRM)
        val confirmations = ExternalConfirmationQueue()
        assertNull(confirmations.offer(active, incoming))
        assertEquals(listOf(rejected), form.entries.map { it.url })
        confirmations.beginClosing()
        assertEquals(incoming, confirmations.afterClosing())
        controller.pause().stop().destroy()
    }

    @Test fun sameRuleConfirmationsPreserveEveryCaptureBindingAndExactTransport() = runBlocking<Unit> {
        val controller = activity()
        val owner = controller.get()
        val confirmations = ExternalConfirmationQueue()
        val pairedTarget = DispatchTarget(
            DispatchTarget.Kind.Cloud, "desktop", "Desktop", true, null, null,
            linkFingerprint = "peer", linkOnline = true,
        )
        val stage = CONFIRM.copy(routingTargetId = pairedTarget.id, targetId = pairedTarget.id)
        val first = capture(url("first"), stage).also(owner.work.queue::add)
        val second = capture(url("second"), stage).also(owner.work.queue::add)
        fun confirmation(capture: ExternalCapture<Intent>, name: String) = ExternalConfirmation.from(
            capture, ExternalDownload(requireNotNull(capture.payload.dataString), fileName = name), stage,
        )
        val active = ExternalConfirmationSession(
            checkNotNull(confirmations.offer(null, confirmation(first, "first-name.zip"))), owner.work.queue,
        )
        owner.work.confirmation = active
        active.append(checkNotNull(confirmations.offer(active, confirmation(second, "second-name.zip"))))
        active.draft.initialize(active.route, first.sourceHostId, HostState())
        val form = checkNotNull(active.draft.initialized).second
        val entries = form.urlText
        form.urlText = requireNotNull(second.payload.dataString)
        assertTrue(form.requiresCaptureDestination)
        assertTrue(form.remoteContextSupported())
        assertNull(form.target(emptyList()))
        form.urlText = entries
        assertTrue(form.remoteContextSupported())
        val target = checkNotNull(form.target(listOf(pairedTarget)))
        assertEquals(pairedTarget.id, target.id)
        assertNull(target.linkRouteFingerprint)
        val items = form.dispatchItems()
        assertEquals(listOf("first-name.zip", "second-name.zip"), items.map { it.fileName })

        val methods = mutableListOf<String>()
        val session = object : HostSession by unusedSession() {
            override suspend fun call(method: String, paramsJson: String?): String {
                methods += method
                if (methods.size == 2) throw HostException(HostErrorCode.Unavailable, reason = "dispatchNotDelivered")
                return "null"
            }
        }
        active.draft.write(this, target) {
            val summary = Dispatcher.run(items, target, null, session, { true }, active.draft.onDispatchAttempt) {}
            NewDownloadWrite.Remote(summary, target)
        }
        yield()

        assertEquals(listOf(HostMethod.agentRemoteDispatch, HostMethod.agentRemoteDispatch), methods)
        assertSame(second, owner.work.queue.pending.single())
        assertEquals("second-name.zip", form.dispatchItems().single().fileName)
        assertTrue(form.requiresCaptureDestination)
        assertEquals(target, form.target(listOf(pairedTarget)))
        controller.pause().stop().destroy()
    }

    @Test fun duplicateRuleCaptureAndArrivalsDuringPermissionStayQueuedSeparately() = runBlocking<Unit> {
        val controller = activity()
        val owner = controller.get()
        val confirmations = ExternalConfirmationQueue()
        val stage = CONFIRM.copy(routingTargetId = "link:peer", targetId = "link:peer")
        fun confirmed(name: String): ExternalConfirmation {
            val url = url(name)
            val capture = capture(url, stage).also(owner.work.queue::add)
            return ExternalConfirmation.from(capture, ExternalDownload(url), stage)
        }
        val active = ExternalConfirmationSession(
            checkNotNull(confirmations.offer(null, confirmed("first"))), owner.work.queue,
        )
        owner.work.confirmation = active
        val second = confirmed("second")
        active.append(checkNotNull(confirmations.offer(active, second)))
        val duplicate = confirmed("second")
        assertNull(confirmations.offer(active, duplicate))
        assertEquals(listOf(duplicate.capture), buildList { owner.work.forEachUnpresented { add(it) } })
        active.dismiss()
        owner.work.confirmation = null
        confirmations.beginClosing()
        val next = ExternalConfirmationSession(checkNotNull(confirmations.afterClosing()), owner.work.queue)
        assertSame(duplicate, next.first)
        assertEquals(listOf(duplicate.capture), owner.work.queue.pending)
        owner.work.confirmation = next
        next.draft.initialize(next.route, "source", HostState())
        val answer = CompletableDeferred<Boolean>()
        val permission = async(start = CoroutineStart.UNDISPATCHED) {
            next.draft.withDispatchPermission({ answer.await() }, {}, { error("expected denial") })
        }
        val duringPermission = confirmed("third")
        assertNull(confirmations.offer(next, duringPermission))
        answer.complete(false)
        permission.await()

        next.dismiss()
        owner.work.confirmation = null
        assertEquals(listOf(duringPermission.capture), owner.work.queue.pending)
        confirmations.beginClosing()
        assertSame(duringPermission, confirmations.afterClosing())
        controller.pause().stop().destroy()
    }

    @Test fun processRestoreWhileTheFirstConfirmedDispatchIsBlockedKeepsOnlyUnsentEntries() = runBlocking<Unit> {
        val controller = activity()
        val old = controller.get()
        val (first, replaced, third) = listOf("sending", "replaced", "third").map(::url)
        val edited = url("unsent-edit")
        val draft = old.confirm(first, replaced, third).draft
        val form = checkNotNull(draft.initialized).second
        val saveDir = "/mnt/inbox"
        form.urlText = "$first\n$edited\n  out=edited-name.zip\n$third\n  out=third-name.zip"
        form.remoteSaveDir = saveDir
        val items = form.dispatchItems()
        val target = DispatchTarget(
            DispatchTarget.Kind.Cloud, "peer", "Peer", true, null, null,
            linkFingerprint = "paired", linkOnline = true,
        )
        form.chooseTarget(target.id)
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
        draft.write(this, target, saveDir) {
            NewDownloadWrite.Remote(Dispatcher.run(items, target, saveDir, session, { true }, draft.onDispatchAttempt) {}, target)
        }
        started.await()
        val fresh = activity(stopAndSave(controller))
        try {
            assertEquals(1, calls)
            val restored = fresh.get().work.queue.pending
            assertEquals(listOf(edited, third), restored.map { it.payload.dataString })
            for ((capture, expectedName) in restored.zip(listOf("edited-name.zip", "third-name.zip"))) {
                val reopened = fresh.get().reopen(capture)
                assertEquals(expectedName, reopened.dispatchItems().single().fileName)
                assertEquals(saveDir, reopened.remoteSaveDir)
                assertEquals("paired", reopened.target(listOf(target.copy(linkOnline = false)))?.linkRouteFingerprint)
                assertNull(reopened.target(emptyList()))
                assertTrue(reopened.requiresCaptureDestination)
            }
        } finally {
            releaseReply.complete(Unit)
            yield()
            fresh.pause().stop().destroy()
            controller.destroy()
        }
    }

    @Test fun settledUncertainDispatchKeepsTheWarningButNeverRestoresTheLink() = runBlocking<Unit> {
        val controller = activity()
        val old = controller.get()
        val (uncertain, rejected, later) = listOf("unconfirmed", "rejected", "later").map(::url)
        val draft = old.confirm(uncertain, rejected).draft
        old.work.queue.add(capture(later))
        val form = checkNotNull(draft.initialized).second
        val target = DispatchTarget(DispatchTarget.Kind.Cloud, "peer", "Peer", true, null, null)
        form.chooseTarget(target.id)
        val started = CompletableDeferred<Unit>()
        val releaseReply = CompletableDeferred<Unit>()
        var calls = 0
        val session = object : HostSession by unusedSession() {
            override suspend fun call(method: String, paramsJson: String?): String {
                when (++calls) {
                    1 -> {
                        started.complete(Unit)
                        releaseReply.await()
                        throw HostException(HostErrorCode.Unavailable, reason = "dispatchDeliveryUncertain")
                    }
                    2 -> throw HostException(HostErrorCode.Unavailable, reason = "dispatchNotDelivered")
                    else -> error("duplicate dispatch")
                }
            }
        }
        draft.write(this, target) {
            NewDownloadWrite.Remote(Dispatcher.run(form.dispatchItems(), target, null, session, { true }, draft.onDispatchAttempt) {}, target)
        }
        started.await()
        val saved = stopAndSave(controller)
        releaseReply.complete(Unit)
        yield()
        assertTrue(checkNotNull(draft.completion).canRetry)
        assertEquals(2, calls)

        val restored = activity(saved)
        assertEquals(listOf(rejected, later), restored.get().work.queue.pending.map { it.payload.dataString })
        assertNull(restored.get().work.confirmation)
        assertTrue(restored.get().work.queue.deliveryWarningPending)

        val fresh = activity(stopAndSave(restored))
        val work = fresh.get().work
        var warnings = 0
        work.showDeliveryWarning { warnings++ }
        work.showDeliveryWarning { warnings++ }
        assertEquals(1, warnings)
        assertEquals(listOf(rejected, later), work.queue.pending.map { it.payload.dataString })

        val acknowledged = activity(stopAndSave(fresh))
        acknowledged.get().work.showDeliveryWarning { error("the displayed warning was restored") }
        acknowledged.pause().stop().destroy()
        fresh.destroy()
        restored.destroy()
        controller.destroy()
    }

    @Test fun rejectedRoutedCaptureRestoresTheEditedFilenameDirectoryAndExactTransport() = runBlocking<Unit> {
        val controller = activity()
        val url = url("routed")
        val suggested = DispatchTarget(DispatchTarget.Kind.Link, "suggested", "Suggested", true, null, null)
        val chosen = DispatchTarget(
            DispatchTarget.Kind.Cloud, "other", "Other", true, null, null,
            linkFingerprint = "paired", linkOnline = false,
        )
        val draft = controller.get().confirm(
            url, stage = CONFIRM.copy(routingTargetId = suggested.id, targetId = suggested.id),
        ).draft
        val form = checkNotNull(draft.initialized).second
        form.chooseTarget(chosen.id)
        val saveDir = "/mnt/explicit"
        form.urlText = "$url\n  out=inline.zip"
        form.rename = "renamed.zip"
        form.remoteSaveDir = saveDir
        val session = object : HostSession by unusedSession() {
            override suspend fun call(method: String, paramsJson: String?): String {
                throw HostException(HostErrorCode.Unavailable, reason = "dispatchNotDelivered")
            }
        }
        draft.write(this, chosen, saveDir) {
            NewDownloadWrite.Remote(
                Dispatcher.run(form.dispatchItems(), chosen, saveDir, session, { true }, draft.onDispatchAttempt) {}, chosen,
            )
        }
        yield()
        assertTrue(checkNotNull(draft.completion).canRetry)

        val fresh = activity(stopAndSave(controller))
        val restored = fresh.get()
        val reopened = restored.reopen(restored.work.queue.pending.single())
        val retryTarget = checkNotNull(reopened.target(listOf(suggested, chosen.copy(linkOnline = true))))
        assertEquals(chosen.id, retryTarget.id)
        assertNull(retryTarget.linkRouteFingerprint)
        assertEquals("renamed.zip", reopened.dispatchItems().single().fileName)
        assertEquals(saveDir, reopened.remoteSaveDir)
        fresh.pause().stop().destroy()
        controller.destroy()
    }

    @Test fun provenUnsentImportRestoresAnExplicitCurrentHostChoiceOverTheRule() = runBlocking<Unit> {
        val controller = activity()
        val link = url("current-host")
        val suggestion = DispatchTarget(DispatchTarget.Kind.Link, "suggested", "Suggested", true, null, null)
        val draft = controller.get().confirm(
            link, stage = CONFIRM.copy(routingTargetId = suggestion.id, targetId = suggestion.id),
        ).draft
        val form = checkNotNull(draft.initialized).second
        form.chooseTarget(null)
        form.rename = "local-retry.zip"
        form.urlText = "$link\n  checksum=sha-256=${"ab".repeat(32)}"
        form.advanced.checksumAlgo = "sha-512"
        val digest = "cd".repeat(64)
        form.advanced.checksumHex = digest
        val submitted = form.buildRequests(false, "", "").single()
        draft.write(this, localRequests = listOf(submitted)) {
            val item = ImportItem(submitted.url, submitted.fileName, submitted.checksum)
            checkNotNull(draft.onLocalChunkStarted)(listOf(item))
            NewDownloadWrite.Local(
                ImportSummary(
                    total = 1, succeeded = 0, failed = 1, notSubmitted = 0, cancelled = false,
                    firstError = HostException(HostErrorCode.Unavailable, reason = "dispatchNotDelivered"),
                    unfinished = listOf(item),
                ),
                unusedSession(), startPaused = false,
            )
        }
        yield()
        assertTrue(checkNotNull(draft.completion).canRetry)

        val fresh = activity(stopAndSave(controller))
        val restored = fresh.get()
        val reopened = restored.reopen(restored.work.queue.pending.single())
        assertEquals(listOf(link), reopened.entries.map { it.url })
        val request = reopened.buildRequests(false, "", "").single()
        assertEquals("local-retry.zip", request.fileName)
        assertEquals("sha-512=$digest", request.checksum)
        assertNull(reopened.target(listOf(suggestion)))
        assertFalse(reopened.requiresCaptureDestination)
        fresh.pause().stop().destroy()
        controller.destroy()
    }

    @Test fun liveAndRestoredPartialRetryKeepMultilineFilenameAndChecksumWithoutAddingAnotherUrl() = runBlocking<Unit> {
        val controller = activity()
        val owner = controller.get()
        val link = url("intended")
        val fileName = "original.zip\nhttps://another.example/extra.zip"
        val checksum = "sha-256=${"ab".repeat(32)}"
        val capture = capture(link, CONFIRM).also(owner.work.queue::add)
        capture.payload
            .putExtra("com.fluxdown.extra.FILE_NAME", fileName)
            .putExtra("Cookie", "sid=1")
            .putExtra("com.fluxdown.extra.HEADERS", """{"X-Test":"capture"}""")
        val confirmation = ExternalConfirmation.from(capture, request(capture), CONFIRM)
        val active = ExternalConfirmationSession(confirmation, owner.work.queue)
        owner.work.confirmation = active
        val accepted = url("accepted")
        val acceptedCapture = capture(accepted, CONFIRM).also(owner.work.queue::add)
        active.append(ExternalConfirmation.from(acceptedCapture, request(acceptedCapture), CONFIRM))
        val draft = active.draft
        draft.initialize(active.route, capture.sourceHostId, HostState())
        val form = checkNotNull(draft.initialized).second
        form.urlText = "$link\n  checksum=$checksum\n$accepted"
        val requests = form.buildRequests(false, "", "")
        val item = ImportItem(link, fileName, checksum)
        draft.write(this, localRequests = requests) {
            checkNotNull(draft.onLocalChunkStarted)(listOf(item, ImportItem(accepted)))
            NewDownloadWrite.Local(
                ImportSummary(
                    total = 2, succeeded = 1, failed = 1, notSubmitted = 0, cancelled = false,
                    firstError = HostException(HostErrorCode.InvalidArgument), unfinished = listOf(item),
                ),
                unusedSession(), startPaused = false,
            )
        }
        yield()
        assertTrue(checkNotNull(draft.completion).canRetry)
        val liveRetry = form.buildRequests(false, "", "").single()
        assertEquals(requests.first(), liveRetry)
        draft.consumeCompletion()
        form.urlText = "$link\n  out=edited.zip\n  checksum="
        assertEquals(liveRetry.copy(fileName = "edited.zip", checksum = ""), form.buildRequests(false, "", "").single())
        form.urlText = link
        assertEquals(liveRetry, form.buildRequests(false, "", "").single())

        val fresh = activity(stopAndSave(controller))
        val restored = fresh.get()
        val reopened = restored.reopen(restored.work.queue.pending.single())
        val retry = reopened.buildRequests(false, "", "").single()
        assertEquals(link, retry.url)
        assertEquals(fileName, retry.fileName)
        assertEquals(checksum, retry.checksum)
        assertEquals("sid=1", retry.cookies)
        assertEquals(mapOf("X-Test" to "capture"), retry.headers)
        fresh.pause().stop().destroy()
        controller.destroy()
    }

    @Test fun legacyTextCheckpointKeepsTheOriginalCaptureWithoutInterpretingItsDraftText() {
        val controller = activity()
        val link = url("legacy")
        val capture = capture(link, CONFIRM.copy(retry = true))
        capture.payload
            .putExtra("com.fluxdown.capture.DRAFT_ENTRY", "$link\n  out=legacy.zip\nhttps://another.example/extra.zip")
            .putExtra("Cookie", "sid=1")
            .putExtra("com.fluxdown.extra.FILE_NAME", "browser.zip")
        controller.get().work.queue.add(capture)

        val fresh = activity(stopAndSave(controller))
        val restored = fresh.get()
        val pending = restored.work.queue.pending.single()
        assertEquals(CONFIRM.copy(retry = true), pending.stage)
        val retry = restored.reopen(pending).buildRequests(false, "", "").single()
        assertEquals(link, retry.url)
        assertEquals("browser.zip", retry.fileName)
        assertEquals("sid=1", retry.cookies)
        fresh.pause().stop().destroy()
        controller.destroy()
    }

    @Test fun processRestoreDuringSecondChunkKeepsRejectedAndUnsentEntriesWithSubmittedOptions() = runBlocking<Unit> {
        val controller = activity()
        val links = (0..2 * ImportRules.CHUNK_SIZE).map { url("chunk-$it") }
        val draft = controller.get().confirm(links.first()).draft
        val form = checkNotNull(draft.initialized).second
        form.urlText = links.joinToString("\n") + "\n  out=unsent.zip"
        form.setSaveDirManually("/storage/edited")
        form.advanced.cookie = "edited=1"
        form.advanced.addHeader()
        form.advanced.headers.single().apply {
            key = "X-Test"
            value = "edited-header"
        }
        val requests = form.buildRequests(false, "queue-edited", "")
        val firstStarted = CompletableDeferred<Unit>()
        val started = CompletableDeferred<Unit>()
        val receipt = CompletableDeferred<Unit>()
        val releaseReply = CompletableDeferred<Unit>()
        val session = object : HostSession by unusedSession() {
            override fun startImport(batches: List<ImportBatch>, checkpoint: ImportCheckpoint?): ImportJob {
                assertEquals(links, batches.single().items.map { it.url })
                return object : ImportJob {
                    override val updates = flow<ImportUpdate> {
                        val journal = checkNotNull(checkpoint)
                        journal.beforeChunk(0, ImportRules.CHUNK_SIZE)
                        firstStarted.complete(Unit)
                        receipt.await()
                        journal.afterChunk(0, ImportRules.CHUNK_SIZE, listOf(0))
                        journal.beforeChunk(ImportRules.CHUNK_SIZE, ImportRules.CHUNK_SIZE)
                        started.complete(Unit)
                        releaseReply.await()
                        // The update stream closes without a final receipt for this chunk.
                    }

                    override fun cancel() = Unit
                }
            }
        }
        val imports = ImportCenter(this)
        draft.write(this, localRequests = requests) {
            val batches = groupImportBatches(requests)
            val run = imports.start(
                session, batches, false, notify = false,
                beforeChunk = draft.onLocalChunkStarted, afterChunk = draft.onLocalChunkFinished,
            )
            NewDownloadWrite.Local(run.await(), session, startPaused = false)
        }
        firstStarted.await()
        val saved = stopAndSave(controller)
        receipt.complete(Unit)
        started.await()
        val fresh = activity(saved)
        try {
            val restored = fresh.get()
            assertEquals(listOf(links.first(), links.last()), restored.work.queue.pending.map { it.payload.dataString })
            for ((capture, expected) in restored.work.queue.pending.zip(listOf(requests.first(), requests.last()))) {
                val reopened = restored.reopen(capture)
                assertEquals(expected.queueId, reopened.queueId)
                assertEquals(expected, reopened.buildRequests(false, reopened.queueId, "").single())
            }
            val run = imports.runs.single()
            releaseReply.complete(Unit)
            run.await()
            yield()
            assertEquals(listOf(UrlEntry(links.first()), UrlEntry(links.last(), fileName = "unsent.zip")), form.entries)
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
        draft.write(this) {
            checkNotNull(draft.onLocalChunkStarted)(listOf(accepted, rejected, uncertain).map { ImportItem(it) })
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
        assertEquals(listOf(CONFIRM.copy(retry = true), CaptureStage.Queued), restored.work.queue.pending.map { it.stage })
        assertTrue(restored.work.queue.deliveryWarningPending)
        val retryCapture = restored.work.queue.pending.first()
        assertEquals(listOf(UrlEntry(rejected, fileName = "edited.zip")), restored.reopen(retryCapture).entries)
        fresh.pause().stop().destroy()
        controller.destroy()
    }

    @Test fun ordinaryInlineImportKeepsOnlyDefiniteRejectionsAndWarnsAboutUnconfirmedDelivery() = runBlocking<Unit> {
        val (accepted, rejected, uncertain) = listOf("accepted", "rejected", "uncertain").map(::url)
        val draft = NewDownloadDraft()
        val route = SheetRoute.NewDownload(prefill = "$accepted\n$rejected\n  out=retry.zip\n$uncertain")
        draft.initialize(route, "source", HostState())
        val form = checkNotNull(draft.initialized).second
        val ambiguous = ImportItem(uncertain)
        draft.write(this) {
            NewDownloadWrite.Local(
                ImportSummary(
                    total = 3, succeeded = 1, failed = 1, notSubmitted = 1, cancelled = false,
                    firstError = HostException(HostErrorCode.InvalidArgument),
                    unfinished = listOf(ImportItem(rejected, "retry.zip"), ambiguous),
                    uncertain = listOf(ambiguous),
                ),
                unusedSession(), startPaused = false,
            )
        }
        yield()
        val first = checkNotNull(draft.completion)
        assertTrue(first.canRetry)
        assertEquals(ImportNotice.DeliveryUncertain, (first.write as NewDownloadWrite.Local).summary.notice())
        assertEquals(listOf(UrlEntry(rejected, fileName = "retry.zip")), form.entries)

        draft.consumeCompletion()
        draft.write(this) {
            val item = ImportItem(rejected, "retry.zip")
            NewDownloadWrite.Local(
                ImportSummary(
                    total = 1, succeeded = 0, failed = 0, notSubmitted = 1, cancelled = false,
                    firstError = HostException(HostErrorCode.Unavailable, reason = "dispatchDeliveryUncertain"),
                    unfinished = listOf(item), uncertain = listOf(item),
                ),
                unusedSession(), startPaused = false,
            )
        }
        yield()
        assertFalse(checkNotNull(draft.completion).canRetry)
        assertTrue(form.entries.isEmpty())
    }

    @Test fun disablingSilentWhileWaitingForResumeLeavesMatchedNestedUrlsForConfirmation() = runBlocking<Unit> {
        val controller = activity().pause()
        val owner = controller.get()
        val policy = MutableStateFlow(routingState(silent = true))
        val links = listOf("${url("archive")}?source=magnet:?xt=urn:btih:a", "${url("archive")}?source=ed2k://file")
        val requests = links.map { checkNotNull(ExternalIntake.fromView(it)) }
        assertTrue(requests.all { policy.value.suffixCaptureRoute(it)?.silentTarget(LOCAL_HOST) { true } != null })

        val resumed = async(start = CoroutineStart.UNDISPATCHED) {
            checkNotNull(owner.lifecycle.resumedCaptureSource(policy) { true })
        }
        assertFalse(resumed.isCompleted)
        policy.value = routingState(silent = false)
        controller.resume()
        val latest = resumed.await()
        for ((link, request) in links.zip(requests)) {
            val routing = checkNotNull(latest.suffixCaptureRoute(request))
            assertNull(routing.silentTarget(LOCAL_HOST) { true })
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

    @Test fun lanPermissionDenialRetainsThePairedCaptureAndGrantRetriesOnlyTheLink() = runBlocking<Unit> {
        val controller = activity()
        val source = controller.get()
        val link = url("archive")
        val state = routingState(silent = true).copy(
            cloudDevices = listOf(CloudDevice("cloud-peer", "Peer", null, true, false, null)),
            linkDevices = listOf(LinkDevice("peer", "Peer", null, true, cloudDeviceId = "cloud-peer")),
        )
        val route = checkNotNull(state.suffixCaptureRoute(ExternalDownload(link)))
        assertNull(route.silentTarget(LOCAL_HOST) { false })
        assertEquals("peer", route.silentTarget(LOCAL_HOST) { true }?.linkRouteFingerprint)
        val remoteHost = HostRef.Remote("remote", "Remote", "https://example.test")
        assertEquals("peer", route.silentTarget(remoteHost) { false }?.linkRouteFingerprint)

        val stage = CaptureStage.Confirm(route.id, route.target?.id, null, false)
        val draft = source.confirm(link, stage = stage).draft
        val form = checkNotNull(draft.initialized).second
        val target = checkNotNull(form.target(state))
        val calls = mutableListOf<String>()
        val session = object : HostSession by unusedSession() {
            override suspend fun call(method: String, paramsJson: String?): String {
                calls += method
                return "null"
            }
        }
        fun send() = draft.write(this, target) {
            val result = Dispatcher.run(form.dispatchItems(), target, null, session, { true }, draft.onDispatchAttempt) {}
            NewDownloadWrite.Remote(result, target)
        }
        val answer = CompletableDeferred<Boolean>()
        val pending = async(start = CoroutineStart.UNDISPATCHED) {
            draft.withDispatchPermission({ answer.await() }, { form.dispatchFailure = "permission denied" }, ::send)
        }
        assertTrue(draft.submitting)
        assertEquals(stage, source.work.queue.pending.single().stage)

        answer.complete(false)
        pending.await()
        assertTrue(calls.isEmpty())
        assertFalse(draft.submitting)
        assertEquals("permission denied", form.dispatchFailure)
        assertEquals(stage, source.work.queue.pending.single().stage)
        assertEquals(listOf(UrlEntry(link)), form.entries)
        assertTrue(form.requiresCaptureDestination)

        draft.withDispatchPermission({ true }, { error("grant ignored") }, ::send)
        yield()
        assertEquals(listOf(HostMethod.agentLinkDispatch), calls)
        assertTrue(source.work.queue.pending.isEmpty())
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

    private fun CaptureActivity.confirm(vararg urls: String, stage: CaptureStage.Confirm = CONFIRM): ExternalConfirmationSession {
        val confirmations = urls.map { link ->
            val capture = capture(link, stage).also(work.queue::add)
            ExternalConfirmation.from(capture, ExternalDownload(link), stage)
        }
        return ExternalConfirmationSession(confirmations.first(), work.queue).also { active ->
            confirmations.drop(1).forEach(active::append)
            work.confirmation = active
            active.draft.initialize(active.route, "source", HostState())
        }
    }

    private fun CaptureActivity.reopen(capture: ExternalCapture<Intent>): NewDownloadState {
        val confirmation = ExternalConfirmation.from(capture, request(capture), capture.stage as CaptureStage.Confirm)
        val reopened = ExternalConfirmationSession(confirmation, work.queue)
        reopened.draft.initialize(reopened.route, capture.sourceHostId, HostState())
        return checkNotNull(reopened.draft.initialized).second
    }

    private fun request(capture: ExternalCapture<Intent>): ExternalDownload {
        val intent = capture.payload
        val url = requireNotNull(intent.dataString)
        return if (intent.action == null) ExternalDownload(url) else checkNotNull(ExternalIntake.fromView(
            url,
            fileName = intent.getStringExtra("com.fluxdown.extra.FILE_NAME"),
            cookie = intent.getStringExtra("Cookie"),
            headersJson = intent.getStringExtra("com.fluxdown.extra.HEADERS"),
        ))
    }

    private fun capture(url: String, stage: CaptureStage = CaptureStage.Queued) =
        ExternalCapture(Intent(Intent.ACTION_VIEW, Uri.parse(url)), "source", stage)

    private fun url(name: String) = "https://example.test/$name.zip"

    private fun unusedSession() = Proxy.newProxyInstance(HostSession::class.java.classLoader, arrayOf(HostSession::class.java)) { _, method, _ ->
        error(method.name)
    } as HostSession

    private companion object {
        val LOCAL_HOST = HostRef.Local("Local")
        val CONFIRM = CaptureStage.Confirm(null, null, null, false)
    }
}
