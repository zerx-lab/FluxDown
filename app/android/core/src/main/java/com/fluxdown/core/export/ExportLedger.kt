package com.fluxdown.core.export

import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.bool
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.json.jsonObjectOmitNulls
import com.fluxdown.core.json.list
import com.fluxdown.core.json.long
import com.fluxdown.core.json.str
import com.fluxdown.core.json.strOrNull

enum class ExportState(val wire: String) {
    Waiting("waiting"), Copying("copying"), Done("done"), Failed("failed");

    companion object {
        fun of(wire: String): ExportState? = entries.firstOrNull { it.wire == wire }
    }
}

/** 一个下载任务「完成后存到授权文件夹」的进行情况，与下载状态无关。 */
data class ExportEntry(
    val taskId: String,
    val name: String,
    /** 成品在应用可写目录里的绝对路径，可以是文件夹。 */
    val source: String,
    /** 目标：用户授权的文件夹（SAF tree 地址）。 */
    val tree: String,
    /** 用户选了移动：存好后删除原文件，条件见 [ExportSafety.mayDeleteSource]。 */
    val move: Boolean,
    /** 完成后仍会上传，移动时也要留着原文件。 */
    val shared: Boolean = false,
    val state: ExportState = ExportState.Waiting,
    val copied: Long = 0,
    /** 0 = 还没有统计。 */
    val total: Long = 0,
    /** 授权文件夹里还没写完的半成品；写入前先记录，中断后据此删除。 */
    val partial: String? = null,
    /** 存好的文件地址。 */
    val target: String? = null,
    /** 选了移动，但原文件还在。 */
    val sourceKept: Boolean = false,
    /** 失败的原文，给开发者看。 */
    val error: String? = null,
    /** 失败的原因，界面与通知据此说明。 */
    val failure: ExportFailureReason? = null,
    /** 因任务被删除而停下，不通知用户。 */
    val silent: Boolean = false,
    /** 这次失败已经通知过。落盘保存：通知发出前进程被结束，重启后补发；发过的不重复。 */
    val announced: Boolean = false,
) {
    /** [text] 是 [failure] 按当前语言写成的句子，见契约 §3「失败」。 */
    fun toWire(text: String? = null): Map<String, Any?> = buildMap {
        put("taskId", taskId)
        // 任务记录可能已被清理，界面不能再从任务取名字。
        put("name", name)
        put("state", state.wire)
        put("copied", copied)
        put("total", total)
        if (state == ExportState.Done && sourceKept) put("sourceKept", true)
        if (error != null) put("message", error)
        if (text != null) put("text", text)
    }
}

/**
 * 导出台账：不可变，每次迁移返回新的台账，由调用方落盘。
 *
 * `waiting → copying → done | failed`；失败与中断都回到 `waiting` 重新开始，不续写半成品。
 * [ExportEntry.partial] 在半成品确认删除之前一直保留，应用中途被结束也不会遗忘它。
 */
data class ExportLedger(
    val entries: List<ExportEntry> = emptyList(),
    /** 在这个时刻（Unix 秒）及之前完成的任务都已处理，不再补登记；0 = 还没有记录。 */
    val handledThrough: Long = 0,
) {
    operator fun get(taskId: String): ExportEntry? = entries.firstOrNull { it.taskId == taskId }

    /** 下一个要处理的条目；同一时刻只处理一个。 */
    val next: ExportEntry?
        get() = if (entries.any { it.state == ExportState.Copying }) null else entries.firstOrNull { it.state == ExportState.Waiting }

    val active: ExportEntry?
        get() = entries.firstOrNull { it.state == ExportState.Copying } ?: entries.firstOrNull { it.state == ExportState.Waiting }

    val waitingCount: Int get() = entries.count { it.state == ExportState.Waiting }

    /** 登记一个已完成的任务。同一个成品正在等待或复制时不重复登记；重新下载后再次完成则重新开始。 */
    fun enqueue(entry: ExportEntry): ExportLedger {
        val existing = this[entry.taskId]
        if (existing != null && (existing.state == ExportState.Waiting || existing.state == ExportState.Copying) &&
            existing.source == entry.source && existing.tree == entry.tree
        ) return this
        val fresh = entry.copy(partial = existing?.partial)
        return copy(entries = trim(entries.filter { it.taskId != entry.taskId } + fresh))
    }

    fun start(taskId: String, total: Long): ExportLedger =
        update(taskId, ExportState.Waiting) { it.copy(state = ExportState.Copying, copied = 0, total = total) }

    /** 半成品已创建（写入之前调用）；null = 已经删除。 */
    fun partial(taskId: String, uri: String?): ExportLedger =
        copy(entries = entries.map { if (it.taskId == taskId) it.copy(partial = uri) else it })

    fun progress(taskId: String, copied: Long): ExportLedger =
        update(taskId, ExportState.Copying) { it.copy(copied = copied.coerceIn(it.copied, maxOf(it.total, it.copied))) }

    /** 成品已存好。此时原文件一定还在，删除之后再调用 [sourceDeleted]。 */
    fun finish(taskId: String, target: String): ExportLedger =
        update(taskId, ExportState.Copying) {
            it.copy(
                state = ExportState.Done, copied = it.total, partial = null, target = target, sourceKept = it.move,
            )
        }

    fun sourceDeleted(taskId: String): ExportLedger = update(taskId, ExportState.Done) { it.copy(sourceKept = false) }

    /** [silent] 时不通知用户。 */
    fun fail(taskId: String, message: String, reason: ExportFailureReason, silent: Boolean = false): ExportLedger =
        copy(
            entries = entries.map {
                if (it.taskId == taskId && it.state != ExportState.Done) {
                    it.copy(
                        state = ExportState.Failed, copied = 0, error = message, failure = reason, silent = silent, announced = false,
                    )
                } else {
                    it
                }
            },
        )

    /** 这些失败已经通知过用户。 */
    fun announced(taskIds: Collection<String>): ExportLedger =
        copy(entries = entries.map { if (it.failure != null && it.taskId in taskIds) it.copy(announced = true) else it })

    /** 用户重试：使用当前的授权文件夹。 */
    fun retry(taskId: String, tree: String): ExportLedger =
        update(taskId, ExportState.Failed) {
            it.copy(
                state = ExportState.Waiting, copied = 0, tree = tree, error = null, failure = null, silent = false, announced = false,
            )
        }

    /**
     * 任务记录没有了，这个条目是否随之作废。自动清理只删记录、留下文件，没存完的要继续存完；
     * 连文件一起删除时才取消。已存好的条目只为界面显示保留。
     */
    fun endsWithRecord(taskId: String, sourceDeleted: Boolean): Boolean =
        this[taskId]?.let { it.state == ExportState.Done || sourceDeleted } ?: false

    /** 不再复制；仍有半成品的条目由调用方先清理。 */
    fun remove(taskId: String): ExportLedger = copy(entries = entries.filter { it.taskId != taskId })

    /** 换了授权文件夹：还没开始的条目存到新文件夹，正在复制的照旧完成。 */
    fun retarget(tree: String): ExportLedger =
        copy(entries = entries.map { if (it.state == ExportState.Waiting) it.copy(tree = tree) else it })

    /** 完整任务表到达时，断线或进程退出期间完成、还没有登记的任务，按完成先后。没有记录时不把历史任务算进来。 */
    fun missed(tasks: List<TaskInfo>): List<TaskInfo> =
        if (handledThrough == 0L) {
            emptyList()
        } else {
            tasks.filter { it.status == TaskStatus.Completed && it.completedAt > handledThrough }.sortedBy { it.completedAt }
        }

    fun handled(through: Long): ExportLedger = if (through > handledThrough) copy(handledThrough = through) else this

    /** 进程重新启动：上次复制到一半的从头再来。 */
    fun recover(): ExportLedger =
        copy(entries = entries.map { if (it.state == ExportState.Copying) it.copy(state = ExportState.Waiting, copied = 0) else it })

    fun encode(): String = jsonObject(
        "handledThrough" to handledThrough,
        "items" to entries.map {
            jsonObjectOmitNulls(
                "taskId" to it.taskId,
                "name" to it.name,
                "source" to it.source,
                "tree" to it.tree,
                "move" to it.move,
                "shared" to it.shared,
                "state" to it.state.wire,
                "copied" to it.copied,
                "total" to it.total,
                "partial" to it.partial,
                "target" to it.target,
                "sourceKept" to it.sourceKept,
                "error" to it.error,
                "failure" to it.failure?.wire,
                "silent" to it.silent,
                "announced" to it.announced,
            )
        },
    ).toJson()

    private inline fun update(taskId: String, from: ExportState, change: (ExportEntry) -> ExportEntry): ExportLedger {
        val index = entries.indexOfFirst { it.taskId == taskId && it.state == from }
        if (index < 0) return this
        return copy(entries = entries.toMutableList().also { it[index] = change(it[index]) })
    }

    private fun trim(items: List<ExportEntry>): List<ExportEntry> {
        var excess = items.count { it.state == ExportState.Done } - MAX_DONE
        if (excess <= 0) return items
        return items.filterNot { it.state == ExportState.Done && excess-- > 0 }
    }

    companion object {
        /** 已存好的条目只为界面显示状态保留，最多这么多个。 */
        const val MAX_DONE = 200

        /** 损坏的条目丢弃，不影响其余。 */
        fun decode(text: String?): ExportLedger {
            val root = Json.parseOrNull(text)
            return ExportLedger(root.list("items").mapNotNull(::decodeEntry), root.long("handledThrough"))
        }

        private fun decodeEntry(item: JsonValue): ExportEntry? {
            val taskId = item.str("taskId")
            val source = item.str("source")
            val tree = item.str("tree")
            val state = ExportState.of(item.str("state"))
            if (taskId.isEmpty() || source.isEmpty() || tree.isEmpty() || state == null) return null
            return ExportEntry(
                taskId = taskId,
                name = item.str("name").ifEmpty { source.substringAfterLast('/') },
                source = source,
                tree = tree,
                move = item.bool("move"),
                shared = item.bool("shared"),
                state = state,
                copied = item.long("copied"),
                total = item.long("total"),
                partial = item.strOrNull("partial"),
                target = item.strOrNull("target"),
                sourceKept = item.bool("sourceKept"),
                error = item.strOrNull("error"),
                failure = ExportFailureReason.of(item.strOrNull("failure")),
                silent = item.bool("silent"),
                announced = item.bool("announced"),
            )
        }
    }
}
