package com.fluxdown.app.feature.settings.diagnostics

import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class StorageProbeTest {
    @get:Rule val folder = TemporaryFolder()

    @Test
    fun successRequiresActualDataAndLeavesNoProbe() {
        val file = folder.root.resolve("probe")
        val result = probeStorage(file, remove = {
            assertTrue(it.length() > 0)
            it.delete()
        })
        assertEquals(StorageProbeResult.Writable, result)
        assertFalse(file.exists())
    }

    @Test
    fun failedWriteStillRemovesTheCreatedFile() {
        val file = folder.root.resolve("probe")
        val result = probeStorage(file, write = { throw IOException("disk full") })
        assertEquals(StorageProbeResult.WriteFailed, result)
        assertFalse(file.exists())
    }

    @Test
    fun cleanupFailureTakesPriorityEvenAfterWriteFailure() {
        val file = folder.root.resolve("probe")
        assertEquals(StorageProbeResult.CleanupFailed, probeStorage(file, remove = { false }))
        assertTrue(file.exists())
        val second = folder.root.resolve("second")
        val result = probeStorage(second, write = { throw IOException("disk full") }, remove = { throw SecurityException() })
        assertEquals(StorageProbeResult.CleanupFailed, result)
        assertTrue(second.exists())
    }

    @Test
    fun neverOverwritesOrDeletesACollisionOrCreatesMissingParents() {
        val existing = folder.newFile("probe").apply { writeText("keep me") }
        assertEquals(StorageProbeResult.WriteFailed, probeStorage(existing))
        assertEquals("keep me", existing.readText())
        val missing = folder.root.resolve("missing")
        assertEquals(StorageProbeResult.WriteFailed, probeStorage(missing.resolve("probe")))
        assertFalse(missing.exists())
    }
}
