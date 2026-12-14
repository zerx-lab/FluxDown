package com.fluxdown.app.actions

import android.content.Intent
import android.net.Uri
import androidx.core.content.IntentCompat
import com.fluxdown.core.files.FileMime
import junit.framework.TestCase

class FileViewIntentTest : TestCase() {
    private val uri = Uri.parse("content://com.fluxdown.app.files/external_files/Download/Other/model")

    fun testUnknownFilesBypassDefaultViewer() {
        for (name in listOf("kokoro-v1_0.pth", "README", "模型  1.PTH")) {
            val mime = FileMime.resolve(name) { null }
            assertChooser(fileViewIntent(uri, mime))
            assertChooser(fileViewIntent(uri, mime) { true })
        }
    }

    fun testSupportedTypeKeepsDefaultViewer() {
        val view = fileViewIntent(uri, mimeForFile("data.zip")) { it.type == "application/zip" }
        assertViewer(view, "application/zip")
    }

    fun testUnsupportedTypeUsesChooserForNotificationAndRetry() {
        assertChooser(fileViewIntent(uri, "application/zip") { false })
        assertChooser(fileViewIntent(uri))
    }

    private fun assertChooser(chooser: Intent) {
        assertEquals(Intent.ACTION_CHOOSER, chooser.action)
        assertEquals(uri, chooser.clipData?.getItemAt(0)?.uri)
        assertReadOnly(chooser)
        val target = requireNotNull(IntentCompat.getParcelableExtra(chooser, Intent.EXTRA_INTENT, Intent::class.java))
        assertViewer(target, "*/*")
    }

    private fun assertViewer(view: Intent, mime: String) {
        assertEquals(Intent.ACTION_VIEW, view.action)
        assertEquals(uri, view.data)
        assertEquals(mime, view.type)
        assertReadOnly(view)
    }

    private fun assertReadOnly(intent: Intent) {
        assertTrue(intent.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION != 0)
        assertEquals(0, intent.flags and Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
    }
}
