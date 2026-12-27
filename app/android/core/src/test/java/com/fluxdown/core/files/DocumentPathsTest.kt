package com.fluxdown.core.files

import java.io.ByteArrayInputStream
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DocumentPathsTest {
    private val primary = File("/storage/emulated/0")
    private val download = File("/storage/emulated/0/Download")
    private val volumes = listOf(primary, File("/storage/ABCD-1234"))

    private fun resolve(id: String, authority: String = DocumentPaths.EXTERNAL_STORAGE) =
        DocumentPaths.resolve(authority, id, primary, download, volumes)

    @Test
    fun mapsVolumesToRealPaths() {
        assertEquals(DocumentLocation.Local("/storage/emulated/0"), resolve("primary:"))
        assertEquals(DocumentLocation.Local("/storage/emulated/0/我的 下载/a:b"), resolve("primary:我的 下载/a:b"))
        assertEquals(DocumentLocation.Local("/storage/emulated/0/Documents/x"), resolve("home:x"))
        assertEquals(DocumentLocation.Local("/storage/ABCD-1234/Movies"), resolve("abcd-1234:Movies"))
    }

    @Test
    fun removedVolumeIsNotReplacedByAnotherFolder() {
        assertEquals(DocumentLocation.Unmounted("FFFF-0000"), resolve("FFFF-0000:Movies"))
    }

    @Test
    fun locationsWithoutAFilePathAreReported() {
        assertEquals(DocumentLocation.NoPath, resolve("primary:../../data"))
        assertEquals(DocumentLocation.NoPath, resolve("garbage"))
        assertEquals(DocumentLocation.NoPath, resolve("primary:x", "com.google.android.apps.docs.storage"))
        assertEquals(DocumentLocation.NoPath, resolve("msd:42", DocumentPaths.DOWNLOADS))
        assertEquals(DocumentLocation.Local("/storage/emulated/0/Download/x"), resolve("raw:/storage/emulated/0/Download/x", DocumentPaths.DOWNLOADS))
        assertEquals(DocumentLocation.Local(download.path), resolve("downloads", DocumentPaths.DOWNLOADS))
    }

    @Test
    fun readingStopsOneByteAfterTheLimit() {
        val data = ByteArray(40_000) { 1 }
        assertEquals(20_001, ImportText.readAtMost(ByteArrayInputStream(data), 20_000).size)
        assertEquals(40_000, ImportText.readAtMost(ByteArrayInputStream(data), 40_000).size)
    }

    @Test
    fun decodesUnicodeTextAndRejectsBinary() {
        assertEquals("链接", ImportText.decode("链接".toByteArray()))
        assertEquals("a", ImportText.decode(byteArrayOf(0xEF.toByte(), 0xBB.toByte(), 0xBF.toByte(), 'a'.code.toByte())))
        assertEquals("a", ImportText.decode(byteArrayOf(0xFF.toByte(), 0xFE.toByte(), 'a'.code.toByte(), 0)))
        assertEquals("", ImportText.decode(ByteArray(0)))
        assertNull(ImportText.decode("中文".toByteArray(charset("GBK"))))
        assertNull(ImportText.decode(byteArrayOf('a'.code.toByte(), 0, 'b'.code.toByte())))
    }
}
