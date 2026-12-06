package com.fluxdown.app.feature.newtask

import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

class NewDownloadStateFilenameTest {
    private fun form(prefill: String) = NewDownloadState(
        prefill = prefill,
        defaultSaveDir = "/dl",
        offeredSaveDir = "/dl",
        defaultQueueId = "",
        defaultSegments = 0,
    )

    @Test fun inferredNameIsDisplayedWithoutOverridingHostDetection() {
        val cases = listOf(
            "https://example.com/%E4%B8%8B%E8%BD%BD%20%20%F0%9F%A7%AA.tar.gz?token=123" to "下载  🧪.tar.gz",
            "https://example.com/%FF.7z.001" to "%FF.7z.001",
            "https://example.com/${"ملف".repeat(60)}.zip" to "${"ملف".repeat(60)}.zip",
            "https://example.com/" to "",
        )
        for ((url, expected) in cases) {
            val form = form(url)
            assertEquals(expected, form.displayedFileName)
            assertEquals("", form.buildRequests(false, "", "").single().fileName)
            assertNull(form.dispatchItems().single().fileName)
        }
    }

    @Test fun clearingManualNameUsesLatestCaptureForSameLink() {
        val url = "https://example.com/fallback.zip"
        val form = form(url)
        assertEquals("fallback.zip", form.displayedFileName)

        form.rename = " manual.zip "
        form.addExternal(ExternalDownload(url, fileName = "capture.zip"))
        assertEquals(" manual.zip ", form.displayedFileName)
        assertEquals("manual.zip", form.buildRequests(false, "", "").single().fileName)
        assertEquals("manual.zip", form.dispatchItems().single().fileName)

        form.rename = ""
        assertEquals("capture.zip", form.displayedFileName)
        assertEquals("capture.zip", form.buildRequests(false, "", "").single().fileName)
        assertEquals("capture.zip", form.dispatchItems().single().fileName)
    }

    @Test fun batchPreservesPerEntryNamesEvenAfterEditingSingleton() {
        val url = "https://example.com/one.zip"
        val form = form("$url\n  out=one-custom.zip")
        assertEquals("one-custom.zip", form.displayedFileName)
        form.rename = "one-edited.zip"
        form.appendText("https://example.com/two.zip\n  out=two-custom.zip")

        val expected = listOf("one-custom.zip", "two-custom.zip")
        assertEquals(expected, form.buildRequests(false, "", "").map { it.fileName })
        assertEquals(expected, form.dispatchItems().map { it.fileName })
    }

    @Test fun lossyCaptureCanBeConfirmedLocallyWithoutEnablingRemoteDispatch() {
        val form = form("")
        val request = ExternalIntake.fromView(
            "fluxdown://download?url=https://x.test/a.zip&filename=capture.zip&cookies=sid%3Dfirst&cookies=sid%3Dsecond",
        )!!
        form.addExternal(request)
        assertFalse(form.remoteContextSupported())
        val local = form.buildRequests(false, "", "").single()
        assertEquals("https://x.test/a.zip", local.url)
        assertEquals("capture.zip", local.fileName)
        assertEquals("sid=first", local.cookies)
    }
}
