package com.fluxdown.app.feature.settings.diagnostics

import android.content.Context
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
import com.fluxdown.core.protocol.jsonObject
import com.fluxdown.core.protocol.DaemonDiagnosticsDescribe
import com.fluxdown.core.protocol.DiagnosticCheckDto
import com.fluxdown.core.protocol.DiagnosticsLogic
import com.fluxdown.core.protocol.DiagnosticsReportDto
import com.fluxdown.core.protocol.DownloadCheck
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

internal fun diagnosticFailure(error: HostException, taskId: String?): DiagnosticFailure = when (error.code) {
    HostErrorCode.Conflict -> DiagnosticFailure(R.string.androidDiagExpired, retireReport = true)
    HostErrorCode.NotFound -> DiagnosticFailure(
        if (taskId != null) R.string.androidDiagMissing else R.string.androidDiagFailed, retireReport = true,
    )
    HostErrorCode.Unauthorized -> DiagnosticFailure(R.string.androidDiagOffline, retireReport = true)
    HostErrorCode.Unavailable -> if (error.retryable) {
        DiagnosticFailure(R.string.androidDiagOffline)
    } else {
        DiagnosticFailure(R.string.androidDiagExpired, retireReport = true)
    }
    HostErrorCode.Unsupported -> DiagnosticFailure(R.string.androidDiagLegacy)
    else -> DiagnosticFailure(R.string.androidDiagFailed)
}

/** One page/scope generation. All RPCs, including cancellation, use the original session. */
@Stable
internal class DiagnosticsModel(
    private val context: Context,
    private val container: AppContainer,
    private val owner: HostSession,
    private val scope: CoroutineScope,
    private val taskId: String?,
    private val current: () -> Boolean,
) {
    var report by mutableStateOf<DownloadReport?>(null)
        private set
    var collectedAt by mutableStateOf<Long?>(null)
        private set
    var notice by mutableStateOf<Int?>(null)
        private set
    var busy by mutableStateOf(false)
        private set
    var plan by mutableStateOf<DownloadPlan?>(null)
        private set
    var prompt by mutableStateOf<DiagnosticPrompt?>(null)
    var preview by mutableStateOf(false)
    var showQueues by mutableStateOf(false)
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
    private var job: Job? = null

    private fun perform(block: suspend () -> Unit) {
        if (busy || !current()) return
        busy = true
        notice = null
        preview = false
        job = scope.launch {
            try {
                if (current()) block()
            } catch (e: HostException) {
                if (current()) {
                    val failure = diagnosticFailure(e, taskId)
                    notice = failure.notice
                    if (failure.retireReport) {
                        report = null
                        collectedAt = null
                        host = null
                    }
                }
            } finally {
                busy = false
            }
        }
    }

    fun refresh() {
        if (!isBusy) perform { snapshot() }
    }

    private suspend fun snapshot() {
        report = null
        val result = owner.callJson(HostMethod.agentDownloadDiagnosticsSnapshot, jsonObjectOmitNulls("taskId" to taskId))
        accept(result, null)
    }

    private fun accept(result: JsonValue, performed: DownloadPlan?) {
        if (!current()) return
        val next = DownloadReport.decode(result, taskId) { context.stringByKey("downloadDiag_$it") != null }
            ?: throw HostException(HostErrorCode.Internal)
        report = next
        collectedAt = System.currentTimeMillis()
        notice = when (recheck.observe(next, performed)) {
            RecheckResult.Persists -> R.string.androidDiagPersists
            RecheckResult.Inconclusive -> R.string.downloadDiagUnknown
            RecheckResult.Resolved -> R.string.androidDiagResolved
            null -> null
        }
    }

    fun startQueue(queue: Queue) {
        if (queue.isRunning || queue !in container.store.state.value.diagnosticQueues(taskId)) return
        perform {
            owner.callUnit(HostMethod.daemonQueueStart, jsonObject("queueId" to queue.queueId))
            if (current()) snapshot()
        }
    }

    fun prepare(check: DownloadCheck) {
        val source = report ?: return
        if (isBusy || check !in source.checks) return
        perform {
            val response = owner.callJson(HostMethod.agentDownloadDiagnosticsPlan, check.plan(source.id))
            val pending = DownloadPlan.decode(response, check) ?: throw HostException(HostErrorCode.Internal)
            if (current() && source === report) plan = pending else cancelTicket(pending)
        }
    }

    fun run(pending: DownloadPlan) {
        if (pending !== plan || busy) return
        perform {
            try {
                val result = owner.callJson(HostMethod.agentDownloadDiagnosticsRun, pending.params())
                if (pending === plan) accept(result, pending)
            } catch (cancelled: CancellationException) {
                if (pending === plan) cancelTicket(pending)
                throw cancelled
            } finally {
                plan = null
            }
        }
    }

    fun cancel(expired: Boolean = false) {
        val pending = plan ?: return
        plan = null
        job?.cancel()
        notice = if (expired) R.string.androidDiagExpired else R.string.androidDiagCanceled
        cancelTicket(pending)
    }

    private fun cancelTicket(pending: DownloadPlan) {
        // Outlive disposal only to revoke this exact ticket. Never look up the replacement session.
        container.appScope.launch {
            // A replaced UniFFI handle has already been disconnected and destroyed by adopt().
            if (container.session !== owner) return@launch
            try {
                owner.callUnit(HostMethod.agentDownloadDiagnosticsCancel, pending.params())
            } catch (e: HostException) {
                Log.i("FluxDiagnostics", "ticket cancellation unavailable: ${e.code}")
                if (current()) notice = R.string.androidDiagFailed
            }
        }
    }

    fun retry() {
        val id = taskId ?: return
        val task = container.store.state.value.task(id) ?: return
        if (task.status != com.fluxdown.core.model.TaskStatus.Failed || !task.canResume) return
        perform {
            owner.resume(id)
            if (current()) snapshot()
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
