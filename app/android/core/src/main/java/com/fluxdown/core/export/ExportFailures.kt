package com.fluxdown.core.export

/** 复制失败的原因；[wire] 写进台账，也用来区分通知。 */
enum class ExportFailureReason(val wire: String) {
    /** 授权失效、文件夹已删除或存储卡不在。 */
    FolderUnavailable("folderUnavailable"),
    NoSpace("noSpace"),
    SourceMissing("sourceMissing"),
    SourceChanged("sourceChanged"),
    Other("other");

    companion object {
        fun of(wire: String?): ExportFailureReason? = entries.firstOrNull { it.wire == wire }
    }
}

/** 因同一原因没有存好的文件，合成一条通知。 */
data class ExportFailures(
    val reason: ExportFailureReason,
    val taskIds: List<String>,
    val names: List<String>,
    /** 其中有还没告诉用户的。 */
    val unannounced: Boolean,
) {
    companion object {
        /** 按原因归类，没有失败的原因不列出。 */
        fun of(entries: List<ExportEntry>): List<ExportFailures> =
            ExportFailureReason.entries.mapNotNull { reason ->
                val failed = entries.filter { it.failure == reason && !it.silent }
                if (failed.isEmpty()) return@mapNotNull null
                ExportFailures(reason, failed.map { it.taskId }, failed.map { it.name }, failed.any { !it.announced })
            }
    }
}
