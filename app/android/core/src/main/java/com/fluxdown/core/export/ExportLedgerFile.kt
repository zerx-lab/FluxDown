package com.fluxdown.core.export

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.file.Files
import java.nio.file.StandardCopyOption

/**
 * 台账在磁盘上的文件。不用 `android.util.AtomicFile`：它不报告同步与改名失败，
 * 而能不能删除原文件取决于台账有没有真正写进去。
 */
class ExportLedgerFile(private val file: File) {
    private val fresh = File(file.path + ".new")

    /** 还没有台账时为 null。 */
    fun read(): String? = if (file.exists()) file.readText() else null

    /** 正常返回 = 新内容已落盘并回读一致；抛 [IOException] 时磁盘上可能仍是旧内容。 */
    fun save(text: String) {
        val bytes = text.encodeToByteArray()
        FileOutputStream(fresh).use {
            it.write(bytes)
            it.fd.sync()
        }
        Files.move(fresh.toPath(), file.toPath(), StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
        if (!file.readBytes().contentEquals(bytes)) throw IOException("export ledger was not saved")
    }
}
