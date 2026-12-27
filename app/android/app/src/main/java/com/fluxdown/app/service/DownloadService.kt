package com.fluxdown.app.service

import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.widget.Toast
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.export.ExportDomain
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.awaitLive
import com.fluxdown.app.host.domain
import com.fluxdown.app.host.host
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeErrors
import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.store.HostOccurrence
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 本机下载的前台服务（`dataSync`）：本机引擎或完成后复制在工作时存在，让进程在后台继续。
 *
 * 与界面无关：划掉最近任务后仍在，由 [HostContext.localActivity] 决定何时停止。没有通知权限时照常运行，只是看不到通知。
 * 启动入口见 [start]；通知上的暂停、继续也经它送达，进程已被回收时会重新启动本机引擎。
 */
class DownloadService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private lateinit var context: HostContext
    private lateinit var notices: Notices
    private lateinit var progress: ProgressNotices
    private lateinit var locks: TransferLocks

    private var watcher: Job? = null
    private var foreground = false

    /** 本次进入前台后见过本机忙碌；此前要多等一会儿，任务状态可能还没到。 */
    private var sawBusy = false

    /** 最近一次已交付的启动；停止只针对它，在途的新启动会让 [stopSelfResult] 返回 false。 */
    private var lastStartId = 0

    /** 正在执行的通知动作数；执行期间不停止服务。 */
    private val commands = MutableStateFlow(0)

    private val dismissals = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.action) {
                ACTION_DISMISS_SUMMARY -> progress.onSummaryDismissed()
                ACTION_DISMISS_CARD -> intent.data?.lastPathSegment?.let(progress::onCardDismissed)
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        context = host
        notices = Notices(context.app)
        progress = ProgressNotices(context, notices)
        locks = TransferLocks(this)
        val filter = IntentFilter().apply {
            addAction(ACTION_DISMISS_SUMMARY)
            addAction(ACTION_DISMISS_CARD)
            addDataScheme(Notices.SCHEME)
        }
        ContextCompat.registerReceiver(this, dismissals, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        scope.launch {
            context.hosts.notices.collect { notice ->
                if (notice.hostId != LOCAL_HOST_ID) return@collect
                when (val occurrence = notice.occurrence) {
                    is HostOccurrence.Finished -> progress.onTaskEnded(occurrence.event.task.taskId)
                    is HostOccurrence.TaskRemoved -> progress.onTaskEnded(occurrence.taskId)
                    else -> Unit
                }
            }
        }
        AppDiagnostics.event("download service created")
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        lastStartId = startId
        // 已在前台时不重新发布：用户可能刚划掉总进度。
        val entered = foreground || enterForeground()
        intent?.action?.let { runCommand(it, intent.data?.lastPathSegment) }
        if (!entered) {
            stopSelf(startId)
            return START_NOT_STICKY
        }
        // 每次启动都重新计时：外部唤起会在新任务的状态到达之前请求启动，旧的宽限不能紧接着把服务停掉。
        watcher?.cancel()
        watcher = scope.launch { watch() }
        return START_NOT_STICKY
    }

    private fun enterForeground(): Boolean = try {
        ServiceCompat.startForeground(
            this, Notices.SUMMARY_ID, progress.summary(), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
        )
        foreground = true
        true
    } catch (e: IllegalStateException) {
        // Android 12+ 后台启动受限，或 Android 15+ 当天的 dataSync 时长已用完。
        AppDiagnostics.event("download service cannot enter foreground: ${e.javaClass.simpleName}")
        false
    }

    private suspend fun watch(): Unit = coroutineScope {
        launch { keepAwake() }
        launch { refreshNotices() }
        context.localActivity.collectLatest { activity ->
            if (activity.busy) {
                sawBusy = true
                // 会话断线时引擎可能仍在工作，只按有限宽限保留。
                if (activity.stale && activity.export == null) {
                    delay(STALE_KEEP_MS)
                    stopIfDone("local session is stale")
                }
            } else {
                commands.first { it == 0 }
                delay(if (sawBusy) IDLE_GRACE_MS else START_GRACE_MS)
                // 先发完成通知再停：停止会释放 CPU 锁，熄屏时合批计时随之停住，通知和提示音会迟到。
                awaitNoticesPosted()
                stopIfDone("idle")
            }
        }
    }

    private suspend fun refreshNotices() {
        combine(context.localActivity, context.prefs.values) { activity, _ -> activity.busy }
            .conflate()
            .collect { busy ->
                if (busy) progress.refresh()
                delay(REFRESH_MS)
            }
    }

    private suspend fun keepAwake() {
        context.localActivity
            .map { it.needsCpu to it.transferring }
            .distinctUntilChanged()
            .collectLatest { (needCpu, needWifi) ->
                // 任务交接时活跃数会短暂归零，这时休眠会耽误下一个任务。
                if (!needCpu) delay(LOCK_GRACE_MS)
                locks.hold(needCpu, needWifi)
                while (needCpu) {
                    delay(TransferLocks.RENEW_MS)
                    locks.hold(needCpu = true, needWifi = needWifi)
                }
            }
    }

    /**
     * 只停止已交付的最后一次启动：若又有 `startForegroundService` 在途，无条件停止会让系统以
     * ForegroundServiceDidNotStartInTimeException 结束整个进程。
     */
    private fun stopIfDone(reason: String) {
        if (!stopSelfResult(lastStartId)) {
            AppDiagnostics.event("download service kept ($reason): newer start pending")
            return
        }
        AppDiagnostics.event("download service stopping: $reason")
        leaveForeground()
    }

    private fun leaveForeground() {
        watcher?.cancel()
        locks.release()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        foreground = false
        sawBusy = false
        progress.endRound()
    }

    /** Android 15+：`dataSync` 后台每 24 小时累计 6 小时，到点必须立即停止；回到前台时由 [NotificationDomain] 重新启动。 */
    override fun onTimeout(startId: Int, fgsType: Int) {
        AppDiagnostics.event("download service timed out; waiting for the app to return to foreground")
        leaveForeground()
        stopSelf()
    }

    override fun onDestroy() {
        if (foreground) leaveForeground()
        scope.cancel()
        unregisterReceiver(dismissals)
        AppDiagnostics.event("download service destroyed")
        super.onDestroy()
    }

    // ── 通知动作 ──

    /** 始终作用于本机主机，与当前查看的主机无关。在应用作用域执行，服务停止不会中断它。 */
    private fun runCommand(action: String, taskId: String?) {
        commands.update { it + 1 }
        context.scope.launch {
            try {
                context.hosts.local.awaitLive()
                when (action) {
                    ACTION_PAUSE -> if (taskId != null) pause(taskId)
                    ACTION_RESUME -> if (taskId != null) resume(taskId)
                    ACTION_PAUSE_ALL -> pause(null)
                    ACTION_RESUME_ALL -> resume(null)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                AppDiagnostics.event("notification action failed (${action.substringAfterLast('.')}): ${BridgeErrors.code(e)}")
                Toast.makeText(context.app, context.app.str(R.string.appNotifActionFailed), Toast.LENGTH_LONG).show()
            } finally {
                commands.update { it - 1 }
            }
        }
    }

    /** [taskId] 为 null 表示全部。 */
    private suspend fun pause(taskId: String?) {
        invoke("daemon.task.pause", taskId)
        val activity = context.localActivity
        // 直播录制的暂停是「停止并保存」，封装完才停下；这期间仍在下载，进度通知照常显示。
        withTimeoutOrNull(STOP_MS) {
            activity.first { now ->
                !now.stale && if (taskId == null) !now.downloading else now.transfers.none { it.taskId == taskId }
            }
        } ?: return
        // 统计晚一步到，等它跟上才知道还有没有别的任务。
        withTimeoutOrNull(SETTLE_MS) { activity.first { it.active <= it.transfers.size } }
        // 进度通知先撤下，再换成「已暂停」，同一任务始终只有一条通知。
        if (!activity.value.busy) awaitNoticesPosted()
        if (foreground && !activity.value.busy) stopIfDone("paused from notification")
        // 点下时可能刚好完成、失败或被删除，等待期间也可能又被继续：确实停着才说「已暂停」。
        if (taskId == null) {
            if (context.hosts.local.state.value.pausedTasks > 0) taskNotices().postPaused(null, "")
        } else {
            val task = context.hosts.local.task(taskId)
            if (task?.status == TaskStatus.Paused) taskNotices().postPaused(taskId, task.fileName)
        }
    }

    private suspend fun resume(taskId: String?) {
        invoke("daemon.task.resume", taskId)
        if (taskId != null) {
            taskNotices().cancelPaused(taskId)
            return
        }
        // 停止的队列和要单独继续的任务不随「全部恢复」开始，主机照样答复成功。有任务动了，
        // 「已暂停」会自己撤下；一个都没动就留着。
        val local = context.hosts.local.state
        withTimeoutOrNull(SETTLE_MS) { local.first { it.pausedTasks == 0 } }
        val left = local.value.pausedTasks
        if (left > 0) Toast.makeText(context.app, context.app.str(R.string.appNotifResumeLeft, "n" to left), Toast.LENGTH_LONG).show()
    }

    private suspend fun invoke(method: String, taskId: String?) {
        val session = context.hosts.local.session()
        if (taskId == null) session.invoke("${method}All") else session.invoke(method, jsonObject("taskId" to taskId).toJson())
    }

    private fun taskNotices(): TaskNotices = context.app.domain<NotificationDomain>().taskNotices

    private suspend fun awaitNoticesPosted() {
        taskNotices().awaitLocalPosted()
        context.app.domain<ExportDomain>().awaitFailuresAnnounced()
    }

    companion object {
        internal const val ACTION_PAUSE = "com.fluxdown.app.action.PAUSE_TASK"
        internal const val ACTION_RESUME = "com.fluxdown.app.action.RESUME_TASK"
        internal const val ACTION_PAUSE_ALL = "com.fluxdown.app.action.PAUSE_ALL"
        internal const val ACTION_RESUME_ALL = "com.fluxdown.app.action.RESUME_ALL"
        private const val ACTION_DISMISS_CARD = "com.fluxdown.app.action.DISMISS_TASK_PROGRESS"
        private const val ACTION_DISMISS_SUMMARY = "com.fluxdown.app.action.DISMISS_PROGRESS"

        /** 两轮刷新的最小间隔。 */
        private const val REFRESH_MS = 1_000L

        /** 空闲后的宽限，覆盖任务交接；短于完成通知的合批窗口，完成通知一发出进度通知就撤下。 */
        private const val IDLE_GRACE_MS = 1_500L

        /** 启动后等待任务状态到达的时间。 */
        private const val START_GRACE_MS = 10_000L
        private const val STALE_KEEP_MS = 60_000L
        private const val LOCK_GRACE_MS = 10_000L

        /** 暂停之后等任务停下的上限；封装录制内容的时间随它的长度增加。 */
        private const val STOP_MS = 600_000L

        /** 任务停下之后等统计更新的上限。 */
        private const val SETTLE_MS = 3_000L

        /** 启动或续期。系统拒绝后台启动时只记诊断，下载照常进行，回到前台时会再次启动。 */
        fun start(context: Context, reason: String) {
            try {
                ContextCompat.startForegroundService(context, Intent(context, DownloadService::class.java))
            } catch (e: IllegalStateException) {
                AppDiagnostics.event("download service start refused ($reason): ${e.javaClass.simpleName}")
            }
        }

        /** 通知按钮；从通知触发的前台服务启动不受后台限制。 */
        internal fun command(context: Context, action: String, taskId: String?): PendingIntent {
            val intent = Intent(context, DownloadService::class.java).setAction(action)
            if (taskId != null) intent.setData(Notices.identity("task", taskId))
            return PendingIntent.getForegroundService(context, 0, intent, FLAGS)
        }

        internal fun dismissCard(context: Context, taskId: String): PendingIntent =
            dismissal(context, ACTION_DISMISS_CARD, taskId)

        internal fun dismissSummary(context: Context): PendingIntent =
            dismissal(context, ACTION_DISMISS_SUMMARY, "summary")

        private fun dismissal(context: Context, action: String, id: String): PendingIntent = PendingIntent.getBroadcast(
            context, 0,
            Intent(action).setPackage(context.packageName).setData(Notices.identity("task-progress", id)),
            FLAGS,
        )

        private const val FLAGS = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    }
}
