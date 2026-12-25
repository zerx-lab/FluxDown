package com.fluxdown.core.capture

import com.fluxdown.core.host.CloudDevice
import com.fluxdown.core.host.LinkDevice
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.URLEncoder

class CaptureDeviceRulesTest {
    @Test fun filenameAndOrderedRulesOverrideTheDecodedPath() {
        val request = ExternalDownload("https://host.test/install%2EAPK?next=tool.exe")
        val rules = "..apk=link:invalid\n .zip, .APK =cloud:first\napk=cloud:second\nexe=link:desktop"
        assertEquals("cloud:first", CaptureDeviceRules.targetId(rules, request))
        assertEquals("link:desktop", CaptureDeviceRules.targetId(rules, request.copy(fileName = "tool.EXE")))
        assertNull(CaptureDeviceRules.targetId(rules, request.copy(fileName = "no-suffix")))
        assertNull(CaptureDeviceRules.targetId(rules, request.copy(saveDir = "/local")))
        assertNull(CaptureDeviceRules.targetId("", request))
    }

    @Test fun routeExplainsWhyAMatchedDeviceIsNotUsed() {
        val state = HostState(
            connection = Connection.Live,
            cloudDevices = listOf(
                CloudDevice("pc", "PC", isOnline = false, isCurrent = false),
                CloudDevice("self", "Phone", isOnline = true, isCurrent = true),
            ),
            linkDevices = listOf(LinkDevice("fp", "NAS", online = true, revoked = true)),
        )
        val request = ExternalDownload("https://host.test/a.zip")
        assertEquals(CaptureRoute(), CaptureDeviceRules.route("apk=cloud:pc", request, state))
        // 离线的云设备仍可下发，由云端排队。
        assertEquals(CaptureRoute("cloud:pc"), CaptureDeviceRules.route("zip=cloud:pc", request, state))
        assertEquals(
            CaptureRoute(error = RoutingError.ContextRequired),
            CaptureDeviceRules.route("zip=cloud:pc", request.copy(cookies = "sid=1"), state),
        )
        for (target in listOf("cloud:self", "cloud:gone", "link:fp", "link:gone")) {
            assertEquals(CaptureRoute(target, RoutingError.TargetUnavailable), CaptureDeviceRules.route("zip=$target", request, state))
        }
        assertEquals(
            CaptureRoute("cloud:pc", RoutingError.TargetUnavailable),
            CaptureDeviceRules.route("zip=cloud:pc", request, state.copy(connection = Connection.Stale)),
        )
    }

    @Test fun browserContextAndUserinfoCannotBeDispatched() {
        val request = ExternalDownload("https://host.test/a.zip")
        for (protected in listOf(
            request.copy(cookies = "sid=secret"), request.copy(referrer = "https://origin.test/"),
            request.copy(headers = mapOf("Authorization" to "secret")),
            request.copy(url = "https://user:secret@host.test/a.zip"),
            request.copy(url = "https://host.test\\other/a.zip"),
        )) assertFalse(CaptureDeviceRules.canDispatch(protected))
    }

    @Test fun matchingDeviceRuleCannotDropRequiredHlsIntent() {
        val rules = "mp4=link:peer"
        val media = ExternalIntake.fromView(
            "https://host.test/play?name=stream.m3u8",
            fileName = "clip.mp4",
            hlsHint = "1",
        ).single()
        assertEquals("link:peer", CaptureDeviceRules.targetId(rules, media))
        assertFalse(CaptureDeviceRules.canDispatch(media))
        assertTrue(CaptureDeviceRules.canDispatch(media.copy(hlsHint = false)))
        assertTrue(CaptureDeviceRules.canDispatch(media.copy(url = "https://host.test/stream.M3U8?token=a")))
        assertTrue(CaptureDeviceRules.canDispatch(media.copy(url = "https://host.test/stream.m3u#chapter")))
    }

    @Test fun ambiguousMediaMarkerCannotFallThroughToCrossDeviceRouting() {
        val url = "https://host.test/play"
        val malformed = ExternalIntake.fromView(url, hlsHint = "true").single()
        assertFalse(CaptureDeviceRules.canDispatch(malformed))
        val conflicting = ExternalIntake.fromView("fluxdown://download?url=$url", hlsHint = "1").single()
        assertFalse(CaptureDeviceRules.canDispatch(conflicting))
    }

    @Test fun onlyMarkedBrowserFallbackContextCanBeDiscarded() {
        val request = ExternalIntake.fromView(
            "https://host.test/a.zip",
            referer = "https://host.test/page",
            headersJson = """{"User-Agent":"Fallback UA"}""",
            routingHintsJson = """{"pageReferrer":true,"fallbackUserAgent":true}""",
        ).single()
        assertTrue(CaptureDeviceRules.canDispatch(request))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(pageReferrerHint = false)))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(fallbackUserAgentHint = false)))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(cookies = "sid=1")))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(headers = request.headers + ("Referer" to request.referrer))))
    }

    @Test fun unknownCookieContextStaysLocalEvenWithMarkedFallbacks() {
        val request = ExternalIntake.fromView(
            "https://host.test/a.zip",
            referer = "https://host.test/page",
            headersJson = """{"User-Agent":"Fallback UA"}""",
            routingHintsJson = """{"pageReferrer":true,"fallbackUserAgent":true,"contextUnknown":true}""",
        ).single()
        assertFalse(CaptureDeviceRules.canDispatch(request))
    }

    @Test fun truncatedOrAmbiguousProtocolContextStaysLocal() {
        val protocol = "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip"
        fun withHeaders(json: String) = "$protocol&headers=" + URLEncoder.encode(json, "UTF-8")
        assertTrue(CaptureDeviceRules.canDispatch(ExternalIntake.fromView(protocol).single()))
        val cases = listOf(
            "$protocol&cookies=&%63ookies=sid%3Dhidden",
            "$protocol&saveDir=&dir=%2Flocal",
            "$protocol&url=https%3A%2F%2Fother.test%2Fb.zip",
            "$protocol&filename=${"x".repeat(ExternalIntake.MAX_NAME_LEN)}.zip",
            withHeaders("""{"Authorization":"${"x".repeat(ExternalIntake.MAX_HEADERS_JSON_LEN)}"}"""),
            withHeaders("""{"Authorization":"${"x".repeat(ExternalIntake.MAX_HEADER_VALUE_LEN + 1)}"}"""),
            withHeaders("""{"${"X".repeat(ExternalIntake.MAX_HEADER_KEY_LEN + 1)}":"secret"}"""),
            withHeaders((0..ExternalIntake.MAX_HEADERS).joinToString(",", "{", "}") { "\"X-$it\":\"secret\"" }),
            withHeaders("""{"Authorization":1}"""),
            withHeaders("""{"Authorization":"secret","Authoriz\u0061tion":""}"""),
            withHeaders("""{"Authorization":"secret","authorization":""}"""),
            withHeaders("""{"Invalid Header":"secret"}"""),
            withHeaders("""{"Authorization":"bad\r\nvalue"}"""),
        )
        for ((index, raw) in cases.withIndex()) {
            val request = ExternalIntake.fromView(raw).single()
            assertTrue("case $index", request.hasUnusableRoutingContext)
            assertFalse("case $index", CaptureDeviceRules.canDispatch(request))
        }
        val partiallyDecoded = ExternalIntake.fromView(withHeaders("""{"Authorization":"secret","bad":[]}""")).single()
        assertEquals(mapOf("Authorization" to "secret"), partiallyDecoded.headers)
        assertFalse(CaptureDeviceRules.canDispatch(partiallyDecoded))
    }

    @Test fun intentDoesNotTrustAmbiguousFallbackHintsOrDropAnOversizeFallbackHeader() {
        val url = "https://host.test/a.zip"
        val header = """{"User-Agent":"${"x".repeat(ExternalIntake.MAX_HEADER_VALUE_LEN + 1)}"}"""
        val truncated = ExternalIntake.fromView(url, headersJson = header, routingHintsJson = """{"fallbackUserAgent":true}""").single()
        assertEquals(ExternalIntake.MAX_HEADER_VALUE_LEN, truncated.headers.getValue("User-Agent").length)
        assertFalse(CaptureDeviceRules.canDispatch(truncated))

        val unmarked = ExternalIntake.fromView(
            url, userAgent = "Actual UA", routingHintsJson = """{"fallbackUserAgent":true}""",
        ).single()
        assertFalse(CaptureDeviceRules.canDispatch(unmarked))

        val ambiguous = ExternalIntake.fromView(
            url, referer = "https://origin.test/", routingHintsJson = """{"pageReferrer":false,"pageReferrer":true}""",
        ).single()
        assertFalse(CaptureDeviceRules.canDispatch(ambiguous))
    }

    @Test fun malformedOrUnsupportedEnvelopeContextIsNotReclassifiedAsPortable() {
        val malformed = ExternalIntake.fromView("https://host.test/a.zip", headersJson = "{broken").single()
        val unsupported = ExternalIntake.fromView("fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&method=POST").single()
        assertFalse(CaptureDeviceRules.canDispatch(malformed))
        assertFalse(CaptureDeviceRules.canDispatch(unsupported))
    }
}
