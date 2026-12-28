package com.fluxdown.app.service

import android.app.Notification
import android.app.PendingIntent
import androidx.core.app.NotificationCompat
import com.fluxdown.app.R
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.OpenIntents
import com.fluxdown.app.host.bool
import com.fluxdown.app.i18n.str
import com.fluxdown.core.format.Format
import com.fluxdown.core.notify.ExportActivity
import com.fluxdown.core.notify.LocalActivity
import com.fluxdown.core.notify.ProgressPlan
import com.fluxdown.core.notify.ProgressPlanner
import com.fluxdown.core.store.Transfer
import com.fluxdown.core.store.TransferSummary
import kotlinx.coroutines.delay

/**
 * 本机下载的进度通知：一条总进度（前台服务通知）加多任务时的单任务卡片，内容与条数由 [ProgressPlanner] 决定。
 *
 * 系统对同等重要的通知按 `when` 新者在前排序，而 builder 默认取构建时刻，刷新会让通知轮流抢位。
 * 这里固定为：总进度 = 服务创建时刻，卡片按首次出现依次早 1 毫秒。
 *
 * 只请求提升总进度（Android 16 实时更新）：标准模板、常驻、非分组摘要。较低版本忽略该请求。
 */
internal class ProgressNotices(private val host: HostContext, private val notices: Notices) {
    private val app = host.app
    private val planner = ProgressPlanner()
    private val anchorMs = System.currentTimeMillis()
    private var cardSeq = 0
    private val cards = HashMap<String, Card>()
    private val intents = HashMap<String, TaskIntents>()

    private class Card(val rankMs: Long) {
        var shown: Transfer? = null
    }

    private inner class TaskIntents(taskId: String) {
        val open: PendingIntent = OpenIntents.task(
            app, LOCAL_HOST_ID, taskId, Notices.CARD_ID, Notices.identity("task-progress", taskId),
        )
        val dismiss: PendingIntent = DownloadService.dismissCard(app, taskId)
        val pause: PendingIntent = DownloadService.command(app, DownloadService.ACTION_PAUSE, taskId)
    }

    private val openDownloads by lazy { OpenIntents.task(app, LOCAL_HOST_ID, "", Notices.SUMMARY_ID) }
    private val dismissSummary by lazy { DownloadService.dismissSummary(app) }
    private val pauseAll by lazy { DownloadService.command(app, DownloadService.ACTION_PAUSE_ALL, null) }

    /** 进入前台时的总进度。 */
    fun summary(): Notification {
        val activity = host.localActivity.value
        return buildSummary(planner.plan(activity, cardsEnabled()))
    }

    /** 按最新状态刷新一轮；卡片之间留出间隔，避免超过系统对单应用的更新速率限制。 */
    suspend fun refresh() {
        val activity = host.localActivity.value
        val plan = planner.plan(activity, cardsEnabled())
        intents.keys.retainAll(activity.transfers.mapTo(HashSet()) { it.taskId })
        // 先撤卡片再更新总进度：只剩一个任务时不会同时出现两条它的通知。
        removeCardsExcept(plan.cards.mapTo(HashSet()) { it.taskId })
        if (!planner.summaryDismissed) notices.post(null, Notices.SUMMARY_ID, buildSummary(plan))
        for (planned in plan.cards) {
            if (cards[planned.taskId]?.shown == planned) continue
            delay(POST_INTERVAL_MS)
            // 等待期间任务可能已结束、卡片被划掉或渠道被关闭；进度取发布时的最新值。
            val latest = planner.plan(host.localActivity.value, cardsEnabled()).cards
                .firstOrNull { it.taskId == planned.taskId } ?: continue
            val card = cards.getOrPut(latest.taskId) { Card(anchorMs - ++cardSeq) }
            notices.post(latest.taskId, Notices.CARD_ID, buildCard(latest, card))
            card.shown = latest
        }
    }

    fun onSummaryDismissed() = planner.dismissSummary()

    fun onCardDismissed(taskId: String) {
        planner.dismissCard(taskId)
        cards.remove(taskId)
        // 划除与送达之间可能刚好又更新过一次。
        notices.cancel(taskId, Notices.CARD_ID)
    }

    fun onTaskEnded(taskId: String) = planner.onTaskEnded(taskId)

    /** 一轮忙碌期结束：撤掉全部卡片，划除记录随之失效。 */
    fun endRound() {
        removeCardsExcept(emptySet())
        intents.clear()
        planner.endRound()
    }

    private fun removeCardsExcept(taskIds: Set<String>) {
        val entries = cards.keys.iterator()
        while (entries.hasNext()) {
            val taskId = entries.next()
            if (taskId in taskIds) continue
            notices.cancel(taskId, Notices.CARD_ID)
            entries.remove()
        }
    }

    private fun cardsEnabled(): Boolean =
        host.prefs.bool("mobile.notify_task_progress", true) && notices.allows(NoticeChannel.TaskProgress)

    // ── 内容 ──

    private fun buildCard(transfer: Transfer, card: Card): Notification {
        val task = intentsOf(transfer.taskId)
        return progressBuilder(NoticeChannel.TaskProgress, card.rankMs)
            .describe(transfer, waiting = null)
            .setContentIntent(task.open)
            .setDeleteIntent(task.dismiss)
            .addAction(0, app.str(R.string.pause), task.pause)
            .build()
    }

    private fun buildSummary(plan: ProgressPlan): Notification {
        val builder = progressBuilder(NoticeChannel.Downloads, anchorMs)
            .setContentIntent(openDownloads)
            .setDeleteIntent(dismissSummary)
            .setOngoing(true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
        val fraction = when (val summary = plan.summary) {
            is ProgressPlan.Summary.One -> {
                val task = intentsOf(summary.transfer.taskId)
                builder.describe(summary.transfer, waitingLabel(summary.waiting))
                    .setContentIntent(task.open)
                    .addAction(0, app.str(R.string.pause), task.pause)
                summary.transfer.fraction
            }
            is ProgressPlan.Summary.Many -> {
                val total = TransferSummary.of(summary.transfers)
                builder.describe(summary, total).addAction(0, app.str(R.string.pauseAll), pauseAll)
                total.fraction
            }
            is ProgressPlan.Summary.Counting -> {
                builder.describe(summary)
                null
            }
            is ProgressPlan.Summary.Exporting -> {
                builder.describe(summary.export)
                null
            }
            ProgressPlan.Summary.Working -> {
                builder.setContentTitle(app.str(R.string.appNotifWorking)).setProgress(0, 0, true)
                null
            }
        }
        if (plan.promote) {
            builder.setRequestPromotedOngoing(true)
            // 大小未知时状态栏只显示图标，不编造百分比。
            fraction?.let { builder.setShortCriticalText(percent(it)) }
        }
        return builder.build()
    }

    private fun intentsOf(taskId: String): TaskIntents = intents.getOrPut(taskId) { TaskIntents(taskId) }

    private fun progressBuilder(channel: NoticeChannel, rankMs: Long) = notices.builder(channel)
        .setOnlyAlertOnce(true)
        .setWhen(rankMs)
        .setShowWhen(false)
        .setCategory(NotificationCompat.CATEGORY_PROGRESS)

    private fun NotificationCompat.Builder.describe(transfer: Transfer, waiting: String?): NotificationCompat.Builder {
        val amount = transfer.hlsFragments?.let { fragmentsLabel(it.written, it.total) }
            ?: sizeLabel(transfer.downloadedBytes, transfer.totalBytes)
        // 分片计数的点播没有可靠的总字节数，不估剩余时间。
        val eta = if (transfer.hlsFragments == null) transfer.etaSeconds else null
        return setContentTitle(transfer.fileName.ifEmpty { activeLabel(1) })
            .setContentText(joined(speedLabel(transfer.speedBps), amount, eta?.let(::remainingLabel), waiting))
            .progress(transfer.fraction)
    }

    private fun NotificationCompat.Builder.describe(
        summary: ProgressPlan.Summary.Many,
        total: TransferSummary,
    ): NotificationCompat.Builder {
        val headline = joined(
            speedLabel(total.speedBps),
            total.etaSeconds?.let(::remainingLabel),
            waitingLabel(summary.waiting),
        )
        if (summary.details.isNotEmpty()) {
            val body = buildList {
                add(headline)
                summary.details.take(DETAIL_LINES).mapTo(this, ::detailLine)
                val more = summary.details.size - DETAIL_LINES
                if (more > 0) add(app.str(R.string.andMoreFiles, "count" to more))
            }
            setStyle(NotificationCompat.BigTextStyle().bigText(body.joinToString("\n")))
        }
        return setContentTitle(activeLabel(summary.transfers.size)).setContentText(headline).progress(total.fraction)
    }

    private fun NotificationCompat.Builder.describe(summary: ProgressPlan.Summary.Counting) {
        when {
            summary.active > 0 ->
                setContentTitle(activeLabel(summary.active))
                    .setContentText(joined(speedLabel(summary.downBps), waitingLabel(summary.waiting)))
            summary.waiting > 0 -> setContentTitle(waitingLabel(summary.waiting))
            // 服务先于任务状态启动。
            else -> setContentTitle(app.str(R.string.mobileDlNotifChannel))
        }
    }

    private fun NotificationCompat.Builder.describe(export: ExportActivity) {
        setContentTitle(app.str(R.string.appNotifExporting))
            .setContentText(joined(export.fileName, sizeLabel(export.copied, export.total), waitingLabel(export.waiting)))
            .progress(if (export.total > 0) (export.copied.toDouble() / export.total).coerceIn(0.0, 1.0).toFloat() else null)
    }

    private fun detailLine(transfer: Transfer): String {
        val progress = transfer.hlsFragments?.let { fragmentsLabel(it.written, it.total) }
            ?: transfer.fraction?.let(::percent)
            ?: Format.bytes(transfer.downloadedBytes).toString()
        val name = transfer.fileName.ifEmpty { app.str(R.string.appTaskNamePending) }
        return joined(name, progress, Format.speed(transfer.speedBps).toString())
    }

    /** 进度条与页眉百分比；没有可用比例时为不确定态。 */
    private fun NotificationCompat.Builder.progress(fraction: Float?): NotificationCompat.Builder =
        if (fraction == null) {
            setProgress(0, 0, true)
        } else {
            setProgress(PROGRESS_MAX, (fraction * PROGRESS_MAX).toInt(), false).setSubText(percent(fraction))
        }

    private fun activeLabel(count: Int): String = app.str(R.string.mobileDlNotifActive, "n" to count)

    private fun waitingLabel(count: Int): String? =
        if (count > 0) app.str(R.string.mobileDlNotifWaiting, "n" to count) else null

    private fun speedLabel(bytesPerSecond: Long): String =
        app.str(R.string.mobileDlNotifSpeed, "speed" to Format.speed(bytesPerSecond))

    private fun fragmentsLabel(written: Long, total: Long): String =
        app.str(R.string.hlsFragmentProgress, "done" to written, "total" to total)

    private fun sizeLabel(done: Long, total: Long): String =
        if (total > 0) "${Format.bytes(done)} / ${Format.bytes(total)}" else Format.bytes(done).toString()

    private fun remainingLabel(seconds: Long): String {
        val time = when {
            seconds < 60 -> app.str(R.string.etaSeconds, "n" to seconds)
            seconds < 3600 -> app.str(R.string.etaMinutes, "n" to (seconds + 59) / 60)
            else -> app.str(R.string.etaHours, "n" to seconds / 3600) + " " +
                app.str(R.string.etaMinutes, "n" to seconds % 3600 / 60)
        }
        return app.str(R.string.mobileDlNotifRemaining, "time" to time)
    }

    private fun percent(fraction: Float): String = "${(fraction * 100).toInt()}%"

    private fun joined(vararg parts: String?): String = parts.filterNotNull().joinToString(" · ")

    private companion object {
        /** 系统按包估算更新速率（默认每秒 5 条），给完成与失败提醒留余量。 */
        const val POST_INTERVAL_MS = 300L

        /** 总进度展开后最多列出的任务数。 */
        const val DETAIL_LINES = 5
        const val PROGRESS_MAX = 1000
    }
}
