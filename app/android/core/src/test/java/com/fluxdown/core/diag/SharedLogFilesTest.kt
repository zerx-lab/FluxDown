package com.fluxdown.core.diag

import java.io.File
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class SharedLogFilesTest {
    @get:Rule val folder = TemporaryFolder()

    private fun log(root: File, name: String, modified: Long = 1_000_000) = File(root, name).apply {
        parentFile?.mkdirs()
        writeText("diagnostic data")
        setLastModified(modified)
    }

    @Test
    fun cleanupDeletesOnlyRecognizedLegacyLogFiles() {
        val noBackup = folder.newFolder()
        val files = folder.newFolder()
        val legacy = listOf(
            log(noBackup, "diagnostics/app-events.log.1"),
            log(files, "fluxdown/logs/fluxdown_2025-01-02.1.log"),
            log(files, "fluxdown/agent/logs/agent.log"),
        )
        val retained = listOf(
            log(noBackup, "diagnostics/redacted/app-events.log"),
            log(files, "fluxdown/diagnostic-logs/engine/fluxdown_2025-01-02.log"),
            log(files, "fluxdown/logs/notes.txt"),
            log(files, "fluxdown/agent/logs/other/agent.log"),
        )
        repeat(2) { SharedLogFiles.removeLegacy(noBackup, files) { throw it } }

        legacy.forEach { assertFalse(it.path, it.exists()) }
        retained.forEach { assertTrue(it.path, it.isFile) }
    }

    @Test
    fun cancellingRemovesOnlyFoldersCreatedForLogs() {
        val documents = folder.newFolder("Documents")
        val logs = File(documents, "FluxDown/Logs")

        val created = SharedLogFiles.create(logs)
        assertTrue(logs.isDirectory)
        assertEquals(listOf(logs, logs.parentFile), created)
        created?.forEach { it.delete() }
        assertEquals(emptyList<File>(), documents.listFiles().orEmpty().toList())

        File(documents, "FluxDown").mkdir()
        assertEquals(listOf(logs), SharedLogFiles.create(logs))
        assertEquals(emptyList<File>(), SharedLogFiles.create(logs))
    }

    @Test
    fun aFileInTheWayFailsAndIsKept() {
        val file = File(folder.newFolder("Documents"), "FluxDown").apply { writeText("mine") }
        assertNull(SharedLogFiles.create(File(file, "Logs")))
        assertEquals("mine", file.readText())
    }

    @Test
    fun engineLogsAreTheTwoLatestInOrder() {
        val root = folder.newFolder()
        log(root, "fluxdown_2025-01-01.log", modified = 1_000_000)
        val older = log(root, "fluxdown_2025-01-02.log", modified = 2_000_000)
        val newer = log(root, "fluxdown_2025-01-03.log", modified = 3_000_000)
        log(root, "other.log", modified = 4_000_000)

        assertEquals(listOf(older, newer), SharedLogFiles.engineLogs(root))
        assertEquals(emptyList<File>(), SharedLogFiles.engineLogs(File(root, "missing")))
    }

    @Test
    fun snapshotKeepsCompleteLinesAcrossRotations() {
        val rotated = folder.newFile().apply { writeText("discard\nold\n") }
        val current = folder.newFile().apply { writeText("前缀\nnew\npartial") }
        val result = SharedLogFiles.snapshot(listOf(rotated, current), maxTailBytes = 13)
        assertEquals("discard\nold\nnew\n", result?.decodeToString())
        assertEquals("old\n", SharedLogFiles.snapshot(listOf(rotated), maxTailBytes = 4)?.decodeToString())
    }

    @Test
    fun missingFilesAreSkipped() {
        val missing = File(folder.root, "missing.log")
        val current = folder.newFile().apply { writeText("new\n") }
        assertEquals("new\n", SharedLogFiles.snapshot(listOf(missing, current))?.decodeToString())
        assertNull(SharedLogFiles.snapshot(listOf(missing)))
    }

    @Test
    fun failedPromotionPreservesLastCompleteCopyThroughRetry() {
        val files = mutableMapOf("current" to "last complete", "previous" to "older", "pending" to "new")
        var failPromotion = true
        fun promote() = SharedLogFiles.promote(
            "pending", "current".takeIf(files::containsKey), "previous", "current", "previous",
            delete = { files.remove(it) },
            rename = { source, target ->
                if (source == "pending" && failPromotion) throw IOException("provider stopped")
                files[target] = checkNotNull(files.remove(source))
            },
        )

        try {
            promote()
            fail("Expected promotion to fail")
        } catch (_: IOException) {
            assertEquals(mapOf("previous" to "last complete", "pending" to "new"), files)
        }
        failPromotion = false
        promote()
        assertEquals(mapOf("previous" to "last complete", "current" to "new"), files)
    }
}
