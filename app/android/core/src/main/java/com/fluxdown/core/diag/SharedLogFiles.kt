package com.fluxdown.core.diag

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.file.DirectoryIteratorException
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS

/** 共享日志目录的内容来自哪些文件、取多少，以及怎样替换旧的一份。 */
object SharedLogFiles {
    /** 每个来源文件最多取末尾这么多字节。 */
    private const val MAX_TAIL_BYTES = 256 * 1024

    private val ENGINE_NAME = Regex("""fluxdown_\d{4}-\d{2}-\d{2}(?:\.\d+)?\.log""")
    private const val NEWLINE = '\n'.code.toByte()

    /** 引擎在 [directory] 里最近的两份日志，旧的在前。 */
    fun engineLogs(directory: File): List<File> =
        directory.listFiles().orEmpty()
            .filter { it.isFile && ENGINE_NAME.matches(it.name) }
            .sortedWith(compareBy<File> { it.lastModified() }.thenByDescending { it.name })
            .takeLast(2)

    /** 轮转文件 `<name>.1` 与当前文件，旧的在前；不检查是否存在。 */
    fun rotated(directory: File, name: String): List<File> = listOf(File(directory, "$name.1"), File(directory, name))

    /** 依次取各文件末尾的完整行；没有内容时为 null。不存在或读取期间被截断的文件跳过。 */
    fun snapshot(files: List<File>, maxTailBytes: Int = MAX_TAIL_BYTES): ByteArray? {
        val out = ByteArrayOutputStream()
        for (file in files) {
            try {
                RandomAccessFile(file, "r").use { input ->
                    val length = input.length()
                    val start = (length - maxTailBytes).coerceAtLeast(0)
                    input.seek((start - 1).coerceAtLeast(0))
                    val startsOnLine = start == 0L || input.readByte() == NEWLINE
                    val bytes = ByteArray((length - start).toInt())
                    input.readFully(bytes)
                    val first = if (startsOnLine) 0 else bytes.indexOf(NEWLINE).let { if (it >= 0) it + 1 else bytes.size }
                    val end = bytes.lastIndexOf(NEWLINE) + 1
                    if (end > first) out.write(bytes, first, end - first)
                }
            } catch (_: IOException) {
                // 见函数说明。
            }
        }
        return if (out.size() == 0) null else out.toByteArray()
    }

    /** 建好 [directory]。返回原来没有、这次才建的各级，先深后浅：不要了可以依次删除，不会碰到原有的东西。建不成时为 null。 */
    fun create(directory: File): List<File>? {
        val missing = generateSequence(directory) { it.parentFile }.takeWhile { !it.exists() }.toList()
        return missing.takeIf { directory.mkdirs() || directory.isDirectory }
    }

    /** 用写完的 [staged] 替换 [current]。[current] 先改名为上一份，所以中途失败也总有一份完整的。 */
    fun <Document> promote(
        staged: Document,
        current: Document?,
        previous: Document?,
        name: String,
        previousName: String,
        delete: (Document) -> Unit,
        rename: (Document, String) -> Unit,
    ) {
        if (current != null) {
            previous?.let(delete)
            rename(current, previousName)
        }
        rename(staged, name)
    }

    /** 删除旧版本留在内部目录、没有脱敏的日志。只删认得的文件名，不删目录，不碰现在的日志，不跟随链接。 */
    fun removeLegacy(noBackup: File, files: File, onFailure: (Exception) -> Unit) {
        clean(noBackup, "diagnostics", onFailure) { it == "app-events.log" || it == "app-events.log.1" }
        clean(files, "fluxdown/agent/logs", onFailure) { it == "agent.log" || it == "agent.log.1" }
        clean(files, "fluxdown/logs", onFailure, ENGINE_NAME::matches)
    }

    private fun clean(root: File, relative: String, onFailure: (Exception) -> Unit, matches: (String) -> Boolean) {
        try {
            val directory = File(root.canonicalFile, relative)
            if (directory.canonicalFile != directory || !Files.isDirectory(directory.toPath(), NOFOLLOW_LINKS)) return
            Files.newDirectoryStream(directory.toPath()).use { entries ->
                for (entry in entries) {
                    if (!matches(entry.fileName.toString()) || !Files.isRegularFile(entry, NOFOLLOW_LINKS)) continue
                    try {
                        Files.deleteIfExists(entry)
                    } catch (e: IOException) {
                        onFailure(e)
                    }
                }
            }
        } catch (e: IOException) {
            onFailure(e)
        } catch (e: SecurityException) {
            onFailure(e)
        } catch (e: DirectoryIteratorException) {
            onFailure(e)
        }
    }
}
