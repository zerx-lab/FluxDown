package com.fluxdown.app.feature.settings.diagnostics

import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.nio.file.Files
import java.nio.file.StandardOpenOption.CREATE_NEW

internal enum class StorageProbeResult { Writable, WriteFailed, CleanupFailed }

internal fun probeStorage(
    probe: File,
    write: (OutputStream) -> Unit = { it.write(0) },
    remove: (File) -> Boolean = File::delete,
): StorageProbeResult {
    var created = false
    var removed = false
    val result = try {
        Files.newOutputStream(probe.toPath(), CREATE_NEW).use { stream ->
            created = true
            write(stream)
        }
        StorageProbeResult.Writable
    } catch (_: IOException) {
        StorageProbeResult.WriteFailed
    } catch (_: SecurityException) {
        StorageProbeResult.WriteFailed
    } finally {
        if (created) {
            removed = try {
                remove(probe)
            } catch (_: SecurityException) {
                false
            }
        }
    }
    return if (created && !removed) StorageProbeResult.CleanupFailed else result
}
