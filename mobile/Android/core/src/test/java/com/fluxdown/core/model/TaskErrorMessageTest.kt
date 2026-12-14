package com.fluxdown.core.model

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class TaskErrorMessageTest {
    @Test
    fun mapsEngineMessagesToKeys() {
        assertEquals(
            "taskErrorPostOnlyEndpoint",
            TaskErrorMessage.match("This link only accepts POST requests (HTTP 405); start the download from the browser")?.i18nKey,
        )
        assertEquals(
            "taskErrorPostOnlyResume",
            TaskErrorMessage.match("  This task was started by a browser POST request and cannot be resumed; start it again from the browser\n")?.i18nKey,
        )
        assertEquals(
            "taskErrorBrowserOnlyResume",
            TaskErrorMessage.match("This task was started from a browser-only link (blob:/data:) and cannot be resumed; start it again from the browser")?.i18nKey,
        )
        assertEquals(
            "taskErrorBrowserHandoffSourceMissing",
            TaskErrorMessage.match("The downloaded file was moved or deleted before archiving")?.i18nKey,
        )
        assertEquals(
            "taskErrorUnexpectedHtml",
            TaskErrorMessage.match(" server returned HTML page (Content-Type: text/html), redirected to /login\n")?.i18nKey,
        )
        assertEquals(
            "taskErrorHtmlChanged",
            TaskErrorMessage.match("the server did not return a complete HTML page; nothing was saved")?.i18nKey,
        )
        assertEquals(
            "taskErrorUnverifiedSource",
            TaskErrorMessage.match("download address changed; the existing partial file was kept because the new source could not be verified")?.i18nKey,
        )
    }

    @Test
    fun hlsReplacementErrorsMatchOnlyCompleteDiagnostics() {
        for ((raw, key) in listOf(
            "replacement URL did not return an HLS playlist or a recognizable file" to "taskErrorHlsReplacementInvalid",
            "replacement HLS playlist exceeds 16 MiB" to "taskErrorHlsReplacementTooLarge",
        )) {
            assertEquals(key, TaskErrorMessage.match(" $raw\n")?.i18nKey)
            assertNull(TaskErrorMessage.match("$raw (extra detail)"))
        }
    }

    @Test
    fun unrelatedMessagePassesThrough() {
        assertNull(TaskErrorMessage.match("connection reset"))
        assertNull(TaskErrorMessage.match("This link only accepts POST requests (HTTP 405); start the download from the browser."))
        assertNull(TaskErrorMessage.match("the server did not return a complete HTML page; nothing was saved."))
    }
}
