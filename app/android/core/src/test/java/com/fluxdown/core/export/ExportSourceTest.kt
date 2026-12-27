package com.fluxdown.core.export

import java.io.File
import java.io.FileNotFoundException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

/** 移动模式依赖它：没有核对过的内容不能删除。 */
class ExportSourceTest {
    @get:Rule val folder = TemporaryFolder()

    private fun file(path: String, text: String): File =
        File(folder.root, path).apply {
            parentFile!!.mkdirs()
            writeText(text)
        }

    @Test fun singleFile() {
        val source = ExportSource.scan(file("a.bin", "12345"))
        assertFalse(source.isDirectory)
        assertEquals(5L, source.total)
        assertEquals(source.root, source.file(source.items.single()))
        assertTrue(source.delete())
        assertFalse(source.root.exists())
    }

    @Test fun foldersComeBeforeTheirContents() {
        file("set/b/2.bin", "22")
        file("set/a.bin", "1")
        File(folder.root, "set/empty").mkdirs()
        val source = ExportSource.scan(File(folder.root, "set"))
        assertTrue(source.isDirectory)
        assertEquals(listOf("", "a.bin", "b", "b/2.bin", "empty"), source.items.map { it.path })
        assertEquals("b" to "2.bin", source.items[3].let { it.parent to it.name })
        assertEquals(3L, source.total)
    }

    @Test fun changesDuringTheCopyAreDetected() {
        val item = file("set/a.bin", "1")
        val source = ExportSource.scan(File(folder.root, "set"))
        assertTrue(source.unchanged())
        item.writeText("changed")
        assertFalse(source.unchanged())
        item.delete()
        assertFalse(source.unchanged())
    }

    @Test fun filesAddedLaterAreNotDeleted() {
        val copied = file("set/sub/a.bin", "1")
        val source = ExportSource.scan(File(folder.root, "set"))
        val added = file("set/sub/later.bin", "2")
        assertFalse(source.delete())
        assertFalse(copied.exists())
        assertTrue(added.exists())
    }

    @Test fun onlyAMissingSourceOnAMountedVolumeCountsAsDeleted() {
        val copied = file("card/set/a.bin", "1")
        val card = File(folder.root, "card")
        val set = File(card, "set")
        assertFalse(ExportSource.isDeleted(set, volume = null))
        copied.delete()
        assertTrue(ExportSource.isDeleted(set, card))
        set.delete()
        assertTrue(ExportSource.isDeleted(set, card))
        assertFalse(ExportSource.isDeleted(set, volume = File(folder.root, "ejected")))
    }

    @Test fun missingSourceIsAnError() {
        assertThrows(FileNotFoundException::class.java) { ExportSource.scan(File(folder.root, "gone")) }
    }
}
