package com.fluxdown.app.feature.newtask

import com.fluxdown.core.capture.ExternalDownload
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

    @Test fun captureWithoutASourceSnapshotNeedsExplicitConfirmationOnReturn() {
        val form = NewDownloadState.create(
            "", HostState(), capture.copy(routingTargetId = null), requiresTargetChoice = true,
        )
        assertTrue(form.requiresCaptureDestination)
        form.chooseTarget(null)
        assertFalse(form.requiresCaptureDestination)
    }
}
