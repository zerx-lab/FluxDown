package com.fluxdown.app.feature.newtask

import com.fluxdown.core.capture.ExternalDownload
import org.junit.Assert.assertEquals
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

    @Test fun mediaIntentFollowsEachCapturedUrlAcrossRenameRetryAndReplacement() {
        val form = form("")
        val first = "https://cdn.example/play?sign=a%2Fb"
        val second = "https://cdn.example/play?sign=second"
        form.addExternal(ExternalDownload(first, hlsHint = true))
        form.rename = "renamed.mp4"
        assertEquals(true, form.buildRequests(false, "", "").single().hlsHint)

        form.addExternal(ExternalDownload("https://cdn.example/clip.mp4"))
        form.addExternal(ExternalDownload(second, hlsHint = true))
        assertEquals(listOf(true, false, true), form.buildRequests(true, "", "").map { it.hlsHint })
        form.keepOnly(setOf(second))
        assertEquals(true, form.buildRequests(false, "", "").single().hlsHint)
        form.urlText = "https://cdn.example/play?sign=changed"
        assertEquals(false, form.buildRequests(false, "", "").single().hlsHint)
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
}
