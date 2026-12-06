package com.fluxdown.app.feature.newtask

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.protocol.DispatchTarget
import java.lang.reflect.Proxy
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Test

class DispatcherTest {
    @Test fun onlyDefiniteFailuresAreRetainedInAMixedBatch() = runBlocking {
        val accepted = UrlEntry("https://example.test/accepted.zip")
        val unavailable = UrlEntry("https://example.test/unavailable.zip")
        val unconfirmed = UrlEntry("https://example.test/unconfirmed.zip")
        val definite = HostException(HostErrorCode.Unavailable, reason = "dispatchNotDelivered")
        val unknown = HostException(HostErrorCode.Unavailable, reason = "dispatchDeliveryUncertain")
        val responses = listOf(null, definite, unknown).iterator()
        val unused = Proxy.newProxyInstance(HostSession::class.java.classLoader, arrayOf(HostSession::class.java)) { _, method, _ ->
            throw UnsupportedOperationException(method.name)
        } as HostSession
        val session = object : HostSession by unused {
            override suspend fun call(method: String, paramsJson: String?): String {
                responses.next()?.let { throw it }
                return "null"
            }
        }
        val summary = Dispatcher.run(
            listOf(accepted, unavailable, unconfirmed).map { DispatchItem(it, null) },
            DispatchTarget(DispatchTarget.Kind.Cloud, "other", "Other", true, null, null),
            saveDir = null,
            session = session,
            isSessionCurrent = { true },
            progress = {},
        )

        assertEquals(1, summary.successes)
        assertEquals(1, summary.uncertain)
        assertEquals(listOf(unavailable), summary.failedEntries)
        assertSame(definite, summary.firstError)
    }
}
