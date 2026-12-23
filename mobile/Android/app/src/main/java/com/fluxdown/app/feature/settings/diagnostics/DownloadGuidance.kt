package com.fluxdown.app.feature.settings.diagnostics

import com.fluxdown.core.format.FileSizeUnits
import com.fluxdown.core.format.Format
import com.fluxdown.core.model.FileConflicts
import com.fluxdown.core.protocol.DownloadContext
import com.fluxdown.core.protocol.DownloadFinding
import com.fluxdown.core.protocol.DownloadReport
import com.fluxdown.core.protocol.HostCapability
import com.fluxdown.core.protocol.JsonValue
import com.fluxdown.core.protocol.diagnosticQueues
import com.fluxdown.core.protocol.downloadContext
import com.fluxdown.core.protocol.get
import com.fluxdown.core.protocol.has
import com.fluxdown.core.protocol.list
import com.fluxdown.core.store.HostState

private val environmentCodes = setOf(
    "directoryCleanup", "directoryFailed", "directoryOk", "hostOffline", "hostConnected", "diskFree", "diskUnknown",
    "stoppedQueues", "limitedQueues", "scheduledQueues", "gameLimit", "globalLimit", "globalConcurrency",
    "activeTasks", "pendingTasks", "retriesPending", "proxyNone", "proxySystem", "proxyManual", "proxyAuto", "proxyUnknown",
)
private val sampleCodes = setOf(
    "writeStalled", "noProgress", "nearTaskLimit", "connectedPeers", "receivedRate", "writtenRate", "activeTransfers",
    "parallelism", "segments", "hlsRemaining", "speedUnknown",
)
private val limits = listOf("btLimit", "taskLimit", "queueLimit", "globalLimit", "gameLimit")
private val blockers = listOf("directoryCleanup", "hostOffline", "taskMissing", "tasksLoading", "directoryFailed", "selectionPending")
private val states = listOf("fileMissing", "queueStopped", "paused", "scheduled", "queuePosition", "queued", "seeding", "seedQueued", "completed", "preparing")

/** Only agent-defined combinations can become advice, actions or localized evidence. */
private fun DownloadFinding.valid(): Boolean {
    fun matches(source: String, severity: String) = layer == source && level == severity
    return when (val key = code) {
        "directoryCleanup", "directoryFailed", "hostOffline", "ioFailure" -> matches("device", "error")
        "directoryOk", "hostConnected" -> matches("device", "ok")
        "fileMissing", "writeStalled" -> matches("device", "warning")
        "diskFree" -> matches("device", "info") && value != null
        "diskUnknown" -> matches("device", "unknown")
        "tasksLoading", "unknownStatus" -> matches("task", "unknown")
        "taskMissing", "failed", "versionChanged", "checksumMismatch" -> matches("task", "error")
        "selectionPending" -> matches("task", "warning")
        "downloading", "paused", "queued", "preparing" -> matches("task", "info")
        "seeding", "seedQueued", "completed" -> matches("task", "ok")
        "queueStopped" -> matches("policy", "warning")
        "queueSchedule", "scheduled", "nearTaskLimit", "queueLimiterRetained", "queueLimiterGlobal" -> matches("policy", "info")
        "queuePosition", "queueConcurrency", "globalConcurrency", "globalLimit", "queueLimit", "btLimit", "gameLimit",
        "taskLimit", "stoppedQueues", "limitedQueues", "scheduledQueues", "retriesPending" -> matches("policy", "info") && (value ?: 0uL) > 0uL
        "activeTasks", "pendingTasks" -> matches("policy", "info") && value != null
        "tlsIgnored" -> matches("network", "warning")
        "proxyNone", "proxySystem", "proxyManual", "proxyAuto", "routeDirect", "routeProxy", "routeRuleDirect",
        "routeRuleProxy", "btTrackerProxy" -> matches("network", "info")
        "proxyUnknown", "routeUnknown" -> matches("network", "unknown")
        "netDns", "netTls", "netConnect", "netRefused", "netConnectTimeout", "netUnreachable", "netReset",
        "netTimeout", "netInterrupted", "netStalled" -> matches("network", "error")
        "http401", "http403", "http404", "http407", "http429" ->
            matches(if (key == "http407") "network" else "task", "error") && (value == null || key == "http$value")
        "httpStatus" -> matches("task", "error") && (value ?: 0uL) in 400uL..599uL
        "rangeFailure" -> matches("protocol", "error")
        "runtimeStale", "runtimeMissing", "speedUnknown" -> matches("protocol", "unknown")
        "noProgress" -> matches("protocol", "info")
        "receivedRate", "writtenRate", "activeTransfers", "parallelism", "segments", "hlsRemaining", "connectedPeers" ->
            matches("protocol", "info") && value != null
        else -> false
    }
}

internal fun DownloadFinding.guidanceKey(): String = when (val key = code) {
    "httpStatus" -> if (requireNotNull(value) >= 500uL) "httpServer" else "httpStatus"
    "queuePosition" -> "queued"
    "netRefused", "netConnectTimeout", "netUnreachable", "netReset", "netTimeout", "netInterrupted", "netStalled" -> "netConnect"
    else -> requireNotNull(key)
}

internal class DownloadGuidance(
    val guide: String,
    val primary: DownloadFinding?,
    val alerts: List<DownloadFinding>,
    val limits: List<DownloadFinding>,
    val peers: ULong?,
) {
    val action = primary?.action?.takeIf {
        when (primary.code) {
            "http407" -> it == "settings"
            "selectionPending" -> it == "selection"
            "queueStopped", "queuePosition", "queued" -> it == "queue"
            else -> false
        }
    }
}

/** Keep the decoded report (including its existing share summary) separate from display validation. */
internal class DownloadObservation(
    val report: DownloadReport,
    raw: JsonValue,
    private val task: Boolean,
    private val receivedAt: Long,
) {
    val details: List<DownloadFinding?> = raw.list("findings").let { rows ->
        report.findings.mapIndexed { index, finding ->
            // The decoder maps both absent and malformed numbers to null. Only absence is allowed for a specific HTTP code.
            val supplied = rows[index]["value"]
            finding.takeIf {
                it.valid() && (task || it.code in environmentCodes) &&
                    (it.value != null || supplied == null || supplied == JsonValue.Null)
            }
        }
    }
    private val facts = details.filterNotNull()
    private val byCode = facts.associateBy { it.code }
    private val invalidScope = !task && report.findings.any { it.code != null && it.code !in environmentCodes }
    private val sampled = "downloading" in byCode && facts.any { it.code in sampleCodes }

    fun remainingMillis(now: Long): Long? = if (sampled && "runtimeStale" !in byCode) {
        (30_000L - (now - receivedAt)).coerceAtLeast(0)
    } else null

    fun project(expired: Boolean): DownloadGuidance {
        val stale = "runtimeStale" in byCode || (expired && sampled)
        fun result(guide: String, primary: DownloadFinding?, transfer: Boolean = false): DownloadGuidance {
            val alerts = facts.filter {
                it !== primary && !(stale && it.code in sampleCodes) &&
                    (it.level == "warning" || it.level == "error" || it.code == "directoryOk" || it.code == "noProgress")
            }
            return DownloadGuidance(
                guide, primary, alerts, if (transfer) limits.mapNotNull { byCode[it] } else emptyList(),
                if (transfer) byCode["connectedPeers"]?.value else null,
            )
        }
        fun main(finding: DownloadFinding) = result(finding.guidanceKey(), finding)
        val first = details.firstOrNull()
        if (invalidScope || first == null || first.code == "unknownStatus") return result("unknown", null)
        blockers.firstNotNullOfOrNull { byCode[it] }?.let { return main(it) }
        facts.firstOrNull { it.level == "error" }?.let { return main(it) }
        states.firstNotNullOfOrNull { byCode[it] }?.let { return main(it) }
        byCode["downloading"]?.let { downloading ->
            if (stale) return result("stale", byCode["runtimeStale"])
            val peers = byCode["connectedPeers"]
            val bt = byCode["btLimit"] ?: byCode["btTrackerProxy"]
            val moving = (byCode["receivedRate"]?.value ?: 0uL) > 0uL || (byCode["writtenRate"]?.value ?: 0uL) > 0uL
            fun transfer(key: String, fact: DownloadFinding) = result(key, fact, true)
            byCode["writeStalled"]?.let { return transfer("writeStalled", it) }
            byCode["noProgress"]?.let {
                val key = when {
                    peers?.value == 0uL -> "peerZero"
                    peers != null -> "peerIdle"
                    bt != null -> "btUnknown"
                    else -> "noProgress"
                }
                return transfer(key, it)
            }
            byCode["nearTaskLimit"]?.let { return transfer("nearTaskLimit", it) }
            if (peers != null) return transfer(when {
                moving -> "peerMoving"
                peers.value == 0uL -> "peerZero"
                else -> "peerSeen"
            }, peers)
            if (bt != null) return transfer("btUnknown", bt)
            (byCode["runtimeMissing"] ?: byCode["speedUnknown"])?.let { return transfer("sampling", it) }
            return transfer("downloading", downloading)
        }
        byCode["directoryOk"]?.let { return main(it) }
        if (!task) byCode["hostConnected"]?.let { return result("environment", it) }
        return result("unknown", null)
    }
}

internal fun DownloadFinding.limitRate(): String {
    val amount = requireNotNull(value)
    val scale = if (code == "queueLimit") 1024uL else 1uL
    if (amount > Long.MAX_VALUE.toULong() / scale) return "$amount ${if (scale == 1uL) "B/s" else "KiB/s"}"
    return requireNotNull(Format.speed((amount * scale).toLong(), FileSizeUnits.Iec)).toString()
}

/** Called again at dispatch; a live session and report identity are checked by the page owner. */
internal fun HostState.guideAction(bound: DownloadContext, action: String?, now: Long = System.currentTimeMillis()): String? {
    val id = bound.taskId ?: return null
    // Config and selection are forwarded by the agent; its hello does not advertise daemon.* capabilities.
    if (action == null || isReadOnly || tasksLoading || !bound.supported || !has(HostCapability.agentGateway) ||
        (bound.created ?: 0) <= 0 || downloadContext(id) != bound
    ) return null
    return when (action) {
        "settings" -> action
        "queue" -> action.takeIf { diagnosticQueues(id).size == 1 }
        "selection" -> {
            if (bound.selection.isNullOrBlank() || selections.count { it.taskId == id } != 1) return null
            val request = FileConflicts.forDiagnosis(selections, id, bound.selection) ?: return null
            action.takeIf { !request.hasDeadline || request.deadlineUnixMs > now }
        }
        else -> null
    }
}
