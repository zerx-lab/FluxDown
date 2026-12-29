package com.fluxdown.core.host

// 外壳自己要用的主机数据：通知、前台服务、免打扰下载、完成后导出。界面的完整数据走 wire 流，不经过这里。

/** `TaskDto.status`（0–5）；未知值映射到 [Unknown]。 */
enum class TaskStatus(val wire: Int) {
    Pending(0), Downloading(1), Paused(2), Completed(3), Failed(4), Preparing(5), Unknown(-1);

    val isActive: Boolean get() = this == Downloading || this == Preparing

    companion object {
        fun of(wire: Int): TaskStatus = entries.firstOrNull { it.wire == wire } ?: Unknown
    }
}

data class TaskInfo(
    val taskId: String,
    val fileName: String,
    val saveDir: String,
    val status: TaskStatus,
    val downloadedBytes: Long = 0,
    /** 0 = 未知大小。 */
    val totalBytes: Long = 0,
    val errorMessage: String = "",
    /** Unix 秒；0 = 无。 */
    val createdAt: Long = 0,
    val completedAt: Long = 0,
    /** BT / eD2K：完成后可能继续上传，原文件必须留在原处。 */
    val sharesAfterCompletion: Boolean = false,
) {
    /** 成品的绝对路径；没有保存目录或文件名时为 null。 */
    val path: String?
        get() = if (saveDir.isEmpty() || fileName.isEmpty()) null else "${saveDir.trimEnd('/')}/$fileName"

    companion object {
        /** 由任务链接与做种状态判断完成后是否仍会上传。 */
        fun sharesAfterCompletion(url: String, seedingStatus: Int): Boolean =
            seedingStatus != 0 || SHARING_SCHEMES.any { url.startsWith(it, ignoreCase = true) }

        private val SHARING_SCHEMES = listOf("magnet:", "torrent-file://", "ed2k:")
    }
}

/** HLS 点播媒体分片计数，独立于下载字节数。 */
data class HlsFragmentProgress(val written: Long, val total: Long) {
    val fraction: Float?
        get() = if (total > 0 && written in 0..total) (written.toDouble() / total).toFloat() else null
}

data class RuntimeStats(
    val activeTasks: Int = 0,
    val pendingTasks: Int = 0,
    val retryPendingTasks: Int = 0,
    /** 正在进行的本机校验、收尾、插件工具与组件安装。 */
    val localWork: Int = 0,
    val totalDownloadBps: Long = 0,
    val totalUploadBps: Long = 0,
)

/** 引擎发起、等待用户决定的选择。 */
data class SelectionRequest(val requestId: String, val taskId: String, val kind: Kind) {
    enum class Kind {
        FileExists,

        /** 选插件或插件给出的变体：只在界面里选，外壳不发通知也不代答；没人答时由主机按默认处理（契约 §3.7）。 */
        Plugin,
        Other,
    }
}

data class CloudDevice(
    val deviceId: String,
    val name: String,
    val isOnline: Boolean,
    val isCurrent: Boolean,
)

data class LinkDevice(
    val fingerprint: String,
    val name: String,
    val online: Boolean,
    val revoked: Boolean,
)

/** `agent.preferences` 与 `agent.cloudConnection` 两个分区以协议 JSON 文本给出。 */
data class HostSnapshot(
    /** 任务表正在分页载入：[tasks] 不完整，不能当作完整列表。 */
    val tasksLoading: Boolean,
    val tasks: List<TaskInfo>,
    val fragments: Map<String, HlsFragmentProgress>,
    val stats: RuntimeStats,
    val selections: List<SelectionRequest>,
    val config: Map<String, String>,
    val queueIds: List<String>,
    val cloudDevices: List<CloudDevice>,
    val linkDevices: List<LinkDevice>,
    val preferences: String?,
    val cloudConnection: String?,
)

sealed interface HostSignal {
    data class Snapshot(val snapshot: HostSnapshot) : HostSignal
    data class Event(val event: HostEvent) : HostSignal

    /** 断线超过宽限：数据只读，等待重连后的快照。 */
    data object Stale : HostSignal

    /** 不可恢复，会话已经结束。 */
    data class Fatal(val error: HostException) : HostSignal
}

sealed interface HostEvent {
    data class TaskChanged(val task: TaskInfo) : HostEvent
    data class TaskDeleted(val taskId: String) : HostEvent
    data class TaskProgress(
        val taskId: String,
        val status: Int,
        val downloadedBytes: Long,
        val totalBytes: Long,
        val speedBps: Long,
        val fileName: String,
        val errorMessage: String,
    ) : HostEvent
    data class FragmentsChanged(val taskId: String, val fragments: HlsFragmentProgress?) : HostEvent
    data class StatsChanged(val stats: RuntimeStats) : HostEvent
    data class DaemonConnectionChanged(val connected: Boolean) : HostEvent
    data class SelectionPending(val request: SelectionRequest) : HostEvent
    data class SelectionResolved(val requestId: String) : HostEvent
    data class ConfigChanged(val values: Map<String, String>) : HostEvent
    data class QueuesChanged(val queueIds: List<String>) : HostEvent
    data class CloudDevicesChanged(val devices: List<CloudDevice>) : HostEvent
    data class LinkDevicesChanged(val devices: List<LinkDevice>) : HostEvent
    data class PreferencesChanged(val json: String) : HostEvent
    data class CloudConnectionChanged(val json: String) : HostEvent

    /** 只与界面有关的事件。 */
    data object Ignored : HostEvent
}
