package com.fluxdown.core.files

import java.io.File
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class LocalDirectoriesTest {
    @get:Rule
    val temporary = TemporaryFolder()

    private val primary = File("/storage/emulated/0")
    private val volumes = listOf(primary, File("/storage/ABCD-1234"))
    private val appRoots = listOf(
        File("/storage/emulated/0/Android/data/com.fluxdown.app"),
        File("/storage/ABCD-1234/Android/data/com.fluxdown.app"),
        File("/data/user/0/com.fluxdown.app/files"),
    )

    @Test
    fun preparingCreatesNestedFoldersAndLeavesNoProbeFile() {
        val directory = File(temporary.root, "我的 下载/视频 文件")
        assertEquals(directory.absolutePath, prepareLocalDirectory(File(temporary.root, "x/../我的 下载/视频 文件/.").path))
        assertEquals(emptyList<File>(), directory.listFiles()!!.toList())
        assertFalse(File(temporary.root, "x").exists())
    }

    @Test
    fun writableCheckRemovesOnlyTheFoldersItCreated() {
        val existing = temporary.newFolder("Download")
        assertTrue(isLocalDirectoryWritable(File(existing, "a/b/c").path))
        assertEquals(emptyList<File>(), existing.listFiles()!!.toList())
        assertTrue(isLocalDirectoryWritable(existing.path))
        assertTrue(existing.isDirectory)
    }

    @Test
    fun filesAreNeverTreatedAsDirectories() {
        val file = temporary.newFile("taken")
        file.writeText("keep")
        assertFalse(isLocalDirectoryWritable(file.path))
        assertFalse(isLocalDirectoryWritable(File(file, "child").path))
        assertThrows(IOException::class.java) { listLocalDirectories(file.path) }
        assertThrows(IOException::class.java) { createChildDirectory(temporary.root.path, "taken") }
        assertEquals("keep", file.readText())
    }

    @Test
    fun blankRelativeAndInvalidPathsAreRejected() {
        for (path in listOf("", "  ", "Download", "../Download", "/invalid\u0000path")) {
            assertThrows(path, IOException::class.java) { normalizedLocalDirectory(path) }
            assertFalse(path, isLocalDirectoryWritable(path))
        }
    }

    @Test
    fun listingShowsOnlyVisibleFoldersInCaseInsensitiveOrder() {
        val parent = temporary.newFolder("listing")
        for (name in listOf("zoo", "Beta", ".hidden", "alpha", "中文")) assertTrue(File(parent, name).mkdir())
        File(parent, "aardvark.txt").writeText("file")
        assertEquals(listOf("alpha", "Beta", "zoo", "中文"), listLocalDirectories(parent.path).map { it.name })
        assertThrows(IOException::class.java) { listLocalDirectories(File(parent, "missing").path) }
    }

    @Test
    fun missingFolderFallsBackToTheClosestExistingParent() {
        val existing = temporary.newFolder("Download")
        assertEquals(existing, nearestExistingDirectory(File(existing, "gone/deeper").path))
        assertNull(nearestExistingDirectory("relative/path"))
    }

    @Test
    fun newFolderNamesCannotEscapeTheParent() {
        val parent = temporary.newFolder("parent")
        assertEquals(File(parent, "新建").path, createChildDirectory(parent.path, " 新建 "))
        assertEquals(File(parent, "新建").path, createChildDirectory(parent.path, "新建"))
        for (name in listOf(".", "..", "a/b", "x\u0000y")) assertEquals(name, FolderNameError.Invalid, validateFolderName(name))
        assertEquals(FolderNameError.Blank, validateFolderName("  "))
        assertEquals(FolderNameError.TooLong, validateFolderName("中".repeat(86)))
    }

    @Test
    fun otherAppsFoldersAreProtectedButOwnFoldersAreNot() {
        for (path in listOf("/storage/emulated/0/Android/data", "/sdcard/Android/obb/com.other.app", "/storage/ABCD-1234/Android/data")) {
            assertTrue(path, isProtectedAppDataPath(path, primary, volumes, appRoots))
        }
        for (path in listOf("/storage/emulated/0/Android/media", "/sdcard/Android/data/com.fluxdown.app/files", "/sdcard/Download")) {
            assertFalse(path, isProtectedAppDataPath(path, primary, volumes, appRoots))
        }
    }

    @Test
    fun sharedAccessFollowsVolumesAndAliasesNotStringPrefixes() {
        for (path in listOf("/storage", "/sdcard", "/storage/self/primary/Download", "/sdcard/Download/../视频", "/storage/ABCD-1234/x")) {
            assertTrue(path, isSharedStorageAccessPath(path, primary, volumes, appRoots))
        }
        for (path in listOf(
            "/storage/emulated/01/Download",
            "/storage/ABCD-12345/x",
            "/sdcard-backup",
            "/sdcard/../private",
            "/storage/emulated/0/Android/data/com.fluxdown.app/files/Download",
            "relative",
        )) {
            assertFalse(path, isSharedStorageAccessPath(path, primary, volumes, appRoots))
        }
    }

    @Test
    fun removableRootIsKnownEvenWhenTheVolumeIsGone() {
        assertEquals(File("/storage/ABCD-1234"), removableVolumeRoot("/storage/ABCD-1234/Movies/a.mkv", primary))
        assertEquals(File("/storage/ABCD-1234"), removableVolumeRoot("/storage/ABCD-1234", primary))
        for (path in listOf("/sdcard/Download", "/storage/self/primary/x", "/storage/emulated/0", "/storage/emulated/10/x", "/storage", "/data/x")) {
            assertNull(path, removableVolumeRoot(path, primary))
        }
    }
}
