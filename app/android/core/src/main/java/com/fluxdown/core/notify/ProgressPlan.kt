package com.fluxdown.core.notify

import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import com.fluxdown.core.store.Transfer

/** 完成后复制到授权目录的进行情况。 */
data class ExportActivity(val fileName: String, val copied: Long, val total: Long, val waiting: Int)

/** 本机引擎与导出的活动量，与当前选中的主机无关；驱动前台服务的存续与进度通知。 */
data class LocalActivity(
    val active: Int = 0,
    val pending: Int = 0,
    val retryPending: Int = 0,
    /** 不属于下载任务的本机工作：校验、收尾、插件运行 FFmpeg / yt-dlp、安装组件。 */
    val localWork: Int = 0,
    val downBps: Long = 0,
    val transfers: List<Transfer> = emptyList(),
    /** 会话断线：统计是断线前的值，前台服务只按有限宽限保留。 */
    val stale: Boolean = false,
    val export: ExportActivity? = null,
) {
    /** 活跃、排队与待重试都算仍在工作，进程必须保活；导出与本机工作同理，否则系统会在后台冻结它们。 */
    val busy: Boolean get() = transfersFiles || localWork > 0

    /** 在下载或导出；只有本机工作时为 false，它常常不到一秒就结束。 */
    val transfersFiles: Boolean get() = downloading || export != null

    val downloading: Boolean get() = active + pending + retryPending > 0

    val waiting: Int get() = pending + retryPending

    /** 有数据在传输：需要保持 Wi-Fi 全速。 */
    val transferring: Boolean get() = active > 0

    /** 熄屏后 CPU 也要继续运行：传输、复制、本机工作，以及等待到点重试。只有排队任务时不需要。 */
    val needsCpu: Boolean get() = transferring || retryPending > 0 || export != null || localWork > 0

    companion object {
        val Idle = LocalActivity()

        /**
         * 启动中与失败视为空闲，避免前台服务留着不走。断线沿用最后的统计：引擎仍在本进程里跑，
         * 此时撤掉前台服务会让进程在后台失去保护。
         */
        fun of(state: HostState, export: ExportActivity?): LocalActivity {
            if (state.connection != Connection.Live && state.connection != Connection.Stale) return Idle.copy(export = export)
            return LocalActivity(
                active = state.stats.activeTasks,
                pending = state.stats.pendingTasks,
                retryPending = state.stats.retryPendingTasks,
                localWork = state.stats.localWork,
                downBps = state.stats.totalDownloadBps,
                transfers = state.transfers,
                stale = state.connection == Connection.Stale,
                export = export,
            )
        }
    }
}

/** 一次刷新要显示的进度通知。 */
data class ProgressPlan(
    val summary: Summary,
    /** 总进度之外的单任务卡片，按首次出现的先后。 */
    val cards: List<Transfer>,
    /** 请求系统把总进度提升为实时更新：有任务在准备或下载时请求，只在排队、等重试或复制时不请求。 */
    val promote: Boolean,
) {
    sealed interface Summary {
        /** 只有一个活跃任务：总进度就是这个任务，不再另发卡片。 */
        data class One(val transfer: Transfer, val waiting: Int) : Summary

        /** [details] 只在没有卡片时给出，避免与卡片重复。 */
        data class Many(val transfers: List<Transfer>, val details: List<Transfer>, val waiting: Int) : Summary

        /** 有任务在工作，但还没有可显示的明细（刚启动，或会话断线）。 */
        data class Counting(val active: Int, val waiting: Int, val downBps: Long) : Summary

        data class Exporting(val export: ExportActivity) : Summary

        /** 只有本机工作：插件在处理文件，或在安装组件。 */
        data object Working : Summary
    }
}

/**
 * 决定进度通知的内容与卡片集合：
 *
 * - 一个活跃任务总共只有一条通知；两个及以上为一条总进度加最多 [MAX_CARDS] 张卡片；
 * - 准备中的任务只计入总进度，没有自己的卡片；
 * - 已显示的卡片不会被新任务或队列重排挤掉；
 * - 用户划掉的卡片在该任务完成、最终失败或被删除前不再出现，中途的准备、自动重试与暂停都不算结束；
 *   划掉的总进度在本轮忙碌期内不再出现，
 *   划掉时它若代表单个任务，该任务也不再以卡片出现；此后只剩一个任务时改由卡片显示。
 *
 * 非线程安全。
 */
class ProgressPlanner {
    private val dismissedCards = HashSet<String>()
    private val shownCards = LinkedHashSet<String>()

    /** 总进度正在代表的唯一任务；它等待重试、暂时没有活跃任务时仍是它。 */
    private var soleTaskId: String? = null

    /** 用户划掉了总进度：下载继续，本轮不再发布它。 */
    var summaryDismissed = false
        private set

    fun dismissCard(taskId: String) {
        dismissedCards.add(taskId)
        shownCards.remove(taskId)
    }

    fun dismissSummary() {
        summaryDismissed = true
        soleTaskId?.let(::dismissCard)
    }

    /** 任务已完成、最终失败或被删除：它的划除记录随之失效。 */
    fun onTaskEnded(taskId: String) {
        dismissedCards.remove(taskId)
        if (soleTaskId == taskId) soleTaskId = null
    }

    /** 本轮忙碌期结束：下一轮重新显示。 */
    fun endRound() {
        dismissedCards.clear()
        shownCards.clear()
        soleTaskId = null
        summaryDismissed = false
    }

    fun plan(activity: LocalActivity, cardsEnabled: Boolean): ProgressPlan {
        val transfers = activity.transfers
        val cards = selectCards(activity, cardsEnabled)
        if (transfers.isNotEmpty()) soleTaskId = transfers.singleOrNull()?.taskId
        val summary = when {
            transfers.size == 1 -> ProgressPlan.Summary.One(transfers[0], activity.waiting)
            transfers.isNotEmpty() -> ProgressPlan.Summary.Many(
                transfers = transfers,
                details = if (cards.isEmpty()) transfers else emptyList(),
                waiting = activity.waiting,
            )
            !activity.downloading && activity.export != null -> ProgressPlan.Summary.Exporting(activity.export)
            !activity.downloading && activity.localWork > 0 -> ProgressPlan.Summary.Working
            else -> ProgressPlan.Summary.Counting(activity.active, activity.waiting, activity.downBps)
        }
        return ProgressPlan(summary, cards, promote = transfers.isNotEmpty())
    }

    private fun selectCards(activity: LocalActivity, enabled: Boolean): List<Transfer> {
        val downloading = activity.transfers.filter { it.status == TaskStatus.Downloading }
        val ids = downloading.mapTo(HashSet()) { it.taskId }
        if (!enabled || (activity.transfers.size < 2 && !summaryDismissed)) {
            shownCards.clear()
            return emptyList()
        }
        shownCards.retainAll(ids)
        for (transfer in downloading) {
            if (shownCards.size == MAX_CARDS) break
            if (transfer.taskId !in dismissedCards) shownCards.add(transfer.taskId)
        }
        val byId = downloading.associateBy { it.taskId }
        return shownCards.map { byId.getValue(it) }
    }

    companion object {
        /** 单应用的通知发布速率与数量由系统限制，卡片与完成、失败提醒共用额度。 */
        const val MAX_CARDS = 4
    }
}
