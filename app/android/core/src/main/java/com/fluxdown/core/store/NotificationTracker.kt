package com.fluxdown.core.store

import com.fluxdown.core.host.SelectionRequest
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus

/** 一次需要告诉用户的任务状态迁移；[task] 是迁移后的数据。 */
data class NotificationEvent(val kind: Kind, val task: TaskInfo) {
    enum class Kind { Completed, Failed }
}

/**
 * 跟踪一台主机的任务状态，产出「已完成 / 已失败」迁移。规则与 iOS 的 `HostProjection` 一致。
 *
 * - 首个完整快照只记录基线，不产生事件：那时已完成或已失败的任务不是新事件；
 * - 断线、重连与任务表载入期间丢弃基线，恢复后重新静默记录；连接期间的整表重同步则与基线比较；
 * - 基线之后才出现、一出现就是终态的任务，只有刚完成（或刚创建）时才算新事件，否则是同步来的历史；
 * - 进度帧里的失败只作待定：引擎随后要么排程自动重试（保持静默），要么放弃并补发任务行，后者才产生事件。
 *   重试起跑时引擎会先带着旧的失败状态重发任务行，那次误报由随后的 [HostOccurrence.TaskReopened] 撤回；
 * - 失败原因为 [DELETED_MARKER] 是删除任务的标记，不算失败；
 * - 同一状态不重复产生事件；重新下载后再次完成会再产生一次。
 *
 * 每个事件只处理一个任务，不遍历全表。非线程安全，由调用方串行使用。
 */
class NotificationTracker {
    private val statuses = HashMap<String, TaskStatus>()
    private val selections = HashSet<String>()

    /** 失败了，但还不知道会不会自动重试的任务。 */
    private val unconfirmed = HashSet<String>()

    /** 已有基线。 */
    var seeded = false
        private set

    fun reset() {
        statuses.clear()
        unconfirmed.clear()
        selections.clear()
        seeded = false
    }

    fun seed(tasks: List<TaskInfo>, pending: List<SelectionRequest>) {
        reset()
        for (task in tasks) statuses[task.taskId] = task.status
        pending.mapTo(selections) { it.requestId }
        seeded = true
    }

    /** 任务上次的状态；不认识或没有基线时为 null。 */
    fun status(taskId: String): TaskStatus? = statuses[taskId]

    /** 基线里有、[present] 里没有的任务。 */
    fun tasksMissingFrom(present: Set<String>): List<String> = statuses.keys.filter { it !in present }

    /** 仍在等待、但 [present] 里没有的选择请求。 */
    fun selectionsMissingFrom(present: Set<String>): List<String> = selections.filter { it !in present }

    /** [now] = Unix 秒；[isFinal] = 其中的失败是不是最终结果，进度帧里的不是。 */
    fun onTask(task: TaskInfo, now: Long, isFinal: Boolean = true): NotificationEvent? {
        if (!seeded) return null
        val known = statuses.put(task.taskId, task.status)
        val event = transition(if (task.taskId in unconfirmed) TaskStatus.Downloading else known, task, now)
        if (task.status == TaskStatus.Failed && !isFinal) {
            if (event != null) unconfirmed.add(task.taskId)
            return null
        }
        unconfirmed.remove(task.taskId)
        return event
    }

    private fun transition(previous: TaskStatus?, task: TaskInfo, now: Long): NotificationEvent? {
        if (previous == task.status) return null
        return when (task.status) {
            TaskStatus.Completed ->
                NotificationEvent(NotificationEvent.Kind.Completed, task)
                    .takeIf { previous != null || isFresh(task.completedAt, now) }
            TaskStatus.Failed ->
                NotificationEvent(NotificationEvent.Kind.Failed, task)
                    .takeIf { task.errorMessage != DELETED_MARKER && (previous != null || isFresh(task.createdAt, now)) }
            else -> null
        }
    }

    fun onRemoved(taskId: String) {
        statuses.remove(taskId)
        unconfirmed.remove(taskId)
    }

    /** @return 是否为基线之后新出现的选择请求。 */
    fun onSelection(requestId: String): Boolean = seeded && selections.add(requestId)

    /** @return 是否为此前已知的选择请求。 */
    fun onSelectionResolved(requestId: String): Boolean = selections.remove(requestId)

    private fun isFresh(unixSeconds: Long, now: Long): Boolean =
        unixSeconds > 0 && now - unixSeconds in -FRESH_WINDOW..FRESH_WINDOW

    companion object {
        /** 一出现就是终态的任务算作「刚发生」的时间窗（秒）。 */
        const val FRESH_WINDOW = 30L

        /** 删除任务时引擎写入的失败标记。 */
        const val DELETED_MARKER = "deleted"
    }
}

/** 一批事件合并后的通知项。 */
sealed interface NotificationItem {
    data class Single(val event: NotificationEvent) : NotificationItem
    data class Summary(val kind: NotificationEvent.Kind, val count: Int, val names: List<String>) : NotificationItem
}

/**
 * 去抖合批：窗口内同类事件达到 [SUMMARY_THRESHOLD] 条时合并为一条汇总，否则逐条通知。
 * 「完成时只响声」下，一批完成总是合并成一条，因此只响一次。
 */
object NotificationBatch {
    /** 去抖窗口，自批内第一条事件起算（毫秒）。 */
    const val WINDOW_MS = 2_000L
    const val SUMMARY_THRESHOLD = 3

    /** 汇总里最多列出的文件名数。 */
    const val SUMMARY_NAMES = 3

    fun plan(events: List<NotificationEvent>, singleCompletion: Boolean = false): List<NotificationItem> {
        val items = ArrayList<NotificationItem>()
        for (kind in NotificationEvent.Kind.entries) {
            val group = events.filter { it.kind == kind }
            val threshold = if (singleCompletion && kind == NotificationEvent.Kind.Completed) 2 else SUMMARY_THRESHOLD
            if (group.size >= threshold) {
                items += NotificationItem.Summary(kind, group.size, group.take(SUMMARY_NAMES).map { it.task.fileName })
            } else {
                group.mapTo(items) { NotificationItem.Single(it) }
            }
        }
        return items
    }
}
