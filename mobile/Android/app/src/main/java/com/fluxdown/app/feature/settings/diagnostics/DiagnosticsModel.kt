package com.fluxdown.app.feature.settings.diagnostics

import android.content.Context
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.fluxdown.app.AppContainer
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.model.Queue
import com.fluxdown.core.protocol.RecheckResult
import com.fluxdown.core.protocol.diagnosticQueues
import com.fluxdown.core.protocol.DiagnosticRecheck
import com.fluxdown.core.protocol.DiagnosticQueueWatch
import com.fluxdown.core.protocol.jsonObject
import com.fluxdown.core.protocol.DaemonDiagnosticsDescribe
import com.fluxdown.core.protocol.DiagnosticCheckDto
import com.fluxdown.core.protocol.DiagnosticsLogic
import com.fluxdown.core.protocol.DiagnosticsReportDto
import com.fluxdown.core.protocol.DownloadCheck
import com.fluxdown.core.protocol.DownloadContext
import com.fluxdown.core.protocol.DownloadPlan
import com.fluxdown.core.protocol.DownloadReport
import com.fluxdown.core.protocol.HostMethod
import com.fluxdown.core.protocol.JsonValue
import com.fluxdown.core.protocol.MobileCheck
import com.fluxdown.core.protocol.MobileChecks
import com.fluxdown.core.protocol.callJson
import com.fluxdown.core.protocol.callUnit
import com.fluxdown.core.protocol.jsonObjectOmitNulls
import com.fluxdown.core.store.Connection
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

internal class HostReport(
    val report: DiagnosticsReportDto,
    val checks: List<DiagnosticCheckDto>,
    val env: DaemonDiagnosticsDescribe?,
)

internal class DiagnosticPrompt(val title: String, val message: String, val confirm: () -> Unit)

internal class DiagnosticFailure(val notice: Int, val retireReport: Boolean = false)

internal fun diagnosticFailure(
    error: HostException,
    taskId: String?,
    planning: DownloadCheck? = null,
): DiagnosticFailure = when (error.code) {
    HostErrorCode.Conflict -> DiagnosticFailure(R.string.androidDiagExpired, retireReport = true)
    HostErrorCode.NotFound -> DiagnosticFailure(
        if (taskId != null) R.string.androidDiagMissing else R.string.androidDiagFailed, retireReport = true,
    )
    HostErrorCode.Unauthorized -> DiagnosticFailure(R.string.androidDiagOffline, retireReport = true)
    HostErrorCode.Unavailable -> when {
        planning == DownloadCheck.Directory && error.reason == "saveDirUnavailable" ->
            DiagnosticFailure(R.string.diagDirectoryUnavailable, retireReport = true)
        error.retryable -> DiagnosticFailure(R.string.androidDiagOffline)
        else -> DiagnosticFailure(R.string.androidDiagExpired, retireReport = true)
    }
    HostErrorCode.Unsupported -> DiagnosticFailure(R.string.androidDiagLegacy)
    else -> DiagnosticFailure(R.string.androidDiagFailed)
}

/** Page work is replaceable; releasing the original session's ticket is not. Main dispatcher only. */
internal class DiagnosticOperations(private val current: () -> Boolean) {
    private var generation = 0L
    private var job: Job? = null
    var busy by mutableStateOf(false)
        private set
    var notice by mutableStateOf<Int?>(null)

    fun perform(scope: CoroutineScope, onFailure: (HostException) -> Unit, block: suspend () -> Unit) {
        if (busy || !current()) return
        val issued = ++generation
        busy = true
        notice = null
        job = scope.launch {
            try {
                if (issued == generation && current()) block()
            } catch (e: HostException) {
                if (issued == generation && current()) onFailure(e)
            } finally {
                if (issued == generation) busy = false
            }
        }
    }

    fun stop() {
        generation++
        job?.cancel()
        job = null
        busy = false
    }

    fun revoke(
        appScope: CoroutineScope,
        owner: HostSession,
        session: () -> HostSession,
        pending: DownloadPlan,
        log: (HostErrorCode) -> Unit,
    ) {
        val issued = generation
        appScope.launch {
            // adopt() closes the old UniFFI handle; never send its ticket to a replacement.
            if (session() !== owner) return@launch
            try {
                owner.callUnit(HostMethod.agentDownloadDiagnosticsCancel, pending.params())
            } catch (e: HostException) {
                log(e.code)
                if (issued == generation && current()) notice = R.string.androidDiagFailed
            }
        }
    }
}

/** One page/scope generation. All RPCs, including cancellation, use the original session. */
@Stable
internal class DiagnosticsModel(
    private val context: Context,
    private val container: AppContainer,
    private val owner: HostSession,
    private val scope: CoroutineScope,
    private val taskId: String?,
    private val queues: DiagnosticQueueWatch,
    stillBound: () -> Boolean,
) {
    private var disposed = false
    private val current = { !disposed && stillBound() }
    private val operations = DiagnosticOperations(current)
    var observation by mutableStateOf<DownloadObservation?>(null)
        private set
    val report get() = observation?.report
    var collectedAt by mutableStateOf<Long?>(null)
        private set
    var notice: Int?
        get() = operations.notice
        private set(value) { operations.notice = value }
    val busy get() = operations.busy
    var plan by mutableStateOf<DownloadPlan?>(null)
        private set
    var prompt by mutableStateOf<DiagnosticPrompt?>(null)
    var preview by mutableStateOf(false)
    var queueReport by mutableStateOf<DownloadReport?>(null)
    private val recheck = DiagnosticRecheck()
    var device by mutableStateOf<List<MobileCheck>?>(null)
        private set
    var host by mutableStateOf<HostReport?>(null)
        private set
    var isRunning by mutableStateOf(false)
        private set
    var repairingTag by mutableStateOf<String?>(null)
        private set
    var lastRunAtMs by mutableStateOf<Long?>(null)
        private set
    val hasRun get() = host != null
    val issueCount get() = MobileChecks.issueCount(device.orEmpty()) + (host?.let { DiagnosticsLogic.issueCount(it.checks) } ?: 0)
    val isBusy get() = busy || plan != null || prompt != null

    private fun perform(planning: DownloadCheck? = null, block: suspend () -> Unit) {
        operations.perform(scope, { e ->
            val failure = diagnosticFailure(e, taskId, planning)
            notice = failure.notice
            if (failure.retireReport) {
                retireReport()
                host = null
            }
        }) {
            preview = false
            block()
        }
    }

    fun refresh() {
        if (!isBusy) perform { snapshot() }
    }

    private fun retireReport() {
        observation = null
        collectedAt = null
        queueReport = null
        preview = false
    }

    fun canDispatch(source: DownloadReport, bound: DownloadContext, action: String): Boolean =
        current() && !isBusy && report === source && container.store.state.value.guideAction(bound, action) == action

    private suspend fun snapshot() {
        retireReport()
        queues.beginReport()
        val result = owner.callJson(HostMethod.agentDownloadDiagnosticsSnapshot, jsonObjectOmitNulls("taskId" to taskId))
        accept(result, null)
    }

    private fun accept(result: JsonValue, performed: DownloadPlan?) {
        if (!current()) return
        val receivedAt = SystemClock.elapsedRealtime()
        val next = DownloadReport.decode(result, taskId) { context.stringByKey("downloadDiag_$it") != null }
            ?: throw HostException(HostErrorCode.Internal)
        queues.observe(next)
        observation = DownloadObservation(next, result, taskId != null, receivedAt)
        collectedAt = System.currentTimeMillis()
        notice = when (recheck.observe(next, performed)) {
            RecheckResult.Persists -> R.string.diagPcStill
            RecheckResult.Inconclusive -> R.string.diagPcUnverified
            RecheckResult.Resolved -> R.string.diagPcResolved
            null -> null
        }
    }

    fun startQueue(source: DownloadReport, bound: DownloadContext, queue: Queue) {
        if (!canDispatch(source, bound, "queue") || queue.isRunning) return
        perform {
            val state = container.store.state.value
            if (report !== source || state.guideAction(bound, "queue") == null || state.diagnosticQueues(taskId).singleOrNull() != queue) return@perform
            owner.callUnit(HostMethod.daemonQueueStart, jsonObject("queueId" to queue.queueId))
            if (current()) snapshot()
        }
    }

    fun prepare(source: DownloadReport, check: DownloadCheck) {
        if (source !== report || isBusy || check !in source.checks) return
        perform(planning = check) {
            val response = owner.callJson(HostMethod.agentDownloadDiagnosticsPlan, check.plan(source.id))
            val pending = DownloadPlan.decode(response, check) ?: throw HostException(HostErrorCode.Internal)
            if (current() && source === report) plan = pending else cancelTicket(pending)
        }
    }

    fun run(pending: DownloadPlan) {
        if (pending !== plan || busy) return
        perform {
            retireReport()
            queues.beginReport()
            try {
                val result = owner.callJson(HostMethod.agentDownloadDiagnosticsRun, pending.params())
                if (pending === plan) accept(result, pending)
            } catch (cancelled: CancellationException) {
                if (pending === plan) cancelTicket(pending)
                throw cancelled
            } finally {
                if (pending === plan) plan = null
            }
        }
    }

    fun cancel(expired: Boolean = false) {
        val pending = plan ?: return
        plan = null
        operations.stop()
        retireReport()
        notice = if (expired) R.string.androidDiagExpired else R.string.androidDiagCanceled
        cancelTicket(pending)
    }

    fun dispose() {
        disposed = true
        if (plan != null) cancel() else operations.stop()
    }

    private fun cancelTicket(pending: DownloadPlan) {
        operations.revoke(container.appScope, owner, { container.session }, pending) { code ->
            Log.i("FluxDiagnostics", "ticket cancellation unavailable: $code")
        }
    }

    fun runEnvironment() = perform {
        isRunning = true
        host = null
        try {
            val checks = MobileCheckRunner.run(context, container) { context.str(R.string.androidDiagOffline) }
            if (!current()) return@perform
            device = checks
            if (container.store.state.value.connection != Connection.Live) return@perform
            val result = DiagnosticsReportDto.fromJson(owner.callJson(HostMethod.agentDiagnosticsRun))
            if (!current()) return@perform
            val env = try {
                DaemonDiagnosticsDescribe.fromJson(owner.callJson(HostMethod.daemonDiagnosticsDescribe))
            } catch (e: HostException) {
                if (e.code == HostErrorCode.Unauthorized) throw e
                null
            }
            if (!current()) return@perform
            host = HostReport(result, DiagnosticsLogic.visibleChecks(result.checks), env)
            lastRunAtMs = System.currentTimeMillis()
            if (!host?.checks.isNullOrEmpty()) {
                DiagnosticsSummary.record(container.host, container.store.state.value.snapshotGeneration, issueCount)
            }
        } finally {
            isRunning = false
        }
    }

    fun repair(check: DiagnosticCheckDto, tag: String) {
        if (host?.checks?.none { it === check } != false) return
        val action = DiagnosticsLogic.repair(check) { context.stringByKey(it) != null } ?: return
        perform {
            repairingTag = tag
            try {
                owner.callUnit(HostMethod.agentDiagnosticsRepair, action.toJson())
                if (current()) {
                    host = null
                    notice = R.string.androidDiagRecheck
                }
            } finally {
                repairingTag = null
            }
        }
    }

    fun counts(env: DaemonDiagnosticsDescribe): String =
        context.str(R.string.mobileDiagEnvCounts, "tasks" to env.tasks, "queues" to env.queues, "groups" to env.groups)
}
