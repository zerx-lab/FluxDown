package com.fluxdown.app

import android.app.Application
import android.content.Intent
import android.os.BadParcelableException
import android.os.Bundle
import android.os.Parcel
import android.util.AtomicFile
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.os.BundleCompat
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import com.fluxdown.app.feature.newtask.DispatchSummary
import com.fluxdown.app.feature.newtask.NewDownloadDraft
import java.io.File
import java.io.IOException
import java.util.UUID

internal sealed interface CaptureStage {
    data object Queued : CaptureStage
    data object Dispatching : CaptureStage
    data object Creating : CaptureStage
    data class ConfirmedWrite(val previous: Confirm, val remote: Boolean) : CaptureStage
    data class Confirm(
        val routingTargetId: String?,
        val targetId: String?,
        val unwritableDir: String?,
        val requiresTargetChoice: Boolean,
    ) : CaptureStage
}

// Identity matters: two separate intents may request the very same URL.
internal class ExternalCapture<T>(val payload: T, val sourceHostId: String, var stage: CaptureStage = CaptureStage.Queued)

internal class ExternalCaptureQueue<T>(private val checkpoint: () -> Unit = {}) {
    private val entries = ArrayList<ExternalCapture<T>>()
    val pending: List<ExternalCapture<T>> get() = entries

    suspend fun dispatchSilently(
        capture: ExternalCapture<T>,
        send: suspend () -> DispatchSummary,
        onNotDelivered: () -> CaptureStage.Confirm,
    ): Boolean {
        setStage(capture, CaptureStage.Dispatching)
        val summary = send()
        if (summary.failures > 0) setStage(capture, onNotDelivered())
        else finish(capture)
        return summary.uncertain > 0
    }

    fun add(capture: ExternalCapture<T>) {
        entries.add(capture)
        checkpoint()
    }

    fun finish(capture: ExternalCapture<T>) {
        if (entries.remove(capture)) checkpoint()
    }

    fun setStage(capture: ExternalCapture<T>, stage: CaptureStage) {
        capture.stage = stage
        checkpoint()
    }

    fun update(change: (MutableList<ExternalCapture<T>>) -> Unit) {
        change(entries)
        checkpoint()
    }

    /** An interrupted write may already have committed; only queued work and confirmations are safe to resume. */
    fun removeInterruptedWrites(): Boolean {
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
        if (removed) checkpoint()
        return interruptedDispatch
    }
}

/** The sheet and its writes belong to the retained work, not to whichever Activity started them. */
internal class ExternalConfirmationSession(
    first: ExternalConfirmation,
    private val queue: ExternalCaptureQueue<Intent>,
) {
    private val shown = mutableMapOf(requireNotNull(first.capture) to first.request.url)
    var route = first.route()
        private set
    val draft = NewDownloadDraft(
        seed = route,
        onWriteStarted = { remote ->
            queue.update {
                for (capture in shown.keys) {
                    capture.stage = CaptureStage.ConfirmedWrite(capture.stage as CaptureStage.Confirm, remote)
                }
            }
        },
        onWriteFinished = { retry ->
            queue.update { pending ->
                shown.entries.removeAll { (capture, url) ->
                    if (url in retry) {
                        capture.stage = (capture.stage as CaptureStage.ConfirmedWrite).previous
                        false
                    } else {
                        pending.remove(capture)
                        true
                    }
                }
            }
        },
    )

    fun append(confirmation: ExternalConfirmation) {
        shown[requireNotNull(confirmation.capture)] = confirmation.request.url
        draft.appendExternal(confirmation.request)
        route = confirmation.route()
    }

    fun owns(capture: ExternalCapture<Intent>): Boolean = capture in shown

    fun dismiss() {
        queue.update { pending -> pending.removeAll(shown.keys) }
    }
}

/** Live state wins over the saved snapshot when the Activity is replaced within the same process. */
internal class ExternalCaptureWork(application: Application) : AndroidViewModel(application) {
    private val key = UUID.randomUUID().toString()
    private val snapshot by lazy { snapshotFile(key) }
    private var hasSnapshot = false
    val queue = ExternalCaptureQueue<Intent>(::checkpoint)
    var confirmation by mutableStateOf<ExternalConfirmationSession?>(null)
    private var initialized = false

    fun attach(owner: ComponentActivity, restoring: Boolean, launch: () -> Unit): Boolean {
        val registry = owner.savedStateRegistry
        val saved = registry.consumeRestoredStateForKey(SNAPSHOT_KEY)
        val interrupted = initialize(saved, restoring, launch)
        registry.registerSavedStateProvider(SNAPSHOT_KEY) { Bundle().also(::save) }
        owner.lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onResume(owner: LifecycleOwner) = resumed()
        })
        return queue.removeInterruptedWrites() || interrupted
    }

    fun forEachUnpresented(action: (ExternalCapture<Intent>) -> Unit) {
        val active = confirmation
        for (capture in queue.pending) if (active?.owns(capture) != true) action(capture)
    }

    private fun initialize(saved: Bundle?, restoring: Boolean, launch: () -> Unit): Boolean {
        if (initialized) return false
        initialized = true
        if (!restoring) {
            launch()
            return false
        }
        val id = saved?.getString(SNAPSHOT_KEY)?.let { runCatching { UUID.fromString(it).toString() }.getOrNull() }
            ?: return false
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
        } finally {
            file.delete()
        } ?: return false
        for (entry in BundleCompat.getParcelableArrayList(state, "captures", Bundle::class.java).orEmpty()) {
            val intent = BundleCompat.getParcelable(entry, "intent", Intent::class.java) ?: continue
            val source = entry.getString("source") ?: continue
            val stage = if (entry.getBoolean("confirm")) CaptureStage.Confirm(
                entry.getString("routingTarget"), entry.getString("target"),
                entry.getString("unwritableDir"), entry.getBoolean("chooseTarget"),
            ) else CaptureStage.Queued
            queue.add(ExternalCapture(intent, source, stage))
        }
        return state.getBoolean("interruptedDispatch")
    }

    private fun save(out: Bundle) {
        hasSnapshot = true
        checkpoint()
        if (hasSnapshot) out.putString(SNAPSHOT_KEY, key)
    }

    private fun resumed() {
        // Android needs a checkpoint only while stopped; the next save replaces it.
        if (hasSnapshot) snapshot.delete()
        hasSnapshot = false
    }

    private fun checkpoint() {
        if (!hasSnapshot) return
        val captures = ArrayList<Bundle>()
        var interruptedDispatch = false
        for (capture in queue.pending) {
            val stage = capture.stage
            when (stage) {
                CaptureStage.Dispatching -> interruptedDispatch = true
                CaptureStage.Creating -> Unit
                is CaptureStage.ConfirmedWrite -> interruptedDispatch = interruptedDispatch || stage.remote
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
            })
            val bytes = parcel.marshall()
            val output = snapshot.startWrite()
            try {
                output.write(bytes)
                snapshot.finishWrite(output)
            } catch (e: IOException) {
                snapshot.failWrite(output)
                throw e
            }
        } catch (e: IOException) {
            // A stale snapshot must not resurrect a capture that has since started a write.
            snapshot.delete()
            hasSnapshot = false
            Log.w("FluxExternal", "Could not save capture snapshot", e)
        } finally {
            parcel.recycle()
        }
    }

    override fun onCleared() = resumed()

    private fun snapshotFile(id: String) = AtomicFile(File(getApplication<Application>().cacheDir, "external-captures-$id"))

    private companion object {
        const val SNAPSHOT_KEY = "externalCaptureSnapshot"
    }
}
