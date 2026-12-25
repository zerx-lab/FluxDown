package com.fluxdown.core.store

import com.fluxdown.core.host.CloudDevice
import com.fluxdown.core.host.HlsFragmentProgress
import com.fluxdown.core.host.HostEvent
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.HostSnapshot
import com.fluxdown.core.host.LinkDevice
import com.fluxdown.core.host.RuntimeStats
import com.fluxdown.core.host.SelectionRequest
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.strOrNull

sealed interface Connection {
    /** 诊断用的固定标识，不是文案。 */
    val label: String
        get() = when (this) {
            Connecting -> "connecting"
            Live -> "live"
            Stale -> "stale"
            is Failed -> "failed:${error.code.wire}"
        }

    data object Connecting : Connection
    data object Live : Connection

    /** 断线超过宽限，等待重连。 */
    data object Stale : Connection
    data class Failed(val error: HostException) : Connection
}

/** 外壳各消费者读取的主机状态。不含任务全表：只有活跃任务，数量受并发上限约束。 */
data class HostState(
    val connection: Connection = Connection.Connecting,
    val tasksLoading: Boolean = false,
    val stats: RuntimeStats = RuntimeStats(),
    /** 正在准备或下载的任务，按首次变为活跃的先后；未连上时为空。 */
    val transfers: List<Transfer> = emptyList(),
    /** 已暂停的任务数；[tasksLoading] 时还不完整。 */
    val pausedTasks: Int = 0,
    val selections: List<SelectionRequest> = emptyList(),
    val config: Map<String, String> = emptyMap(),
    val queueIds: List<String> = emptyList(),
    val cloudDevices: List<CloudDevice> = emptyList(),
    val linkDevices: List<LinkDevice> = emptyList(),
    val cloudConnected: Boolean = false,
    val preferences: AgentPreferences = AgentPreferences.Empty,
) {
    /** 新建任务的默认队列：`default_queue_id`（仍存在时），否则主队列，否则首个队列；没有队列时为空串。 */
    fun defaultQueueId(): String =
        config["default_queue_id"]?.takeIf { it in queueIds }
            ?: MAIN_QUEUE.takeIf { it in queueIds }
            ?: queueIds.firstOrNull()
            ?: ""

    private companion object {
        const val MAIN_QUEUE = "main"
    }
}

/** 应用信号时发生、需要立即处理一次的事。 */
sealed interface HostOccurrence {
    /** 完整任务表到达（首次连接或重新同步）。 */
    data class Synced(val tasks: List<TaskInfo>) : HostOccurrence
    data class Finished(val event: NotificationEvent) : HostOccurrence
    data class TaskRemoved(val taskId: String) : HostOccurrence

    /** 已完成或已失败的任务换了状态（重试、重新下载、暂停）：之前的结果不再成立。先于新结果的 [Finished]。 */
    data class TaskReopened(val taskId: String) : HostOccurrence

    /** 已暂停的任务换了状态：继续、改为排队，或直接有了结果。 */
    data class PauseEnded(val taskId: String) : HostOccurrence
    data class SelectionRaised(val request: SelectionRequest) : HostOccurrence
    data class SelectionCleared(val requestId: String) : HostOccurrence
}

/**
 * 一台主机的精简镜像。每个事件只改动它涉及的任务，不遍历全表；已完成的任务不保留
 * （只留最近 [RECENT_COMPLETED] 个，供随后的改名与通知取用）。
 *
 * 非线程安全，由会话的信号消费者串行使用；[state] 产出的是不可变快照。
 */
class HostMirror(private val onOccurrence: (HostOccurrence) -> Unit = {}) {
    private var connection: Connection = Connection.Connecting
    private var tasksLoading = false
    private var stats = RuntimeStats()
    private var selections: List<SelectionRequest> = emptyList()
    private var config: Map<String, String> = emptyMap()
    private var queueIds: List<String> = emptyList()
    private var cloudDevices: List<CloudDevice> = emptyList()
    private var linkDevices: List<LinkDevice> = emptyList()
    private var cloudConnected = false
    private var preferences = AgentPreferences.Empty

    private val open = HashMap<String, TaskInfo>()
    private val active = LinkedHashMap<String, Transfer>()
    private val paused = HashSet<String>()
    private val completed = object : LinkedHashMap<String, TaskInfo>() {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, TaskInfo>): Boolean = size > RECENT_COMPLETED
    }
    private val tracker = NotificationTracker()

    /** 未完成或刚完成的任务；更早完成的任务不在这里。 */
    fun task(taskId: String): TaskInfo? = open[taskId] ?: completed[taskId]

    fun state(): HostState = HostState(
        connection = connection,
        tasksLoading = tasksLoading,
        stats = stats,
        transfers = if (connection == Connection.Live) active.values.toList() else emptyList(),
        pausedTasks = paused.size,
        selections = selections,
        config = config,
        queueIds = queueIds,
        cloudDevices = cloudDevices,
        linkDevices = linkDevices,
        cloudConnected = cloudConnected,
        preferences = preferences,
    )

    /**
     * [now] = Unix 秒。
     * @return 状态是否有结构变化。结构变化应立即发布，其余（进度、速度）可以合并发布。
     */
    fun apply(signal: HostSignal, now: Long): Boolean {
        when (signal) {
            is HostSignal.Snapshot -> load(signal.snapshot, now)
            is HostSignal.Event -> return applyEvent(signal.event, now)
            HostSignal.Stale -> disconnect(Connection.Stale)
            is HostSignal.Fatal -> disconnect(Connection.Failed(signal.error))
        }
        return true
    }

    private fun disconnect(next: Connection) {
        connection = next
        tracker.reset()
    }

    private fun load(snapshot: HostSnapshot, now: Long) {
        connection = Connection.Live
        tasksLoading = snapshot.tasksLoading
        stats = snapshot.stats
        selections = snapshot.selections
        config = snapshot.config
        queueIds = snapshot.queueIds
        cloudDevices = snapshot.cloudDevices
        linkDevices = snapshot.linkDevices
        cloudConnected = isCloudConnected(snapshot.cloudConnection)
        preferences = AgentPreferences.parse(snapshot.preferences)
        open.clear()
        active.clear()
        paused.clear()
        completed.clear()
        for (task in snapshot.tasks) {
            if (task.status != TaskStatus.Completed) store(task, speedBps = 0)
        }
        for ((taskId, fragments) in snapshot.fragments) setFragments(taskId, fragments)
        if (tasksLoading) {
            tracker.reset()
        } else {
            if (tracker.seeded) compare(snapshot.tasks, now) else tracker.seed(snapshot.tasks, selections)
            onOccurrence(HostOccurrence.Synced(snapshot.tasks))
        }
    }

    /** 连接期间的整表重同步：补上这期间错过的变化。 */
    private fun compare(tasks: List<TaskInfo>, now: Long) {
        for (taskId in tracker.tasksMissingFrom(tasks.mapTo(HashSet()) { it.taskId })) {
            tracker.onRemoved(taskId)
            onOccurrence(HostOccurrence.TaskRemoved(taskId))
        }
        // 有任务在等重试时，快照分不出哪个失败是最终的。
        val isFinal = stats.retryPendingTasks == 0
        for (task in tasks) report(task, now, isFinal)
        for (requestId in tracker.selectionsMissingFrom(selections.mapTo(HashSet()) { it.requestId })) {
            tracker.onSelectionResolved(requestId)
            onOccurrence(HostOccurrence.SelectionCleared(requestId))
        }
        for (request in selections) if (tracker.onSelection(request.requestId)) onOccurrence(HostOccurrence.SelectionRaised(request))
    }

    private fun applyEvent(event: HostEvent, now: Long): Boolean {
        when (event) {
            is HostEvent.TaskChanged -> {
                store(event.task, speedBps = active[event.task.taskId]?.speedBps ?: 0)
                report(event.task, now, isFinal = true)
            }
            is HostEvent.TaskDeleted -> remove(event.taskId)
            is HostEvent.TaskProgress -> return applyProgress(event, now)
            is HostEvent.FragmentsChanged -> {
                setFragments(event.taskId, event.fragments)
                return false
            }
            is HostEvent.StatsChanged -> {
                val wasBusy = stats.isBusy
                stats = event.stats
                return wasBusy != stats.isBusy
            }
            is HostEvent.DaemonConnectionChanged -> {
                if (event.connected) return false
                for (entry in active) entry.setValue(entry.value.copy(speedBps = 0))
            }
            is HostEvent.SelectionPending -> {
                selections = selections.filter { it.requestId != event.request.requestId } + event.request
                if (tracker.onSelection(event.request.requestId)) onOccurrence(HostOccurrence.SelectionRaised(event.request))
            }
            is HostEvent.SelectionResolved -> {
                selections = selections.filter { it.requestId != event.requestId }
                if (tracker.onSelectionResolved(event.requestId)) onOccurrence(HostOccurrence.SelectionCleared(event.requestId))
            }
            is HostEvent.ConfigChanged -> config = event.values
            is HostEvent.QueuesChanged -> queueIds = event.queueIds
            is HostEvent.CloudDevicesChanged -> cloudDevices = event.devices
            is HostEvent.LinkDevicesChanged -> linkDevices = event.devices
            is HostEvent.PreferencesChanged -> preferences = AgentPreferences.parse(event.json)
            is HostEvent.CloudConnectionChanged -> cloudConnected = isCloudConnected(event.json)
            HostEvent.Ignored -> return false
        }
        return true
    }

    private fun applyProgress(event: HostEvent.TaskProgress, now: Long): Boolean {
        val status = TaskStatus.of(event.status)
        if (status == TaskStatus.Failed && event.errorMessage == NotificationTracker.DELETED_MARKER) {
            remove(event.taskId)
            return true
        }
        val previous = open[event.taskId] ?: return false
        val task = previous.copy(
            status = status,
            downloadedBytes = event.downloadedBytes,
            totalBytes = event.totalBytes,
            errorMessage = event.errorMessage,
            fileName = event.fileName.ifEmpty { previous.fileName },
        )
        store(task, speedBps = if (status == TaskStatus.Downloading) event.speedBps else 0)
        if (previous.status == status) return false
        report(task, now, isFinal = false)
        return true
    }

    private fun store(task: TaskInfo, speedBps: Long) {
        if (task.status == TaskStatus.Completed) {
            open.remove(task.taskId)
            completed[task.taskId] = task
        } else {
            completed.remove(task.taskId)
            open[task.taskId] = task
        }
        if (task.status == TaskStatus.Paused) paused.add(task.taskId) else paused.remove(task.taskId)
        if (task.status.isActive) {
            active[task.taskId] = Transfer(
                taskId = task.taskId,
                fileName = task.fileName,
                downloadedBytes = task.downloadedBytes,
                totalBytes = task.totalBytes,
                speedBps = speedBps,
                status = task.status,
                hlsFragments = active[task.taskId]?.hlsFragments,
            )
        } else {
            active.remove(task.taskId)
        }
    }

    private fun setFragments(taskId: String, fragments: HlsFragmentProgress?) {
        val transfer = active[taskId] ?: return
        active[taskId] = transfer.copy(hlsFragments = fragments?.takeIf { it.fraction != null })
    }

    private fun report(task: TaskInfo, now: Long, isFinal: Boolean) {
        val previous = tracker.status(task.taskId)
        val event = tracker.onTask(task, now, isFinal)
        if (previous != task.status && (previous == TaskStatus.Completed || previous == TaskStatus.Failed)) {
            onOccurrence(HostOccurrence.TaskReopened(task.taskId))
        }
        if (previous == TaskStatus.Paused && task.status != TaskStatus.Paused) onOccurrence(HostOccurrence.PauseEnded(task.taskId))
        if (event != null) onOccurrence(HostOccurrence.Finished(event))
    }

    private fun remove(taskId: String) {
        open.remove(taskId)
        active.remove(taskId)
        paused.remove(taskId)
        completed.remove(taskId)
        tracker.onRemoved(taskId)
        onOccurrence(HostOccurrence.TaskRemoved(taskId))
    }

    private val RuntimeStats.isBusy: Boolean get() = activeTasks + pendingTasks + retryPendingTasks > 0

    private fun isCloudConnected(json: String?): Boolean = Json.parseOrNull(json).strOrNull("state") == "connected"

    private companion object {
        const val RECENT_COMPLETED = 64
    }
}
