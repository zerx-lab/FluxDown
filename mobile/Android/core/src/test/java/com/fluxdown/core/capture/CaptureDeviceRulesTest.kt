package com.fluxdown.core.capture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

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

    @Test fun browserContextAndUserinfoCannotBeDispatched() {
        val request = ExternalDownload("https://host.test/a.zip")
        for (protected in listOf(
            request.copy(cookies = "sid=secret"), request.copy(referrer = "https://origin.test/"),
            request.copy(headers = mapOf("Authorization" to "secret")),
            request.copy(url = "https://user:secret@host.test/a.zip"),
            request.copy(url = "https://host.test\\other/a.zip"),
        )) assertFalse(CaptureDeviceRules.canDispatch(protected))
    }

    @Test fun onlyMarkedBrowserFallbackContextCanBeDiscarded() {
        val request = ExternalIntake.fromView(
            "https://host.test/a.zip",
            referer = "https://host.test/page",
            headersJson = """{"User-Agent":"Fallback UA"}""",
            routingHintsJson = """{"pageReferrer":true,"fallbackUserAgent":true}""",
        )!!
        assertTrue(CaptureDeviceRules.canDispatch(request))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(pageReferrerHint = false)))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(fallbackUserAgentHint = false)))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(cookies = "sid=1")))
        assertFalse(CaptureDeviceRules.canDispatch(request.copy(headers = request.headers + ("Referer" to request.referrer))))
    }

    @Test fun malformedOrUnsupportedEnvelopeContextIsNotReclassifiedAsPortable() {
        val malformed = ExternalIntake.fromView("https://host.test/a.zip", headersJson = "{broken")!!
        val unsupported = ExternalIntake.fromView("fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&method=POST")!!
        assertFalse(CaptureDeviceRules.canDispatch(malformed))
        assertFalse(CaptureDeviceRules.canDispatch(unsupported))
    }
}
