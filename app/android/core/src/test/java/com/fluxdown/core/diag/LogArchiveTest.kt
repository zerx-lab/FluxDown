package com.fluxdown.core.diag

import java.io.File
import java.io.IOException
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class LogArchiveTest {
    @get:Rule val folder = TemporaryFolder()

    @Test fun keepsHostEntriesAndRedactsOwnText() {
        val base = File(folder.root, "engine.zip")
        ZipOutputStream(base.outputStream()).use {
            it.putNextEntry(ZipEntry("agent/logs/agent.log"))
            it.write(byteArrayOf(1, 0, -1))
        }
        val target = File(folder.root, "logs.zip")

        LogArchive.write(target, base, listOf(LogText("android/app-events.log", "start\nCookie: sid=1")))

        ZipFile(target).use { zip ->
            fun read(name: String) = zip.getInputStream(zip.getEntry(name)).readBytes()
            assertArrayEquals(byteArrayOf(1, 0, -1), read("agent/logs/agent.log"))
            assertEquals("start\nCookie: [REDACTED]\n", String(read("android/app-events.log")))
        }
    }

    @Test fun rejectsResponseThatIsNotAnArchive() {
        val base = folder.newFile("engine.zip").apply { writeText("<html>sign in</html>") }
        val target = File(folder.root, "logs.zip")

        assertThrows(IOException::class.java) { LogArchive.write(target, base, emptyList()) }

        assertEquals(listOf("engine.zip"), folder.root.list()!!.toList())
    }
}
