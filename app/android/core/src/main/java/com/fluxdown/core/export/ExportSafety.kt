package com.fluxdown.core.export

import com.fluxdown.core.files.DocumentPaths

/** 导出时什么可以删除。拿不准就保留：多一份副本可以清理，删掉唯一的一份无法挽回。 */
object ExportSafety {
    /**
     * 能否删除原文件。
     *
     * 只信任系统的外部存储：网盘给出的可能是本地缓存，写入、同步、核对大小都成功时还没有开始上传。
     * [recorded] = 「已存好」确实写进了磁盘上的台账；没写进去时，重启后还需要原文件。
     */
    fun mayDeleteSource(
        entry: ExportEntry?,
        target: String,
        authority: String?,
        sizeVerified: Boolean,
        recorded: Boolean,
    ): Boolean = entry != null && entry.move && !entry.shared &&
        entry.state == ExportState.Done && entry.target == target &&
        authority == DocumentPaths.EXTERNAL_STORAGE && sizeVerified && recorded

    /** 半成品的隐藏临时名。 */
    fun temporaryName(taskId: String): String = "${temporaryPrefix(taskId)}.part"

    /**
     * 台账记为半成品的文件是否确实没写完。台账可能停在旧状态，而有的来源改名后地址不变，
     * 所以要看它现在的名字 [currentName]；重名时来源会在临时名里加序号，只比较开头。
     * [unfinished] = 本进程正在写它，还没有写完。
     */
    fun isPartial(taskId: String, currentName: String, unfinished: Boolean): Boolean =
        unfinished || currentName.startsWith(temporaryPrefix(taskId))

    private fun temporaryPrefix(taskId: String): String = ".fluxdown-${taskId.filter { it.isLetterOrDigit() || it == '-' }}"
}
