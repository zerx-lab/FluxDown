package com.fluxdown.app.feature.newtask

import com.fluxdown.core.capture.CaptureDeviceRules
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.model.CloudDevice
import com.fluxdown.core.model.LinkDevice
import com.fluxdown.core.protocol.DeviceRules
import com.fluxdown.core.protocol.DispatchTarget
import com.fluxdown.core.store.HostState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CaptureDestinationTest {
    private val device = DispatchTarget(DispatchTarget.Kind.Link, "desktop", "Desktop", true, null, null)
    private val capture = ExternalDownload("https://x.test/archive.zip", routingTargetId = device.id)

    @Test fun unresolvedRuleDoesNotSelectTheHostOrAnAppearingDevice() {
        val form = NewDownloadState.create("", HostState(), capture)

        assertTrue(form.requiresCaptureDestination)
        assertNull(form.target(listOf(device)))

        form.chooseTarget(device.id)
        assertEquals(device, form.target(listOf(device)))
        assertNull(form.target(emptyList()))
        assertTrue(form.requiresCaptureDestination)

        form.chooseTarget(null)
        assertFalse(form.requiresCaptureDestination)
        assertNull(form.target(listOf(device)))
    }

    @Test fun inferredRuleDoesNotDispatchOtherLinksOrFallBackWhenItsDeviceDisappears() {
        val form = NewDownloadState.create("", HostState(), capture, targetId = device.id)
        assertEquals(device, form.target(listOf(device)))
        assertNull(form.target(emptyList()))
        assertTrue(form.requiresCaptureDestination)

        form.appendText("https://x.test/other.zip")
        assertFalse(form.remoteContextSupported())
        form.urlText = "https://x.test/other.zip"
        assertNull(form.target(listOf(device)))
        assertFalse(form.requiresCaptureDestination)
    }

    @Test fun inferredTransportControlsConfirmationAndSilentReadinessForPairedDevices() {
        for (linkOnline in listOf(false, true)) {
            val targets = DeviceRules.dispatchTargets(
                listOf(CloudDevice("desktop", "Desktop", null, isOnline = !linkOnline, isCurrent = false, appVersion = null)),
                listOf(LinkDevice("peer", "Desktop", null, online = linkOnline, cloudDeviceId = "desktop")),
                cloudPresenceKnown = true,
                localReady = true,
            )
            for (id in listOf("link:peer", "cloud:desktop")) {
                val form = NewDownloadState.create("", HostState(), capture.copy(routingTargetId = id), targetId = id)
                val inferred = requireNotNull(form.target(targets))
                val link = id.startsWith("link:")
                assertEquals(if (link) "peer" else null, inferred.linkRouteFingerprint)
                assertEquals(if (link) linkOnline else !linkOnline, inferred.online)
                assertEquals(!link || linkOnline, CaptureDeviceRules.readyForSilentDispatch(inferred))

                form.chooseTarget(id)
                val manual = requireNotNull(form.target(targets))
                assertEquals("cloud:desktop", manual.id)
                assertEquals(if (linkOnline) "peer" else null, manual.linkRouteFingerprint)
            }
        }
        assertFalse(CaptureDeviceRules.readyForSilentDispatch(device.copy(online = null)))
        assertFalse(CaptureDeviceRules.readyForSilentDispatch(device.copy(kind = DispatchTarget.Kind.Cloud, online = null)))
    }

    @Test fun routedCaptureRejectsEditedRequestSettingsButAllowsUnchangedBrowserUserAgent() {
        val fromBrowser = capture.copy(browserUserAgentFallback = true, headers = mapOf("user-agent" to "Browser"))
        val form = NewDownloadState.create("", HostState(), fromBrowser, targetId = device.id)
        assertTrue(form.remoteContextSupported())

        form.chooseTarget(null)
        form.advanced.cookie = "session=private"
        form.chooseTarget(device.id)
        assertFalse(form.remoteContextSupported())
        form.advanced.cookie = ""

        form.advanced.userAgent = "Custom agent"
        assertFalse(form.remoteContextSupported())
        form.advanced.userAgent = "Browser"
        assertTrue(form.remoteContextSupported())
    }

    @Test fun perLinkChecksumMustNotBeDiscardedByAnyRemoteSubmit() {
        val form = NewDownloadState.create("", HostState(), capture, targetId = device.id)
        form.urlText = "${capture.url}\n  out=archive.zip\n  checksum=sha-256=abcd"
        assertFalse(form.remoteContextSupported())

        form.chooseTarget(device.id)
        form.appendText("https://x.test/other.zip")
        assertFalse(form.remoteContextSupported())
        assertEquals("sha-256=abcd", form.buildRequests(false, "", "").first().checksum)

        form.urlText = "https://x.test/other.zip\n  out=other.zip"
        assertTrue(form.remoteContextSupported())
    }

    @Test fun regularRemoteBatchRejectsOneLinkWithAChecksum() {
        val form = NewDownloadState.create("https://x.test/one.zip\nhttps://x.test/two.zip\n  checksum=sha-256=abcd", HostState())
        form.chooseTarget(device.id)
        assertFalse(form.remoteContextSupported())
    }

    @Test fun unruledHttpManualDispatchCannotDiscardCapturedOrEditedRequestContext() {
        val plain = capture.copy(routingTargetId = null)
        val unportable = listOf(
            plain.copy(cookies = "session=private"),
            plain.copy(referrer = "https://origin.test/"),
            plain.copy(headers = mapOf("Authorization" to "Bearer private")),
            plain.copy(headers = mapOf("User-Agent" to "Explicit browser")),
            plain.copy(url = "https://user:password@x.test/archive.zip"),
            plain.copy(hasUnusableRoutingContext = true),
        )
        for (request in unportable) {
            val form = NewDownloadState.create("", HostState(), request)
            form.chooseTarget(device.id)
            assertFalse(form.remoteContextSupported())
        }

        val form = NewDownloadState.create(plain.url, HostState())
        form.chooseTarget(device.id)
        assertTrue(form.remoteContextSupported())
        form.advanced.httpUser = "user"
        form.advanced.httpPassword = "password"
        assertFalse(form.remoteContextSupported())
        form.advanced.reset()
        form.advanced.userAgent = "Custom client"
        assertFalse(form.remoteContextSupported())

        val fallback = plain.copy(browserUserAgentFallback = true, headers = mapOf("User-Agent" to "Browser"))
        val fromBrowser = NewDownloadState.create("", HostState(), fallback)
        fromBrowser.chooseTarget(device.id)
        assertTrue(fromBrowser.remoteContextSupported())
    }

    @Test fun manualDispatchOfContextFreeNonHttpCapturesDoesNotNeedRuleEligibility() {
        val requests = listOf(
            ExternalDownload("magnet:?xt=urn:btih:0123456789abcdef"),
            ExternalDownload("ed2k://|file|archive.zip|10|0123456789abcdef|/"),
            ExternalDownload("ftp://x.test/archive.zip"),
        )
        for (request in requests) {
            assertFalse(CaptureDeviceRules.canDispatch(request))
            val form = NewDownloadState.create("", HostState(), request)
            form.chooseTarget(device.id)
            assertTrue(form.remoteContextSupported())
            form.advanced.checksumHex = "ab".repeat(32)
            assertFalse(form.remoteContextSupported())
        }
    }

    @Test fun captureWithoutASourceSnapshotNeedsExplicitConfirmationOnReturn() {
        val form = NewDownloadState.create(
            "", HostState(), capture.copy(routingTargetId = null), requiresTargetChoice = true,
        )
        assertTrue(form.requiresCaptureDestination)
        form.chooseTarget(null)
        assertFalse(form.requiresCaptureDestination)
    }
}
