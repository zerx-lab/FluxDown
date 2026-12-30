package com.fluxdown.core.protocol

import com.fluxdown.core.model.Queue
import com.fluxdown.core.model.QueueOrderEntry
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.SeedingStatus
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow

/** A ticket is always requested for one explicit check. Direct never follows current implicitly. */
enum class DownloadCheck(val wire: String) {
    Directory("directory"), Current("current"), Direct("direct");

    fun plan(reportId: String) = jsonObject("reportId" to reportId, "checks" to listOf(wire))
}

class DownloadPlan private constructor(val ticket: String, val target: String, val check: DownloadCheck) {
    fun params() = jsonObject("ticket" to ticket)

    companion object {
        fun decode(result: JsonValue, requested: DownloadCheck): DownloadPlan? {
            val ticket = result.str("ticket").takeIf { it.isNotBlank() } ?: return null
            val target = result.str("target").takeIf { it.isNotBlank() } ?: return null
            if (result.list("checks") != listOf(JsonValue.Str(requested.wire))) return null
            return DownloadPlan(ticket, target, requested)
        }
    }
}

class DownloadFinding(
    val code: String?, val level: String, val layer: String, val value: ULong?, val action: String?,
)

class DownloadReport private constructor(
    val id: String, val findings: List<DownloadFinding>, val checks: List<DownloadCheck>,
) {
    // Never forward free text from an RPC, even a server-supplied summary claiming to be redacted.
    val summary = findings.asSequence().mapNotNull { it.code }.take(64).joinToString("\n")

    companion object {
        private val codeShape = Regex("[a-zA-Z0-9_]{1,48}")
        private val levels = setOf("error", "warning", "info", "ok", "unknown")
        private val layers = setOf("device", "network", "policy", "task", "protocol")
        private val actions = setOf("queue", "settings", "selection", "retry", "environment")

        fun decode(result: JsonValue, taskId: String?, known: (String) -> Boolean): DownloadReport? {
            val id = result.str("reportId").takeIf { it.isNotBlank() } ?: return null
            val scope = result["taskId"]
            if (scope != null && scope != JsonValue.Null && scope !is JsonValue.Str) return null
            if (scope.stringOrNull != taskId) return null
            val findings = result["findings"].arrayOrNull?.map { row ->
                val code = row.str("code").takeIf { codeShape.matches(it) && known(it) }
                val level = row.str("level")
                val layer = row.str("layer")
                if (code == null || level !in levels || layer !in layers) {
                    DownloadFinding(null, "unknown", "", null, null)
                } else {
                    val value = (row["value"] as? JsonValue.Num)?.raw?.toULongOrNull()
                    DownloadFinding(code, level, layer, value, row.str("action").takeIf { it in actions })
                }
            } ?: return null
            val checks = result.strings("checks")
            return DownloadReport(id, findings, DownloadCheck.entries.filter { it.wire in checks })
        }
    }
}

enum class RecheckResult { Resolved, Persists, Inconclusive }

/** Scope-local history: a quick read must not forget an unresolved write failure before the next confirmed test. */
class DiagnosticRecheck {
    private val unresolved = mutableSetOf<String>()

    private var failedDirectory: String? = null
    private var httpStatus: ULong? = null

    fun observe(report: DownloadReport, performed: DownloadPlan?): RecheckResult? {
        val directory = performed?.takeIf { it.check == DownloadCheck.Directory }?.target
        val checking = unresolved.isNotEmpty()
        var persists = false
        for (finding in report.findings) {
            val code = finding.code ?: continue
            if (finding.level == "ok") {
                when (code) {
                    "directoryOk" -> if (directory != null && directory == failedDirectory) {
                        unresolved.remove("directoryFailed")
                        failedDirectory = null
                    }
                    "hostConnected" -> unresolved.remove("hostOffline")
                }
            } else if ((finding.level == "warning" || finding.level == "error") && code in unresolved) {
                persists = persists || when (code) {
                    "directoryFailed" -> directory != null && directory == failedDirectory
                    "httpStatus" -> httpStatus != null && finding.value == httpStatus
                    else -> true
                }
            }
        }
        val result = when {
            !checking -> null
            persists -> RecheckResult.Persists
            unresolved.isEmpty() -> RecheckResult.Resolved
            else -> RecheckResult.Inconclusive
        }
        httpStatus = null
        for (finding in report.findings) {
            if (finding.level == "warning" || finding.level == "error") {
                finding.code?.let(unresolved::add)
                if (finding.code == "directoryFailed") failedDirectory = directory
                if (finding.code == "httpStatus") httpStatus = finding.value?.takeIf { it in 400uL..599uL }
            }
        }
        return result
    }
}

/** Null task means the environment; a missing task or queue must never fall back to all queues. */
fun HostState.diagnosticQueues(taskId: String?): List<Queue> {
    // Mobile receives the gateway hello, not the daemon's individual method groups.
    if (isReadOnly || !(has(HostCapability.daemonQueues) ||
            (has(HostCapability.agentGateway) && has(HostCapability.agentDownloadDiagnostics)))) return emptyList()
    if (taskId == null) return queues
    if (tasksLoading) return emptyList()
    val id = task(taskId)?.queueId?.ifEmpty { Queue.MAIN } ?: return emptyList()
    val queue = queues.singleOrNull { it.queueId.ifEmpty { Queue.MAIN } == id } ?: return emptyList()
    return listOf(queue)
}

/**
 * One active page. Compare accepted queue events before HostStore conflates frames: even an
 * immediate revert invalidates the ticket. No queue table scans on progress or runtime updates.
 */
class DiagnosticQueueWatch(internal val taskId: String?) {
    private val changes = MutableStateFlow(0L)
    val revision = changes.asStateFlow()

    // Scheduling isn't in the mobile task DTO. Once available, use the host's waiting finding.
    @Volatile private var waiting = true

    /** A reused watcher must cover rank changes between host capture and receipt of a new report. */
    fun beginReport() {
        waiting = true
    }

    fun observe(report: DownloadReport) {
        waiting = report.findings.any { it.code == "queuePosition" || it.code == "queued" }
    }

    internal fun invalidate() {
        changes.value++
    }

    private fun List<Queue>.policy(id: String): Queue? =
        if (id.isEmpty()) null else firstOrNull { it.queueId == id }

    internal fun policiesChanged(before: List<Queue>, after: List<Queue>, task: Task?, binding: String?) {
        if (taskId == null) {
            if (counts(before) != counts(after)) invalidate()
            return
        }
        val owner = task?.queueId ?: return
        val a = before.policy(owner)
        val b = after.policy(owner)
        val limiter = if (task.status == TaskStatus.Downloading) binding ?: owner else owner
        val oldLimit = if (limiter == owner) a else before.policy(limiter)
        val newLimit = if (limiter == owner) b else after.policy(limiter)
        if (a?.isRunning != b?.isRunning || a?.scheduleEnabled != b?.scheduleEnabled ||
            a?.maxConcurrent != b?.maxConcurrent || oldLimit?.speedLimitKbps != newLimit?.speedLimitKbps
        ) invalidate()
    }

    internal fun rankChanged(
        before: List<QueueOrderEntry>, after: List<QueueOrderEntry>, task: Task?, queues: List<Queue>,
    ) {
        if (!waiting || task == null || task.status != TaskStatus.Pending) return
        if (task.queueId.isNotEmpty() && queues.any { it.queueId == task.queueId && !it.isRunning }) return
        if (before.indexOfFirst { it.taskId == taskId } != after.indexOfFirst { it.taskId == taskId }) invalidate()
    }

    private fun counts(queues: List<Queue>): Triple<Int, Int, Int> {
        var stopped = 0
        var limited = 0
        var scheduled = 0
        for (queue in queues) {
            if (!queue.isRunning) stopped++
            if (queue.speedLimitKbps > 0) limited++
            if (queue.scheduleEnabled) scheduled++
        }
        return Triple(stopped, limited, scheduled)
    }
}

/** Excludes progress counters. A reconnect, policy, pending choice or actual route change retires the report. */
data class DownloadContext(
    val generation: Long,
    val diagnosticGeneration: Long,
    private val downloadPolicyEpoch: Long,
    val connection: Connection,
    val supported: Boolean,
    val revision: Long,
    val loading: Boolean,
    val taskId: String?,
    val status: TaskStatus?,
    val created: Long?,
    val fileName: String?,
    val retryable: Boolean,
    val route: String?,
    val queue: String?,
    private val url: String?,
    private val directory: String?,
    val missingFile: Boolean?,
    val seeding: SeedingStatus?,
    val limit: Long?,
    val failure: Long?,
    val selection: String?,
    private val accountSession: String?,
) {
    override fun toString() = "DownloadContext(generation=$generation, status=$status)"
}

fun HostState.downloadContext(taskId: String?): DownloadContext {
    val task = taskId?.let { task(it) }
    return DownloadContext(
        snapshotGeneration, diagnosticGeneration, stats.downloadPolicyEpoch, connection,
        has(HostCapability.agentDownloadDiagnostics), configRevision,
        tasksLoading, taskId, task?.status, task?.createdAt, task?.fileName, task?.status == TaskStatus.Failed && task.canResume,
        task?.autoRoute, task?.queueId, task?.url,
        if (taskId == null) stats.saveDir else task?.saveDir,
        task?.fileMissing, task?.seedingStatus, task?.btDownloadLimitBps, task?.offlineFailureRevision,
        if (taskId == null) null else selections.firstOrNull { it.taskId == taskId }?.requestId,
        sections[HostSection.agentSession],
    )
}

private val unsafeTitle = Regex("""(?i)(?:magnet|data|blob|ed2k|torrent-file):|[?&#][^\s=]+=|[/\\]""")

fun diagnosticTaskName(name: String): String? = name.takeUnless {
    it.isBlank() || unsafeTitle.containsMatchIn(it) || it.any(Char::isISOControl)
}
