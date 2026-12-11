package com.fluxdown.app

import com.fluxdown.app.feature.newtask.DispatchItem
import com.fluxdown.app.feature.newtask.Dispatcher
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.protocol.DispatchTarget
import com.fluxdown.core.protocol.HostMethod
import java.lang.reflect.Proxy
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
        val unused = Proxy.newProxyInstance(
            HostSession::class.java.classLoader,
            arrayOf(HostSession::class.java),
        ) { _, method, _ -> error("Unexpected session call: ${method.name}") } as HostSession
        val session = object : HostSession by unused {
            override suspend fun call(method: String, paramsJson: String?): String {
                check(method == HostMethod.agentLinkDispatch)
                throw outcomes.next()
            }
        }
        val target = DispatchTarget(DispatchTarget.Kind.Link, "fingerprint", "PC", false, null, null)
        val items = listOf(rejected, unavailable, timeout).map { DispatchItem(it, null) }

        val result = Dispatcher.run(items, target, null, session, { true }, preserveUncertainty = true) {}

        assertEquals(0, result.successes)
        assertEquals(2, result.uncertain)
        assertEquals(listOf(rejected), result.failedEntries)
        assertEquals(HostErrorCode.Conflict, result.firstError?.code)
    }
}
