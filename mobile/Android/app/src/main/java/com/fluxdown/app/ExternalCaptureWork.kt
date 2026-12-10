package com.fluxdown.app

import android.app.Application
import android.content.Intent
import android.net.Uri
import android.os.BadParcelableException
import android.os.Bundle
import android.os.Parcel
import android.util.AtomicFile
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.os.BundleCompat
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import com.fluxdown.app.feature.newtask.DispatchAttempt
import com.fluxdown.app.feature.newtask.DispatchSummary
import com.fluxdown.app.feature.newtask.NewDownloadDraft
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.core.host.CreateTaskRequest
import com.fluxdown.core.host.ImportItem
import java.io.File
import java.io.IOException
import java.util.UUID

private const val LEGACY_DRAFT_ENTRY = "com.fluxdown.capture.DRAFT_ENTRY"

internal sealed interface CaptureStage {
    data object Queued : CaptureStage
    data object Dispatching : CaptureStage
    data object Creating : CaptureStage
    data class ConfirmedWrite(val previous: Confirm) : CaptureStage
    data class Confirm(
        val routingTargetId: String?,
        val targetId: String?,
        val unwritableDir: String?,
        val requiresTargetChoice: Boolean,
        /** The target is a chosen transport, or null for a chosen current host, rather than a suggestion. */
        val destinationConfirmed: Boolean = false,
        val remoteSaveDir: String? = null,
        val localOptions: CreateTaskRequest? = null,
        /** Previously submitted work keeps its own confirmation even after process recreation. */
        val retry: Boolean = false,
    ) : CaptureStage
}

// Identity matters: two separate intents may request the very same URL.
internal class ExternalCapture<T>(val payload: T, val sourceHostId: String, var stage: CaptureStage = CaptureStage.Queued) {
    var draftEntry: UrlEntry? = null
}

internal class ExternalCaptureQueue<T>(private val checkpoint: () -> Unit = {}) {
    private val entries = ArrayList<ExternalCapture<T>>()
    val pending: List<ExternalCapture<T>> get() = entries
    private var warningGeneration by mutableLongStateOf(0L)
    private var shownWarningGeneration by mutableLongStateOf(0L)
    val pendingDeliveryWarning: Long?
        get() = warningGeneration.takeUnless { it == shownWarningGeneration }
    val deliveryWarningPending: Boolean
        get() = pendingDeliveryWarning != null
    // A chunk receipt lists safe retries, but only the final summary distinguishes success from uncertainty.
    var awaitingLocalSummary = false

    suspend fun dispatchSilently(
        capture: ExternalCapture<T>,
        send: suspend () -> DispatchSummary,
        onNotDelivered: () -> CaptureStage.Confirm,
    ) {
        setStage(capture, CaptureStage.Dispatching)
        val summary = send()
        update(deliveryUncertain = summary.uncertain > 0) { pending ->
            if (summary.failures > 0) capture.stage = onNotDelivered().copy(retry = true)
            else pending.remove(capture)
        }
    }

    fun add(capture: ExternalCapture<T>) {
        entries.add(capture)
        checkpoint()
    }

    fun finish(capture: ExternalCapture<T>, deliveryUncertain: Boolean = false) {
        val removed = entries.remove(capture)
        if (deliveryUncertain) warningGeneration++
        if (removed || deliveryUncertain) checkpoint()
    }

    fun setStage(capture: ExternalCapture<T>, stage: CaptureStage) {
        capture.stage = stage
        checkpoint()
    }

    fun update(deliveryUncertain: Boolean = false, change: (MutableList<ExternalCapture<T>>) -> Unit) {
        change(entries)
        if (deliveryUncertain) warningGeneration++
        checkpoint()
    }

    fun showDeliveryWarning(show: () -> Unit) {
        val displayed = pendingDeliveryWarning ?: return
        show()
        shownWarningGeneration = displayed
        checkpoint()
    }

    /** An interrupted Activity-owned write may already have committed; retained confirmations keep running. */
    fun removeInterruptedWrites() {
        var interruptedDispatch = false
        val removed = entries.removeAll {
            when (it.stage) {
                CaptureStage.Dispatching -> {
                    interruptedDispatch = true
                    true
                }
                CaptureStage.Creating -> true
                else -> false
            }
        }
        if (interruptedDispatch) warningGeneration++
        if (removed) checkpoint()
    }
}

/** The sheet and its writes belong to the retained work, not to whichever Activity started them. */
internal class ExternalConfirmationSession(
    val first: ExternalConfirmation,
    private val queue: ExternalCaptureQueue<Intent>,
) {
    private val shown = mutableMapOf(requireNotNull(first.capture) to first.request.url)
    private val submitted = HashMap<String, ExternalCapture<Intent>>()
    val route = first.route()
    private var hasSubmitted = false
    val draft = NewDownloadDraft(
        seed = route,
        restoredEntry = first.capture?.draftEntry,
        onWriteStarted = ::stageSubmission,
        onLocalChunkStarted = ::stageLocalChunk,
        onLocalChunkFinished = ::finishLocalChunk,
        onLocalWriteFinished = ::finishLocalSubmission,
        onDispatchAttempt = ::recordDispatchAttempt,
    )

    private fun stageSubmission(
        entries: List<UrlEntry>,
        targetId: String?,
        destinationConfirmed: Boolean,
        remoteSaveDir: String?,
        localRequests: List<CreateTaskRequest>,
    ) {
        hasSubmitted = true
        val originals = shown.entries.associate { (capture, url) -> url to capture }
        val requestsByUrl = localRequests.associateBy { it.url }
        queue.update { pending ->
            val index = pending.indexOfFirst(shown::containsKey)
            pending.removeAll(shown.keys)
            shown.clear()
            submitted.clear()
            val replacements = entries.map { entry ->
                val capture = originals[entry.url] ?: ExternalCapture(
                    Intent().setData(Uri.parse(entry.url)),
                    requireNotNull(route.sourceHostId),
                    CaptureStage.Confirm(null, null, null, requiresTargetChoice = false),
                )
                capture.draftEntry = entry.takeIf { it.fileName.isNotEmpty() || it.checksum.isNotEmpty() }
                val previous = capture.stage as CaptureStage.Confirm
                capture.stage = previous.copy(
                    targetId = targetId,
                    destinationConfirmed = destinationConfirmed,
                    remoteSaveDir = remoteSaveDir,
                    localOptions = requestsByUrl[entry.url]?.copy(
                        url = "", fileName = "", checksum = "", startPaused = false,
                    ),
                    retry = true,
                )
                shown[capture] = entry.url
                submitted[entry.url] = capture
                capture
            }
            pending.addAll(index.coerceAtLeast(0), replacements)
        }
    }

    private fun stageLocalChunk(items: List<ImportItem>) {
        queue.update {
            queue.awaitingLocalSummary = true
            for (item in items) {
                val capture = submitted.getValue(item.url)
                capture.stage = CaptureStage.ConfirmedWrite(capture.stage as CaptureStage.Confirm)
            }
        }
    }

    private fun finishLocalChunk(items: List<ImportItem>, retry: Set<String>) {
        queue.update { pending ->
            for (item in items) {
                val capture = submitted.getValue(item.url)
                if (item.url in retry) {
                    capture.stage = (capture.stage as CaptureStage.ConfirmedWrite).previous
                } else {
                    submitted.remove(item.url)
                    shown.remove(capture)
                    pending.remove(capture)
                }
            }
        }
    }

    private fun recordDispatchAttempt(entry: UrlEntry, attempt: DispatchAttempt) {
        val capture = submitted.getValue(entry.url)
        when (attempt) {
            DispatchAttempt.Started ->
                queue.setStage(capture, CaptureStage.ConfirmedWrite(capture.stage as CaptureStage.Confirm))
            DispatchAttempt.NotDelivered ->
                queue.setStage(capture, (capture.stage as CaptureStage.ConfirmedWrite).previous)
            DispatchAttempt.Finished, DispatchAttempt.DeliveryUncertain -> {
                submitted.remove(entry.url)
                shown.remove(capture)
                queue.finish(capture, deliveryUncertain = attempt == DispatchAttempt.DeliveryUncertain)
            }
        }
    }

    private fun finishLocalSubmission(retry: Set<String>, deliveryUncertain: Boolean) {
        queue.update(deliveryUncertain) { pending ->
            queue.awaitingLocalSummary = false
            shown.entries.removeAll { (capture, url) ->
                if (url in retry) {
                    (capture.stage as? CaptureStage.ConfirmedWrite)?.let { capture.stage = it.previous }
                    false
                } else {
                    pending.remove(capture)
                    true
                }
            }
        }
        submitted.clear()
    }

    fun append(confirmation: ExternalConfirmation) {
        shown[requireNotNull(confirmation.capture)] = confirmation.request.url
        draft.appendExternal(confirmation.route())
    }

    fun canAppend(url: String): Boolean =
        !hasSubmitted && url !in shown.values && draft.initialized?.second?.canAppendExternal(url) != false

    fun owns(capture: ExternalCapture<Intent>): Boolean = capture in shown

    fun dismiss() {
        queue.update { pending -> pending.removeAll(shown.keys) }
    }
}

/** Live state wins over the saved snapshot when the Activity is replaced within the same process. */
internal class ExternalCaptureWork(application: Application) : AndroidViewModel(application) {
    private var key = UUID.randomUUID().toString()
    private var snapshot: AtomicFile? = null
    val queue = ExternalCaptureQueue<Intent>(::checkpoint)
    var confirmation by mutableStateOf<ExternalConfirmationSession?>(null)
    private var initialized = false

    fun attach(owner: ComponentActivity, restoring: Boolean, launch: () -> Unit) {
        val registry = owner.savedStateRegistry
        val saved = registry.consumeRestoredStateForKey(SNAPSHOT_KEY)
        initialize(saved, restoring, launch)
        queue.removeInterruptedWrites()
        registry.registerSavedStateProvider(SNAPSHOT_KEY) { Bundle().also(::save) }
        owner.lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onResume(owner: LifecycleOwner) {
                if (!queue.deliveryWarningPending) discardSnapshot()
            }
        })
    }

    fun forEachUnpresented(action: (ExternalCapture<Intent>) -> Unit) {
        val active = confirmation
        for (capture in queue.pending) if (active?.owns(capture) != true) action(capture)
    }

    fun showDeliveryWarning(show: () -> Unit) {
        queue.showDeliveryWarning(show)
        if (!queue.deliveryWarningPending) discardSnapshot()
    }

    private fun initialize(saved: Bundle?, restoring: Boolean, launch: () -> Unit) {
        if (initialized) return
        initialized = true
        if (!restoring) {
            launch()
            return
        }
        val id = saved?.getString(SNAPSHOT_KEY)?.let { runCatching { UUID.fromString(it).toString() }.getOrNull() }
            ?: return
        val file = snapshotFile(id)
        val state = try {
            val bytes = file.readFully()
            val parcel = Parcel.obtain()
            try {
                parcel.unmarshall(bytes, 0, bytes.size)
                parcel.setDataPosition(0)
                parcel.readBundle(Intent::class.java.classLoader)
            } finally {
                parcel.recycle()
            }
        } catch (e: IOException) {
            Log.w("FluxExternal", "Could not restore capture snapshot", e)
            null
        } catch (e: BadParcelableException) {
            Log.w("FluxExternal", "Invalid capture snapshot", e)
            null
        } ?: run {
            file.delete()
            return
        }
        for (entry in BundleCompat.getParcelableArrayList(state, "captures", Bundle::class.java).orEmpty()) {
            val intent = BundleCompat.getParcelable(entry, "intent", Intent::class.java) ?: continue
            val source = entry.getString("source") ?: continue
            val stage = if (entry.getBoolean("confirm")) CaptureStage.Confirm(
                entry.getString("routingTarget"), entry.getString("target"),
                entry.getString("unwritableDir"), entry.getBoolean("chooseTarget"),
                entry.getBoolean("destinationConfirmed"),
                entry.getString("remoteSaveDir"),
                entry.getBundle("localOptions")?.toLocalOptions(),
                entry.getBoolean("retry"),
            ) else CaptureStage.Queued
            // Old snapshots embedded a batch script in the Intent. Its options cannot be
            // distinguished from embedded line breaks in a browser filename; keep only the capture.
            intent.removeExtra(LEGACY_DRAFT_ENTRY)
            queue.add(ExternalCapture(intent, source, stage).apply {
                draftEntry = entry.getBundle("draftEntry")?.let { row ->
                    row.getString("url")?.let { UrlEntry(it, row.getString("fileName").orEmpty(), row.getString("checksum").orEmpty()) }
                }
            })
        }
        queue.update(deliveryUncertain = state.getBoolean("deliveryWarningPending") || state.getBoolean("interruptedDispatch")) {}
        key = id
        snapshot = file
    }

    private fun save(out: Bundle) {
        if (snapshot == null) snapshot = snapshotFile(key)
        checkpoint()
        if (snapshot != null) out.putString(SNAPSHOT_KEY, key)
    }

    private fun discardSnapshot() {
        snapshot?.delete()
        snapshot = null
    }

    private fun checkpoint() {
        val file = snapshot ?: return
        val captures = ArrayList<Bundle>()
        var interruptedDispatch = queue.awaitingLocalSummary
        for (capture in queue.pending) {
            val stage = capture.stage
            when (stage) {
                CaptureStage.Dispatching -> interruptedDispatch = true
                CaptureStage.Creating -> Unit
                is CaptureStage.ConfirmedWrite -> interruptedDispatch = true
                CaptureStage.Queued, is CaptureStage.Confirm -> {
                    val entry = Bundle().apply {
                        putParcelable("intent", capture.payload)
                        putString("source", capture.sourceHostId)
                    }
                    if (stage is CaptureStage.Confirm) {
                        entry.putBoolean("confirm", true)
                        entry.putString("routingTarget", stage.routingTargetId)
                        entry.putString("target", stage.targetId)
                        entry.putString("unwritableDir", stage.unwritableDir)
                        entry.putBoolean("chooseTarget", stage.requiresTargetChoice)
                        entry.putBoolean("destinationConfirmed", stage.destinationConfirmed)
                        entry.putString("remoteSaveDir", stage.remoteSaveDir)
                        stage.localOptions?.let { entry.putBundle("localOptions", it.toSnapshot()) }
                        entry.putBoolean("retry", stage.retry)
                        capture.draftEntry?.let { row ->
                            entry.putBundle("draftEntry", Bundle().apply {
                                putString("url", row.url)
                                putString("fileName", row.fileName)
                                putString("checksum", row.checksum)
                            })
                        }
                    }
                    captures.add(entry)
                }
            }
        }
        // Keep browser headers/cookies and the unbounded queue out of the Activity's Binder transaction.
        val parcel = Parcel.obtain()
        try {
            parcel.writeBundle(Bundle().apply {
                putParcelableArrayList("captures", captures)
                putBoolean("interruptedDispatch", interruptedDispatch)
                putBoolean("deliveryWarningPending", queue.deliveryWarningPending)
            })
            val bytes = parcel.marshall()
            val output = file.startWrite()
            try {
                output.write(bytes)
                file.finishWrite(output)
            } catch (e: IOException) {
                file.failWrite(output)
                throw e
            }
        } catch (e: IOException) {
            // A stale snapshot must not resurrect a capture that has since started a write.
            discardSnapshot()
            Log.w("FluxExternal", "Could not save capture snapshot", e)
        } finally {
            parcel.recycle()
        }
    }

    override fun onCleared() = discardSnapshot()

    private fun snapshotFile(id: String) = AtomicFile(File(getApplication<Application>().cacheDir, "external-captures-$id"))

    private companion object {
        const val SNAPSHOT_KEY = "externalCaptureSnapshot"
    }
}

private fun CreateTaskRequest.toSnapshot() = Bundle().apply {
    putString("saveDir", saveDir)
    putString("offeredSaveDir", offeredSaveDir)
    putString("queueId", queueId)
    putInt("segments", segments)
    putString("cookies", cookies)
    putString("referrer", referrer)
    putString("userAgent", userAgent)
    putString("proxyUrl", proxyUrl)
    putBoolean("ignoreTlsErrors", ignoreTlsErrors)
    putBundle("headers", Bundle().apply { for ((name, value) in headers) putString(name, value) })
    putString("httpUser", httpUser)
    putString("httpPassword", httpPassword)
    putBoolean("saveSiteAuth", saveSiteAuth)
}

private fun Bundle.toLocalOptions() = CreateTaskRequest(
    url = "",
    saveDir = getString("saveDir").orEmpty(),
    offeredSaveDir = getString("offeredSaveDir"),
    queueId = getString("queueId").orEmpty(),
    segments = getInt("segments"),
    cookies = getString("cookies").orEmpty(),
    referrer = getString("referrer").orEmpty(),
    userAgent = getString("userAgent").orEmpty(),
    proxyUrl = getString("proxyUrl").orEmpty(),
    ignoreTlsErrors = getBoolean("ignoreTlsErrors"),
    headers = getBundle("headers")?.let { headers -> headers.keySet().associateWith { headers.getString(it).orEmpty() } }.orEmpty(),
    httpUser = getString("httpUser").orEmpty(),
    httpPassword = getString("httpPassword").orEmpty(),
    saveSiteAuth = getBoolean("saveSiteAuth"),
)
