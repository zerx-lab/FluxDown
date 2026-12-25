package com.fluxdown.app.service

import android.app.PendingIntent
import android.content.Intent
import android.os.Bundle
import androidx.core.app.NotificationCompat
import com.fluxdown.app.R
import com.fluxdown.app.files.isResultDeleted
import com.fluxdown.app.files.shareFileIntent
import com.fluxdown.app.files.viewFileIntent
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostLink
import com.fluxdown.app.host.HostNotice
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.OpenIntents
import com.fluxdown.app.host.bool
import com.fluxdown.app.host.string
import com.fluxdown.app.i18n.str
import com.fluxdown.app.i18n.taskFailureText
import com.fluxdown.core.host.SelectionRequest
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.notify.CompletionNotice
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostOccurrence
import com.fluxdown.core.store.NotificationBatch
import com.fluxdown.core.store.NotificationEvent
import com.fluxdown.core.store.NotificationItem
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File

/**
 * 完成、失败、需要选择与已暂停的通知，来自本机与当前主机。只在主线程使用。
 *
 * 主界面可见时，完成改发事件 `notify.completed`；失败仍发系统通知；当前主机的选择由界面直接弹出。
 * 外部下载确认窗不显示这些，不算在内。
 */
internal class TaskNotices(private val host: HostContext, private val notices: Notices) {
    private val app = host.app
    private val batches = LinkedHashMap<String, ArrayList<NotificationEvent>>()

    /** 本机有完成或失败通知在等合批，或正在发布。 */
    private val localPending = MutableStateFlow(false)

    /** 等本机已发生的完成与失败通知都交给系统。 */
    suspend fun awaitLocalPosted() {
        localPending.first { !it }
    }

    suspend fun onNotice(notice: HostNotice) {
        val hostId = notice.hostId
        if (hostId == LOCAL_HOST_ID) withdrawPaused(notice.occurrence)
        when (val occurrence = notice.occurrence) {
            is HostOccurrence.Finished -> onFinished(hostId, occurrence.event)
            is HostOccurrence.SelectionRaised -> onSelection(hostId, occurrence.request)
            is HostOccurrence.SelectionCleared -> cancel(selectionTag(hostId, occurrence.requestId))
            is HostOccurrence.TaskRemoved -> onRecordRemoved(hostId, occurrence.taskId)
            is HostOccurrence.TaskReopened -> dropResults(hostId, occurrence.taskId)
            is HostOccurrence.PauseEnded, is HostOccurrence.Synced -> Unit
        }
    }

    /** 「已暂停」只在任务真的停着时留着：继续、有了结果或被删除后都撤，不论是在哪里操作的。 */
    private fun withdrawPaused(occurrence: HostOccurrence) {
        when (occurrence) {
            is HostOccurrence.PauseEnded -> {
                cancelPaused(occurrence.taskId)
                // 有一个动了，就不再是「全部已暂停」。
                cancelPaused(null)
            }
            is HostOccurrence.TaskRemoved -> cancelPaused(occurrence.taskId)
            is HostOccurrence.Synced -> Unit
            else -> return
        }
        val state = host.hosts.local.state.value
        if (state.connection == Connection.Live && !state.tasksLoading && state.pausedTasks == 0) cancelPaused(null)
    }

    /**
     * 任务正在准备或下载：撤下它已发布的旧通知，只留进度通知。包括上个进程留下的，那时没有
     * [HostOccurrence.TaskReopened]。等待合批的不动，它们的顺序只由 [onNotice] 保证。
     */
    fun onRestarted(hostId: String, taskId: String) {
        cancelResults(hostId, taskId)
        if (hostId == LOCAL_HOST_ID) {
            cancelPaused(taskId)
            cancelPaused(null)
        }
    }

    /** 失败随记录撤回；完成的由 [CompletionNotice.outlivesRecord] 决定，还在等合批的也一样。 */
    private suspend fun onRecordRemoved(hostId: String, taskId: String) {
        val waiting = batches[hostId]
        waiting?.removeAll { it.task.taskId == taskId && it.kind == NotificationEvent.Kind.Failed }
        cancel(failedTag(hostId, taskId))
        val completed = waiting?.firstOrNull { it.task.taskId == taskId }?.task
        val source = if (completed != null) {
            checkableSource(hostId, completed)
        } else {
            notices.shown(completedTag(hostId, taskId), Notices.EVENT_ID)?.extras?.getString(EXTRA_SOURCE)
        }
        val keep = CompletionNotice.outlivesRecord(source) { withContext(Dispatchers.IO) { isResultDeleted(it) } }
        if (!keep) dropResults(hostId, taskId)
    }

    /** 撤回任务之前的完成与失败，包括还在等合批的。 */
    private fun dropResults(hostId: String, taskId: String) {
        batches[hostId]?.removeAll { it.task.taskId == taskId }
        cancelResults(hostId, taskId)
    }

    private fun cancelResults(hostId: String, taskId: String) {
        cancel(completedTag(hostId, taskId))
        cancel(failedTag(hostId, taskId))
    }

    // ── 完成与失败 ──

    private fun onFinished(hostId: String, event: NotificationEvent) {
        val taskId = event.task.taskId
        when (event.kind) {
            NotificationEvent.Kind.Completed -> {
                val wanted = linkOf(hostId)?.state?.value?.preferences?.bool("download.notify_on_complete", true) ?: true
                if (!wanted) return
                val shownInApp = host.ui.mainVisible.value && host.ui.sendToVisible(
                    "notify.completed",
                    mapOf("hostId" to hostId, "taskId" to taskId, "fileName" to event.task.fileName),
                )
                if (shownInApp) return
            }
            NotificationEvent.Kind.Failed -> if (!host.prefs.bool("mobile.notify_on_fail", true)) return
        }
        batches.getOrPut(hostId) {
            val local = hostId == LOCAL_HOST_ID
            if (local) localPending.value = true
            host.scope.launch {
                try {
                    delay(NotificationBatch.WINDOW_MS)
                    flush(hostId)
                } finally {
                    // 发布期间可能又开了下一批。
                    if (local) localPending.value = hostId in batches
                }
            }
            ArrayList()
        } += event
    }

    private suspend fun flush(hostId: String) {
        val events = batches.remove(hostId) ?: return
        val soundOnly = host.prefs.bool("mobile.notify_complete_sound_only", false)
        for (item in NotificationBatch.plan(events, singleCompletion = soundOnly)) {
            when (item) {
                is NotificationItem.Single -> postSingle(hostId, item.event, soundOnly)
                is NotificationItem.Summary -> postSummary(hostId, item, soundOnly)
            }
        }
    }

    private suspend fun postSingle(hostId: String, event: NotificationEvent, soundOnly: Boolean) {
        val task = event.task
        when (event.kind) {
            NotificationEvent.Kind.Completed -> {
                val tag = completedTag(hostId, task.taskId)
                val builder = completedBuilder(hostId, task, tag, soundOnly)
                    .setContentTitle(app.str(R.string.downloadCompleted))
                    .setContentText(task.fileName)
                    .setCategory(NotificationCompat.CATEGORY_STATUS)
                if (soundOnly) builder.setTimeoutAfter(SOUND_ONLY_MS)
                post(tag, builder)
            }
            NotificationEvent.Kind.Failed -> {
                val tag = failedTag(hostId, task.taskId)
                // 没连上服务器的任务还没有文件名。
                val reason = app.taskFailureText(task.errorMessage)
                post(
                    tag,
                    eventBuilder(NoticeChannel.Failed, openTask(hostId, task.taskId, tag))
                        .setContentTitle(app.str(R.string.subtitleError))
                        .setContentText(task.fileName.ifEmpty { reason })
                        .setStyle(NotificationCompat.BigTextStyle().bigText(listOf(task.fileName, reason).filter(String::isNotEmpty).joinToString("\n")))
                        .setCategory(NotificationCompat.CATEGORY_ERROR),
                )
            }
        }
    }

    private fun postSummary(hostId: String, item: NotificationItem.Summary, soundOnly: Boolean) {
        val completed = item.kind == NotificationEvent.Kind.Completed
        val prefix = if (completed) "done" else "fail"
        val tag = "$prefix.$hostId.summary.${System.currentTimeMillis()}"
        val title = if (completed) R.string.mobileNotifCompletedSummary else R.string.mobileNotifFailedSummary
        val names = item.names.filter(String::isNotEmpty)
        val text = names.joinToString(", ") + if (names.isNotEmpty() && item.count > names.size) "…" else ""
        val builder = eventBuilder(
            if (completed) NoticeChannel.Completed else NoticeChannel.Failed,
            openTask(hostId, taskId = "", tag = "$prefix.$hostId.summary"),
        )
            .setContentTitle(app.str(title, "n" to item.count))
            .setContentText(text.ifEmpty { null })
        if (completed && soundOnly) builder.setTimeoutAfter(SOUND_ONLY_MS)
        post(tag, builder)
    }

    /** 完成后会被移到导出目录。 */
    private fun movesAway(task: TaskInfo): Boolean = host.prefs.string("mobile.export_tree") != null &&
        host.prefs.string("mobile.export_mode") == "move" && !task.sharesAfterCompletion

    /** 日后能据以判断成品是否已被删除的位置；在别的主机上，或会被移走时为 null。 */
    private fun checkableSource(hostId: String, task: TaskInfo): String? =
        task.path.takeIf { hostId == LOCAL_HOST_ID && !movesAway(task) }

    /** 点正文的去向与按钮，由 [CompletionNotice] 决定。 */
    private suspend fun completedBuilder(
        hostId: String,
        task: TaskInfo,
        tag: String,
        soundOnly: Boolean,
    ): NotificationCompat.Builder {
        /** 只有本机任务的路径指向这部手机上的文件。 */
        val path = task.path.takeIf { hostId == LOCAL_HOST_ID }.orEmpty()
        val movesAway = movesAway(task)
        val source = checkableSource(hostId, task)
        val buttons = !soundOnly && host.prefs.bool("mobile.notify_actions", true)
        return withContext(Dispatchers.IO) {
            val plan = CompletionNotice.plan(isLocal = path.isNotEmpty(), movesAway, buttons) {
                LocalResult.inspect(app, path).product
            }
            val open = when (plan.tap) {
                CompletionNotice.Tap.OpenFile -> OpenResultActivity.openFile(app, path, task.taskId, tag)
                CompletionNotice.Tap.ShowTask -> openTask(hostId, task.taskId, tag)
            }
            val builder = eventBuilder(NoticeChannel.Completed, open)
            // 记在通知里，应用重启后仍能判断。
            source?.let { builder.addExtras(Bundle().apply { putString(EXTRA_SOURCE, it) }) }
            for (action in plan.actions) {
                val (label, intent) = when (action) {
                    CompletionNotice.Action.ShowTask ->
                        R.string.mobileRssOpenTask to OpenResultActivity.showTask(app, task.taskId, tag)
                    CompletionNotice.Action.OpenFile ->
                        R.string.mobileNotifActionOpen to viewFileIntent(app, File(path))?.let { activity(it, "open", tag) }
                    CompletionNotice.Action.Share ->
                        R.string.mobileNotifActionShare to shareFileIntent(app, File(path))?.let { activity(it, "share", tag) }
                }
                intent?.let { builder.addAction(0, app.str(label), it) }
            }
            builder
        }
    }

    private fun activity(intent: Intent, action: String, tag: String): PendingIntent = PendingIntent.getActivity(
        app, "$action.$tag".hashCode(), intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    // ── 选择 ──

    private suspend fun onSelection(hostId: String, request: SelectionRequest) {
        if (request.kind == SelectionRequest.Kind.Plugin) return
        if (host.ui.mainVisible.value && hostId == host.hosts.current.value.hostId) return
        val name = linkOf(hostId)?.task(request.taskId)?.fileName.orEmpty()
        val conflict = request.kind == SelectionRequest.Kind.FileExists
        val title = if (conflict) R.string.fileConflictTitle else R.string.mobileNotifSelectionTitle
        val body = when {
            name.isEmpty() -> app.str(R.string.mobileNotifSelectionBodyGeneric)
            conflict -> app.str(R.string.mobileNotifFileConflictBody, "name" to name)
            else -> app.str(R.string.mobileNotifSelectionBody, "name" to name)
        }
        val tag = selectionTag(hostId, request.requestId)
        val open = OpenIntents.selection(app, hostId, request.requestId, tag.hashCode(), Notices.identity("notice", tag))
        post(
            tag,
            eventBuilder(NoticeChannel.Selection, open)
                .setContentTitle(app.str(title))
                .setContentText(body)
                .setCategory(NotificationCompat.CATEGORY_REMINDER),
        )
    }

    // ── 从通知暂停 ──

    /** 进度通知撤下后留一条可继续的通知；[taskId] 为 null 表示全部任务。 */
    fun postPaused(taskId: String?, fileName: String) {
        val tag = pausedTag(taskId)
        val builder = eventBuilder(NoticeChannel.Downloads, openTask(LOCAL_HOST_ID, taskId.orEmpty(), tag))
        if (taskId == null) {
            builder.setContentTitle(app.str(R.string.mobilePausedAllToast))
                .addAction(0, app.str(R.string.resumeAll), DownloadService.command(app, DownloadService.ACTION_RESUME_ALL, null))
        } else {
            builder.setContentTitle(fileName.ifEmpty { app.str(R.string.statusPaused) })
                .setContentText(if (fileName.isEmpty()) null else app.str(R.string.statusPaused))
                .addAction(0, app.str(R.string.resume), DownloadService.command(app, DownloadService.ACTION_RESUME, taskId))
        }
        post(tag, builder)
    }

    fun cancelPaused(taskId: String?) = cancel(pausedTag(taskId))

    // ── 测试 ──

    /** @return 是否已交给系统；没有权限或「下载完成」渠道被关闭时为 false。 */
    fun sendTest(): Boolean {
        if (!notices.allows(NoticeChannel.Completed)) return false
        val tag = "fluxdown.test.${System.currentTimeMillis()}"
        post(
            tag,
            eventBuilder(NoticeChannel.Completed, openTask(LOCAL_HOST_ID, taskId = "", tag = "fluxdown.test"))
                .setContentTitle(app.str(R.string.doctorTestNotificationTitle))
                .setContentText(app.str(R.string.doctorTestNotificationBody)),
        )
        return true
    }

    // ── 公共 ──

    private fun linkOf(hostId: String): HostLink? =
        if (hostId == LOCAL_HOST_ID) host.hosts.local else host.hosts.current.value.takeIf { it.hostId == hostId }

    private fun openTask(hostId: String, taskId: String, tag: String): PendingIntent =
        OpenIntents.task(app, hostId, taskId, tag.hashCode(), Notices.identity("notice", tag))

    private fun eventBuilder(channel: NoticeChannel, open: PendingIntent): NotificationCompat.Builder =
        notices.builder(channel).setContentIntent(open).setAutoCancel(true)

    private fun post(tag: String, builder: NotificationCompat.Builder) = notices.post(tag, Notices.EVENT_ID, builder.build())

    private fun cancel(tag: String) = notices.cancel(tag, Notices.EVENT_ID)

    private fun completedTag(hostId: String, taskId: String) = "done.$hostId.$taskId"

    private fun failedTag(hostId: String, taskId: String) = "fail.$hostId.$taskId"

    private fun selectionTag(hostId: String, requestId: String) = "sel.$hostId.$requestId"

    private fun pausedTag(taskId: String?) = if (taskId == null) "paused-all" else "paused.$taskId"

    private companion object {
        /** 完成通知的 extras：成品的位置，见 [checkableSource]。 */
        const val EXTRA_SOURCE = "com.fluxdown.app.extra.SOURCE"

        /** 「只响声」的停留时间：长于常见提示音，移除通知可能中断声音。 */
        const val SOUND_ONLY_MS = 8_000L
    }
}
