package com.fluxdown.core.store

import com.fluxdown.core.format.Format
import com.fluxdown.core.host.HlsFragmentProgress
import com.fluxdown.core.host.TaskStatus

/** 一个正在准备或下载的任务（进度通知的一行）。 */
data class Transfer(
    val taskId: String,
    val fileName: String,
    val downloadedBytes: Long,
    /** 0 = 未知大小。 */
    val totalBytes: Long,
    val speedBps: Long,
    val status: TaskStatus,
    val hlsFragments: HlsFragmentProgress? = null,
) {
    /** 点播优先按媒体分片计数；无分片计数时按字节。 */
    val fraction: Float? get() = hlsFragments?.fraction ?: fractionOf(downloadedBytes, totalBytes)

    val etaSeconds: Long? get() = Format.etaSeconds(downloadedBytes, totalBytes, speedBps)
}

/**
 * 多个下载的聚合进度（进度通知的标题行与进度条）。
 *
 * - 全部按分片时汇总分片数；分片与字节口径混合时不显示聚合百分比；
 * - 全部按字节时保留已知大小任务的聚合进度，全部未知才为不确定态；
 * - 字节 ETA 只用于纯字节口径且全部大小已知的任务，速度 = 全部任务之和。
 */
data class TransferSummary(
    val count: Int,
    val fraction: Float?,
    val speedBps: Long,
    val etaSeconds: Long?,
) {
    companion object {
        fun of(transfers: List<Transfer>): TransferSummary {
            var down = 0L
            var total = 0L
            var speed = 0L
            var allKnown = true
            var fragmentTasks = 0
            var fragmentsWritten = 0.0
            var fragmentsTotal = 0.0
            for (t in transfers) {
                speed += t.speedBps
                val fragments = t.hlsFragments
                if (fragments?.fraction != null) {
                    fragmentTasks++
                    fragmentsWritten += fragments.written
                    fragmentsTotal += fragments.total
                    continue
                }
                if (t.totalBytes > 0) {
                    down += t.downloadedBytes.coerceIn(0, t.totalBytes)
                    total += t.totalBytes
                } else {
                    allKnown = false
                }
            }
            val fraction = when (fragmentTasks) {
                0 -> fractionOf(down, total)
                transfers.size -> (fragmentsWritten / fragmentsTotal).toFloat()
                else -> null
            }
            val eta = if (fragmentTasks == 0 && allKnown) Format.etaSeconds(down, total, speed) else null
            return TransferSummary(transfers.size, fraction, speed, eta)
        }
    }
}

private fun fractionOf(downloaded: Long, total: Long): Float? =
    if (total > 0) (downloaded.toDouble() / total).coerceIn(0.0, 1.0).toFloat() else null
