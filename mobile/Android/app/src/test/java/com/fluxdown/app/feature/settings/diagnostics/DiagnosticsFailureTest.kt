package com.fluxdown.app.feature.settings.diagnostics

import com.fluxdown.app.R
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DiagnosticsFailureTest {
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
