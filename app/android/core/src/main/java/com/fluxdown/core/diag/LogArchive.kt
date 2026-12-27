package com.fluxdown.core.diag

import java.io.File
import java.io.IOException
import java.io.Reader
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

/** 导出包里的一份文本；写入时逐行脱敏，不整份读进内存。 */
class LogText(val name: String, val open: () -> Reader) {
    constructor(name: String, file: File) : this(name, { file.reader() })
    constructor(name: String, text: String) : this(name, { text.reader() })
}

/** 日志导出包：主机打好的包原样并入，再附上外壳自己的日志。 */
object LogArchive {
    /**
     * 写出 [target]；中途失败不留下半个文件。
     *
     * @param base 主机给出的 zip，条目原样复制（主机已脱敏）；没有主机日志时为 null。
     * @throws IOException 读写失败，或 [base] 不是 zip（例如网络登录页返回的网页）。
     */
    fun write(target: File, base: File?, texts: List<LogText>) {
        val partial = File(target.path + ".tmp")
        try {
            ZipOutputStream(partial.outputStream().buffered()).use { out ->
                if (base != null) copyEntries(base, out)
                for (text in texts) {
                    out.putNextEntry(ZipEntry(text.name))
                    text.open().buffered().useLines { lines ->
                        for (line in lines) out.write((LogRedactor.redact(line) + "\n").toByteArray())
                    }
                    out.closeEntry()
                }
            }
            if (!partial.renameTo(target)) throw IOException("cannot replace the log archive")
        } finally {
            partial.delete()
        }
    }

    private fun copyEntries(base: File, out: ZipOutputStream) {
        var entries = 0
        ZipInputStream(base.inputStream().buffered()).use { input ->
            while (true) {
                val entry = input.nextEntry ?: break
                out.putNextEntry(ZipEntry(entry.name).apply { time = entry.time })
                input.copyTo(out)
                out.closeEntry()
                entries++
            }
        }
        if (entries == 0) throw IOException("the host did not return a log archive")
    }
}
