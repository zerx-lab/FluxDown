package com.fluxdown.app

import android.content.Intent
import android.os.Bundle
import androidx.core.os.BundleCompat
import androidx.core.os.bundleOf
import androidx.lifecycle.ViewModel
import com.fluxdown.app.feature.newtask.DispatchSummary

internal sealed interface CaptureStage {
    data object Queued : CaptureStage
    data object Dispatching : CaptureStage
    data object Creating : CaptureStage
    data class Confirm(
        val routingTargetId: String?,
        val targetId: String?,
        val unwritableDir: String?,
        val requiresTargetChoice: Boolean,
    ) : CaptureStage
}

// Identity matters: two separate intents may request the very same URL.
internal class ExternalCapture<T>(val payload: T, val sourceHostId: String, var stage: CaptureStage = CaptureStage.Queued)

internal class ExternalCaptureQueue<T> {
    private val entries = ArrayList<ExternalCapture<T>>()
    val pending: List<ExternalCapture<T>> get() = entries

    suspend fun dispatchSilently(
        capture: ExternalCapture<T>,
        send: suspend () -> DispatchSummary,
        onNotDelivered: () -> CaptureStage.Confirm,
    ): Boolean {
        capture.stage = CaptureStage.Dispatching
        val summary = send()
        if (summary.failures > 0) capture.stage = onNotDelivered()
        else finish(capture)
        return summary.uncertain > 0
    }

    fun add(capture: ExternalCapture<T>) { entries.add(capture) }
    fun finish(capture: ExternalCapture<T>) { entries.remove(capture) }

    /** An interrupted write may already have committed; only queued work and confirmations are safe to resume. */
    fun removeInterruptedWrites(): Boolean {
        var interruptedDispatch = false
        entries.removeAll {
            when (it.stage) {
                CaptureStage.Dispatching -> {
                    interruptedDispatch = true
                    true
                }
                CaptureStage.Creating -> true
                else -> false
            }
        }
        return interruptedDispatch
    }
}

/** Live state wins over the saved snapshot when the Activity is replaced within the same process. */
internal class ExternalCaptureWork : ViewModel() {
    val queue = ExternalCaptureQueue<Intent>()
    var initialized = false
        private set

    fun initialize(saved: Bundle?, launch: () -> Unit) {
        if (initialized) return
        initialized = true
        if (saved == null) {
            launch()
            return
        }
        for (entry in BundleCompat.getParcelableArrayList(saved, "captures", Bundle::class.java).orEmpty()) {
            val intent = BundleCompat.getParcelable(entry, "intent", Intent::class.java) ?: continue
            val source = entry.getString("source") ?: continue
            val stage = when (entry.getString("stage")) {
                "queued" -> CaptureStage.Queued
                "dispatching" -> CaptureStage.Dispatching
                "creating" -> CaptureStage.Creating
                "confirm" -> CaptureStage.Confirm(
                    entry.getString("routingTarget"), entry.getString("target"),
                    entry.getString("unwritableDir"), entry.getBoolean("chooseTarget"),
                )
                else -> continue
            }
            queue.add(ExternalCapture(intent, source, stage))
        }
    }

    fun save(out: Bundle) {
        val captures = queue.pending.mapTo(ArrayList(queue.pending.size)) { capture ->
            val entry = bundleOf("intent" to capture.payload, "source" to capture.sourceHostId)
            val stage = when (val state = capture.stage) {
                CaptureStage.Queued -> "queued"
                CaptureStage.Dispatching -> "dispatching"
                CaptureStage.Creating -> "creating"
                is CaptureStage.Confirm -> {
                    entry.putString("routingTarget", state.routingTargetId)
                    entry.putString("target", state.targetId)
                    entry.putString("unwritableDir", state.unwritableDir)
                    entry.putBoolean("chooseTarget", state.requiresTargetChoice)
                    "confirm"
                }
            }
            entry.putString("stage", stage)
            entry
        }
        out.putParcelableArrayList("captures", captures)
    }
}
