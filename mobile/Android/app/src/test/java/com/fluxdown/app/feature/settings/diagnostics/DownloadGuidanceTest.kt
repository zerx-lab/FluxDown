package com.fluxdown.app.feature.settings.diagnostics

import com.fluxdown.core.model.FileExistsAction
import com.fluxdown.core.model.HostInfo
import com.fluxdown.core.model.Queue
import com.fluxdown.core.model.SelectionKind
import com.fluxdown.core.model.SelectionOutcome
import com.fluxdown.core.model.SelectionRequest
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.core.protocol.DownloadReport
import com.fluxdown.core.protocol.HostCapability
import com.fluxdown.core.protocol.Json
import com.fluxdown.core.protocol.JsonValue
import com.fluxdown.core.protocol.arrayOrNull
import com.fluxdown.core.protocol.bool
import com.fluxdown.core.protocol.downloadContext
import com.fluxdown.core.protocol.jsonObject
import com.fluxdown.core.protocol.list
import com.fluxdown.core.protocol.str
import com.fluxdown.core.protocol.strings
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DownloadGuidanceTest {
    private fun observation(rows: List<JsonValue>, task: Boolean = true, receivedAt: Long = 1_000): DownloadObservation {
        val id = if (task) "task" else null
        val raw = jsonObject("reportId" to "r", "taskId" to id, "findings" to rows)
        val report = requireNotNull(DownloadReport.decode(raw, id) { true })
        return DownloadObservation(report, raw, task, receivedAt)
    }

    private fun fact(code: String, layer: String, level: String = "info", value: Any? = null, action: String? = null) =
        jsonObject("code" to code, "layer" to layer, "level" to level, "value" to value, "action" to action)

    @Test
    fun sharedReportsChooseOnlyThePrimaryActionAndPreserveSecondaryEvidence() {
        val fixture = File("../../../crates/settings/tests/fixtures/download_guidance.json")
        for (case in requireNotNull(Json.parse(fixture.readText()).arrayOrNull)) {
            val name = case.str("name")
            val guide = observation(case.list("findings"), case.bool("task")).project(case.bool("stale"))
            assertEquals(name, case.str("guide"), guide.guide)
            assertEquals(name, case.str("action"), guide.action.orEmpty())
            assertEquals(name, case.strings("alerts"), guide.alerts.map { it.code })
            assertEquals(name, case.strings("limits"), guide.limits.map { it.code })
        }
    }

    @Test
    fun directorySuccessCannotOverrideUnknownTaskStateOrHideSecurityWarning() {
        val result = observation(listOf(
            fact("unknownStatus", "task", "unknown"),
            fact("tlsIgnored", "network", "warning", action = "settings"),
            fact("directoryOk", "device", "ok"),
        )).project(false)
        assertEquals("unknown", result.guide)
        assertNull(result.action)
        assertEquals(listOf("tlsIgnored", "directoryOk"), result.alerts.map { it.code })
    }

    @Test
    fun specificHttpStatusMayBeOmittedButNotMalformedOrContradictory() {
        fun proxy(value: Any?) = observation(listOf(
            fact("http407", "network", "error", value, "settings"), fact("tlsIgnored", "network", "warning"),
        )).project(false)
        assertEquals("settings", proxy(null).action)
        for (value in listOf(401, -1, 407.5, "407", true)) {
            val result = proxy(value)
            assertEquals("unknown", result.guide)
            assertNull(result.action)
            assertEquals(listOf("tlsIgnored"), result.alerts.map { it.code })
        }
        val invalid = observation(listOf(fact("queueStopped", "policy", "info", action = "queue"))).project(false)
        assertEquals("unknown", invalid.guide)
        assertNull(invalid.action)
    }

    @Test
    fun expiredSampleRetainsSafetyAlertNotPeerCountsOrLimitsAndNewReceiptStartsFresh() {
        val rows = listOf(
            fact("downloading", "task"), fact("noProgress", "protocol"), fact("connectedPeers", "protocol", value = 2),
            fact("taskLimit", "policy", value = 2048), fact("tlsIgnored", "network", "warning"),
        )
        val first = observation(rows)
        val second = observation(rows, receivedAt = 31_000)
        assertEquals(1L, first.remainingMillis(30_999))
        assertEquals(0L, first.remainingMillis(31_000))
        assertEquals(0L, first.remainingMillis(91_000))
        assertEquals(30_000L, second.remainingMillis(31_000))
        val stale = first.project(first.remainingMillis(31_000) == 0L)
        assertEquals("stale", stale.guide)
        assertNull(stale.peers)
        assertEquals(emptyList<String>(), stale.limits.map { it.code })
        assertEquals(listOf("tlsIgnored"), stale.alerts.map { it.code })
        val fresh = second.project(second.remainingMillis(31_000) == 0L)
        assertEquals("peerIdle", fresh.guide)
        assertEquals("noProgress", fresh.primary?.code)
        assertEquals(2uL, fresh.peers)
        assertNull(observation(listOf(fact("downloading", "task"), fact("runtimeMissing", "protocol", "unknown"))).remainingMillis(90_000))
    }

    @Test
    fun onlyKnownBtConfigurationCanQualifyMissingPeerEvidence() {
        val rows = listOf(fact("downloading", "task"), fact("noProgress", "protocol"), fact("connectedPeers", "protocol", value = -1))
        val ordinary = observation(rows + fact("btLimit", "policy", value = 0)).project(false)
        assertEquals("noProgress", ordinary.guide)
        assertNull(ordinary.peers)
        val tracker = observation(rows + fact("btTrackerProxy", "network")).project(false)
        assertEquals("btUnknown", tracker.guide)
        assertEquals("noProgress", tracker.primary?.code)
        assertNull(tracker.peers)
    }

    @Test
    fun queueLimitIsAlreadyInKibibytesAndUnsignedMaximumDoesNotWrap() {
        fun rate(code: String, value: String) = observation(listOf(
            fact("downloading", "task"), fact(code, "policy", value = JsonValue.Num(value)),
        )).project(false).limits.single().limitRate()
        assertEquals("1 B/s", rate("taskLimit", "1"))
        assertEquals("1.00 KiB/s", rate("queueLimit", "1"))
        assertEquals("1.00 MiB/s", rate("btLimit", "1048576"))
        assertEquals("18446744073709551615 KiB/s", rate("queueLimit", ULong.MAX_VALUE.toString()))
        assertEquals("18446744073709551615 B/s", rate("globalLimit", ULong.MAX_VALUE.toString()))
    }

    @Test
    fun actionsRequireCurrentInstanceCapabilityAndExactQueueOrChoice() {
        val task = Task("task", "", "", "same", "", TaskStatus.Pending, 0, 0, createdAt = 7, queueId = "q")
        val choice = SelectionRequest(
            "one", task.taskId, SelectionKind.FileExists("same", "/dir", null, null, null, "new", listOf(FileExistsAction.Rename)),
            SelectionOutcome.FileExists(FileExistsAction.Rename), SelectionRequest.NO_DEADLINE,
        )
        val info = HostInfo("fluxdown-agent", "1", 37, setOf(
            HostCapability.agentGateway, HostCapability.agentDownloadDiagnostics, HostCapability.agentAuth,
            HostCapability.agentSync, HostCapability.agentRemoteTasks, HostCapability.agentRemoteBatch,
            HostCapability.agentBilling, HostCapability.agentReferrals, HostCapability.agentExternalCapture,
        ))
        val state = HostState(
            connection = Connection.Live, info = info, tasks = listOf(task), queues = listOf(Queue("q", "same"), Queue("other", "same")),
            selections = listOf(choice, choice.copy(requestId = "two", taskId = "other")),
        )
        val bound = state.downloadContext(task.taskId)
        for (action in listOf("queue", "selection", "settings")) {
            assertEquals(action, state.guideAction(bound, action))
            assertNull(state.copy(connection = Connection.Stale).guideAction(bound, action))
            assertNull(state.copy(snapshotGeneration = 1).guideAction(bound, action))
            assertNull(state.copy(tasks = listOf(task.copy(createdAt = 8))).guideAction(bound, action))
            assertNull(state.copy(info = info.copy(capabilities = setOf(HostCapability.agentDownloadDiagnostics))).guideAction(bound, action))
            assertNull(state.guideAction(state.downloadContext(null), action))
        }
        assertNull(state.copy(queues = state.queues.drop(1)).guideAction(bound, "queue"))
        assertNull(state.copy(tasks = listOf(task.copy(queueId = "other"))).guideAction(bound, "queue"))
        assertNull(state.copy(selections = listOf(choice.copy(requestId = "three"))).guideAction(bound, "selection"))
        assertNull(state.copy(selections = listOf(choice, choice.copy(requestId = "three"))).guideAction(bound, "selection"))
        val expiring = state.copy(selections = listOf(choice.copy(deadlineUnixMs = 50_000)))
        assertEquals("selection", expiring.guideAction(bound, "selection", now = 49_999))
        assertNull(expiring.guideAction(bound, "selection", now = 50_000))
        assertNull(state.guideAction(bound, "retry"))
    }
}
