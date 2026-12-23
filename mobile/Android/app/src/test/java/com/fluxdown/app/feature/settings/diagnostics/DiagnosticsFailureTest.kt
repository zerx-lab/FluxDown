package com.fluxdown.app.feature.settings.diagnostics

import com.fluxdown.app.R
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.protocol.DownloadCheck
import com.fluxdown.core.protocol.DownloadPlan
import com.fluxdown.core.protocol.HostMethod
import com.fluxdown.core.protocol.jsonObject
import java.lang.reflect.Proxy
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class DiagnosticsFailureTest {
    @Test
    fun lateCancellationFailureCannotReplaceANewerResultOrBusyState() = runTest {
        val pending = requireNotNull(DownloadPlan.decode(jsonObject(
            "ticket" to "ticket-A", "target" to "/save", "checks" to listOf(DownloadCheck.Directory.wire),
        ), DownloadCheck.Directory))
        val releases = mutableListOf<CompletableDeferred<Unit>>()
        val unused = Proxy.newProxyInstance(
            HostSession::class.java.classLoader, arrayOf(HostSession::class.java),
        ) { _, method, _ -> error("Unexpected session call: ${method.name}") } as HostSession
        val owner = object : HostSession by unused {
            override suspend fun call(method: String, paramsJson: String?): String {
                assertEquals(HostMethod.agentDownloadDiagnosticsCancel, method)
                assertEquals("""{"ticket":"ticket-A"}""", paramsJson)
                CompletableDeferred<Unit>().also { releases.add(it) }.await()
                throw HostException(HostErrorCode.Unavailable)
            }
        }
        var visible = true
        val operations = DiagnosticOperations { visible }
        val logged = mutableListOf<HostErrorCode>()
        fun revoke() {
            operations.stop()
            operations.notice = R.string.androidDiagCanceled
            operations.revoke(this, owner, { owner }, pending) { logged.add(it) }
        }
        fun fail() {
            releases.removeAt(0).complete(Unit)
            runCurrent()
        }
        revoke()
        runCurrent()
        val result = CompletableDeferred<Unit>()
        operations.perform(this, { throw it }) {
            result.await()
            operations.notice = R.string.androidDiagResolved
        }
        runCurrent()
        assertTrue(operations.busy)
        fail()
        assertTrue(operations.busy)
        assertEquals(null, operations.notice)
        result.complete(Unit)
        runCurrent()
        assertFalse(operations.busy)
        assertEquals(R.string.androidDiagResolved, operations.notice)

        revoke()
        runCurrent()
        operations.perform(this, { operations.notice = diagnosticFailure(it, "task").notice }) {
            throw HostException(HostErrorCode.NotFound)
        }
        runCurrent()
        fail()
        assertFalse(operations.busy)
        assertEquals(R.string.androidDiagMissing, operations.notice)

        revoke()
        runCurrent()
        fail()
        assertEquals(R.string.androidDiagFailed, operations.notice)

        visible = false
        revoke()
        runCurrent()
        fail()
        assertEquals(R.string.androidDiagCanceled, operations.notice)
        assertEquals(List(4) { HostErrorCode.Unavailable }, logged)

        operations.revoke(this, owner, { unused }, pending) { error("Closed session must not be used") }
        runCurrent()
        assertTrue(releases.isEmpty())
    }

    @Test
    fun onlyDirectoryPlanningReportsAnInaccessibleDirectory() {
        val error = HostException(HostErrorCode.Unavailable, reason = "saveDirUnavailable")
        val failure = diagnosticFailure(error, "task", DownloadCheck.Directory)
        assertEquals(R.string.diagDirectoryUnavailable, failure.notice)
        assertTrue(failure.retireReport)
        assertEquals(R.string.androidDiagExpired, diagnosticFailure(error, null, DownloadCheck.Current).notice)
        assertEquals(R.string.androidDiagExpired, diagnosticFailure(error, null).notice)
        val stale = HostException(HostErrorCode.Unavailable)
        assertEquals(R.string.androidDiagExpired, diagnosticFailure(stale, null, DownloadCheck.Directory).notice)
    }

    @Test
    fun unavailableReportRequiresRefreshRatherThanReconnect() {
        for (taskId in listOf(null, "task")) {
            val stale = diagnosticFailure(HostException(HostErrorCode.Unavailable, retryable = false), taskId)
            assertEquals(R.string.androidDiagExpired, stale.notice)
            assertTrue(stale.retireReport)

            val transport = diagnosticFailure(HostException(HostErrorCode.Unavailable, retryable = true), taskId)
            assertEquals(R.string.androidDiagOffline, transport.notice)
            assertFalse(transport.retireReport)
        }
    }
}
