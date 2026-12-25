package com.fluxdown.core.capture

import com.fluxdown.core.capture.ExternalSaveDir.Checked
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.store.AgentPreferences
import com.fluxdown.core.store.HostState
import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class ExternalSaveDirTest {
    @get:Rule
    val temporary = TemporaryFolder()
    private val root: File get() = temporary.root.canonicalFile
    private val probed = ArrayList<String>()

    private fun policy(protected: File?, vararg private: File = arrayOf(temporary.newFolder("private"))) =
        ExternalSaveDir(private.toList(), protected) { path ->
            probed += path
            File(path).let { it.isDirectory || it.mkdirs() }
        }

    private fun confirm(file: File) = Checked(file.path, SaveDirState.Confirm)

    @Test fun usedDirectoriesInsideProtectedStorageAreReady() {
        val protected = temporary.newFolder("app-files").canonicalFile
        val used = File(protected, "Video")
        val policy = policy(protected)
        for (path in listOf(used, File(used, "nested/2026"))) {
            assertEquals(Checked(path.path, SaveDirState.Ready), policy.check(path.path, listOf(used.path)))
            assertTrue(path.isDirectory)
        }
        assertEquals(confirm(File(protected, "Video-other")), policy.check("$protected/Video-other", listOf(used.path)))
    }

    @Test fun escapesNeedConfirmationAndAreShownAsTheRealPath() {
        val trusted = temporary.newFolder("Download").canonicalFile
        val outside = temporary.newFolder("Download-other").canonicalFile
        val nested = File(outside, "real").apply { check(mkdir()) }
        val alias = Files.createSymbolicLink(File(trusted, "escape").toPath(), nested.toPath())
        val policy = policy(root)
        for (path in listOf("$outside/new", "$alias/../new", "$trusted/../Download-other/new")) {
            assertEquals(confirm(File(outside, "new")), policy.check(path, listOf(trusted.path)))
        }
        assertTrue(probed.isEmpty())
        assertFalse(File(outside, "new").exists())
    }

    @Test fun privateDataIsRejectedEvenUnderATrustedRoot() {
        val data = temporary.newFolder("data")
        val alias = Files.createSymbolicLink(File(root, "alias").toPath(), data.toPath())
        val policy = policy(root, data)
        for (path in listOf(data.canonicalPath, "$alias/files/new")) {
            assertEquals(Checked(path, SaveDirState.Unwritable), policy.check(path, listOf(root.path)))
        }
        assertTrue(probed.isEmpty())
    }

    @Test fun unusableDestinationsAreReportedAsGiven() {
        val file = File(root, "not-a-directory").apply { writeText("preserve") }
        val missing = File(root, "missing")
        val dangling = Files.createSymbolicLink(File(root, "dangling").toPath(), missing.toPath())
        val policy = policy(root)
        for (path in listOf(file.path, "$dangling/new", "relative/dir")) {
            assertEquals(Checked(path, SaveDirState.Unwritable), policy.check(path, listOf(root.path)))
        }
        assertEquals("preserve", file.readText())
        assertFalse(missing.exists())
    }

    @Test fun replaceableLocationsAlwaysNeedConfirmation() {
        val shared = temporary.newFolder("shared").canonicalFile
        val requested = File(shared, "new")
        assertEquals(confirm(requested), policy(null).check(requested.path, listOf(shared.path)))

        val protected = temporary.newFolder("app-files").canonicalFile
        val policy = policy(protected, temporary.newFolder("private-2"))
        assertEquals(confirm(requested), policy.check(requested.path, listOf(shared.path)))
        // 用户用过的目录后来被换成指向别处的链接。
        Files.move(shared.toPath(), File(root, "moved").toPath())
        Files.createSymbolicLink(shared.toPath(), protected.toPath())
        assertEquals(confirm(File(protected, "new")), policy.check(requested.path, listOf(shared.path)))
        assertTrue(probed.isEmpty())
    }

    @Test fun trustedRootsComeFromTheHostAndItsPreferences() {
        val categories = """[{"saveDir":"/all","isBuiltin":true,"builtinType":"all"},{"saveDir":"/video"},{"saveDir":""}]"""
        val state = HostState(
            config = mapOf("default_save_dir" to "/d"),
            preferences = AgentPreferences.parse(
                jsonObject("values" to jsonObject("custom_categories" to categories, "download.last_save_dir" to "/last")).toJson(),
            ),
        )
        assertEquals(listOf("/d", "/video", "/last"), ExternalSaveDir.trustedRoots(state))
        assertEquals(emptyList<String>(), ExternalSaveDir.trustedRoots(HostState()))
    }
}
