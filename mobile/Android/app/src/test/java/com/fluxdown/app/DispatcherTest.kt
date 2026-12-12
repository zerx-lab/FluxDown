package com.fluxdown.app

import com.fluxdown.app.feature.newtask.DispatchItem
import com.fluxdown.app.feature.newtask.Dispatcher
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.protocol.DispatchTarget
import com.fluxdown.core.protocol.HostMethod
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import java.lang.reflect.Proxy
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Test

class DispatcherTest {
    @Test fun routedLinkRetainsOnlyTheDefiniteRejection() = runBlocking {
        val rejected = UrlEntry("https://host.test/preflight.zip")
        val unavailable = UrlEntry("https://host.test/receipt-lost.zip")
        val timeout = UrlEntry("https://host.test/receipt-timeout.zip")
        val outcomes = listOf(
            HostException(HostErrorCode.Conflict, reason = "linkUnavailable"),
            HostException(HostErrorCode.Unavailable, reason = "linkUnavailable"),
            HostException(HostErrorCode.Timeout),
        ).iterator()
        val session = linkSession { throw outcomes.next() }
        val states = MutableStateFlow(HostState(connection = Connection.Live))
        val items = listOf(rejected, unavailable, timeout).map { DispatchItem(it, null) }

        val result = Dispatcher.run(items, target, null, session, states, { true }, preserveUncertainty = true) {}

        assertEquals(0, result.successes)
        assertEquals(2, result.uncertain)
        assertEquals(listOf(rejected), result.failedEntries)
        assertEquals(HostErrorCode.Conflict, result.firstError?.code)
    }

    @Test fun sameSessionDisconnectKeepsOnlyTheUnsentRowsForRetry() = runBlocking {
        val first = UrlEntry("https://host.test/receipt-lost.zip")
        val remaining = listOf(UrlEntry("https://host.test/second.zip"), UrlEntry("https://host.test/third.zip"))
        val states = MutableStateFlow(HostState(connection = Connection.Live))
        var attempts = 0
        val session = linkSession {
            attempts++
            states.value = HostState(connection = Connection.Stale)
            throw HostException(HostErrorCode.Timeout)
        }

        val items = (listOf(first) + remaining).map { DispatchItem(it, null) }
        val result = Dispatcher.run(items, target, null, session, states, { true }, preserveUncertainty = true) {}

        assertEquals(1, attempts)
        assertEquals(1, result.uncertain)
        assertEquals(remaining, result.failedEntries)
        assertEquals(HostErrorCode.Unavailable, result.firstError?.code)
    }

    private val target = DispatchTarget(DispatchTarget.Kind.Link, "fingerprint", "PC", false, null, null)

    private fun linkSession(send: suspend () -> String): HostSession {
        val unused = Proxy.newProxyInstance(
            HostSession::class.java.classLoader,
            arrayOf(HostSession::class.java),
        ) { _, method, _ -> error("Unexpected session call: ${method.name}") } as HostSession
        return object : HostSession by unused {
            override suspend fun call(method: String, paramsJson: String?): String {
                check(method == HostMethod.agentLinkDispatch)
                return send()
            }
        }
    }
}
