package com.fluxdown.app.feature.settings

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.protocol.DaemonConfigPort
import com.fluxdown.core.protocol.DaemonConfigSnapshot
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Test

class SiteUserAgentRulesTest {
    @Test
    fun replacesTheAdvertisedListUsingTheFreshRevisionAndKeepingPriority() = runBlocking {
        val port = TestPort(mapOf(SITE_USER_AGENT_RULES_KEY to ""))
        val first = SiteUaRule("files.example", false, "App/1")
        val second = SiteUaRule("example", true, "App/2")

        replaceSiteUserAgentRules(port, "", listOf(first, second)) { true }

        assertEquals(1, port.fetches)
        assertEquals(
            listOf(8L to mapOf(SITE_USER_AGENT_RULES_KEY to "[${first.encode().toJson()},${second.encode().toJson()}]")),
            port.patches,
        )
    }

    @Test
    fun rejectsAChangedOrNoLongerAdvertisedListBeforePatching() = runBlocking {
        val newer = SiteUaRule("newer.example", false, "App/1").encode().toJson()
        for (values in listOf(mapOf(SITE_USER_AGENT_RULES_KEY to "[$newer]"), emptyMap())) {
            val port = TestPort(values)
            val error = runCatching { replaceSiteUserAgentRules(port, "", emptyList()) { true } }.exceptionOrNull() as? HostException

            assertEquals(HostErrorCode.Conflict, error?.code)
            assertEquals(1, port.fetches)
            assertEquals(emptyList<Pair<Long, Map<String, String>>>(), port.patches)
        }
    }

    @Test
    fun doesNotReplayARevisionConflictEvenIfTheRuleListDidNotChange() = runBlocking {
        val port = TestPort(mapOf(SITE_USER_AGENT_RULES_KEY to "[]"), rejectPatch = true)
        val error = runCatching { replaceSiteUserAgentRules(port, "[]", emptyList()) { true } }.exceptionOrNull() as? HostException

        assertEquals(HostErrorCode.Conflict, error?.code)
        assertEquals(1, port.fetches)
        assertEquals(listOf(8L to mapOf(SITE_USER_AGENT_RULES_KEY to "[]")), port.patches)
    }

    @Test
    fun doesNotPatchAfterSessionChangesDuringFetchEvenWithTheSameWire() = runBlocking {
        var isCurrent = true
        val port = TestPort(mapOf(SITE_USER_AGENT_RULES_KEY to "[]"), onFetch = { isCurrent = false })
        val error = runCatching { replaceSiteUserAgentRules(port, "[]", emptyList()) { isCurrent } }.exceptionOrNull() as? HostException

        assertEquals(HostErrorCode.Unavailable, error?.code)
        assertEquals(1, port.fetches)
        assertEquals(0, port.patches.size)
    }

    @Test
    fun closedSessionIsUnavailableButCancellationPropagates() = runBlocking {
        val closed = IllegalStateException("session closed")
        val cancellation = CancellationException("cancelled")
        val values = mapOf(SITE_USER_AGENT_RULES_KEY to "[]")
        val closedPort = TestPort(values, onPatch = { throw closed })
        val cancelledPort = TestPort(values, onPatch = { throw cancellation })
        val closedError = runCatching { replaceSiteUserAgentRules(closedPort, "[]", emptyList()) { true } }.exceptionOrNull() as? HostException
        val cancelledError = runCatching { replaceSiteUserAgentRules(cancelledPort, "[]", emptyList()) { true } }.exceptionOrNull()

        assertEquals(HostErrorCode.Unavailable, closedError?.code)
        assertSame(closed, closedError?.cause)
        assertSame(cancellation, cancelledError)
    }

    private class TestPort(
        private val values: Map<String, String>,
        private val rejectPatch: Boolean = false,
        private val onFetch: () -> Unit = {},
        private val onPatch: () -> Unit = {},
    ) : DaemonConfigPort {
        override val cachedConfig = DaemonConfigSnapshot(4, mapOf(SITE_USER_AGENT_RULES_KEY to ""))
        var fetches = 0
        val patches = mutableListOf<Pair<Long, Map<String, String>>>()

        override suspend fun fetchConfig(): DaemonConfigSnapshot {
            fetches += 1
            onFetch()
            return DaemonConfigSnapshot(7L + fetches, values)
        }

        override suspend fun patchConfig(expectedRevision: Long, values: Map<String, String>) {
            patches += expectedRevision to values
            onPatch()
            if (rejectPatch) throw HostException(HostErrorCode.Conflict)
        }
    }
}
