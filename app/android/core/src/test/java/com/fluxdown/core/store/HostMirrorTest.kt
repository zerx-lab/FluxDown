package com.fluxdown.core.store

import com.fluxdown.core.host.HlsFragmentProgress
import com.fluxdown.core.host.HostEvent
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.HostSnapshot
import com.fluxdown.core.host.RuntimeStats
import com.fluxdown.core.host.SelectionRequest
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 外壳镜像：只投影活跃任务，基线静默，每次迁移只报告一次。 */
class HostMirrorTest {
    private val now = 1_760_000_000L
    private val seen = ArrayList<HostOccurrence>()
    private val mirror = HostMirror { seen += it }

    private fun task(id: String, status: TaskStatus, total: Long = 100) =
        TaskInfo(taskId = id, fileName = "$id.bin", saveDir = "/dl", status = status, downloadedBytes = 10, totalBytes = total)

    private fun load(
        vararg tasks: TaskInfo,
        loading: Boolean = false,
        fragments: Map<String, HlsFragmentProgress> = emptyMap(),
        config: Map<String, String> = emptyMap(),
        retryPending: Int = 0,
    ) = mirror.apply(
        HostSignal.Snapshot(
            HostSnapshot(
                tasksLoading = loading, tasks = tasks.toList(), fragments = fragments, stats = RuntimeStats(retryPendingTasks = retryPending),
                selections = emptyList(), config = config, queueIds = listOf("later", "main"),
                cloudDevices = emptyList(), linkDevices = emptyList(), preferences = null, cloudConnection = null,
            ),
        ),
        now,
    )

    private fun event(event: HostEvent) = mirror.apply(HostSignal.Event(event), now)

    private fun progress(id: String, status: TaskStatus, down: Long = 20, speed: Long = 0, error: String = "") =
        event(HostEvent.TaskProgress(id, status.wire, down, 100, speed, "", error))

    private val finished get() = seen.filterIsInstance<HostOccurrence.Finished>().map { it.event.kind to it.event.task.taskId }

    @Test fun projectsOnlyActiveTasksWhileLive() {
        load(task("a", TaskStatus.Downloading), task("b", TaskStatus.Paused), task("c", TaskStatus.Preparing))
        assertEquals(listOf("a", "c"), mirror.state().transfers.map { it.taskId })
        // 进度只改数值，不算结构变化。
        assertFalse(progress("a", TaskStatus.Downloading, down = 40, speed = 7))
        assertEquals(40L to 7L, mirror.state().transfers.first().let { it.downloadedBytes to it.speedBps })
        mirror.apply(HostSignal.Stale, now)
        assertEquals(emptyList<Transfer>(), mirror.state().transfers)
    }

    @Test fun completionThroughProgressIsReportedOnce() {
        load(task("a", TaskStatus.Downloading), task("done", TaskStatus.Completed))
        assertTrue(progress("a", TaskStatus.Completed, down = 100))
        event(HostEvent.TaskChanged(task("a", TaskStatus.Completed)))
        assertEquals(listOf(NotificationEvent.Kind.Completed to "a"), finished)
        assertEquals("/dl/a.bin", mirror.task("a")?.path)
        assertTrue(mirror.state().transfers.isEmpty())
    }

    @Test fun automaticRetriesStaySilentUntilTheHostGivesUp() {
        load(task("a", TaskStatus.Downloading))
        repeat(3) {
            progress("a", TaskStatus.Failed, error = "err")
            event(HostEvent.StatsChanged(RuntimeStats(retryPendingTasks = 1)))
            progress("a", TaskStatus.Preparing)
        }
        progress("a", TaskStatus.Failed, error = "err")
        assertTrue(finished.isEmpty())
        repeat(2) {
            event(HostEvent.TaskChanged(task("a", TaskStatus.Failed)))
            // 迟到的进度不会让同一次失败再通知一遍。
            progress("a", TaskStatus.Failed, error = "err")
        }
        assertEquals(listOf(NotificationEvent.Kind.Failed to "a"), finished)
    }

    /** 重试起跑时主机先带着旧状态重发任务，随后才是「准备中」：靠撤回取消还在合批的失败。 */
    @Test fun restartingWithdrawsAFailureRepeatedAtTheStartOfARetry() {
        load(task("a", TaskStatus.Downloading))
        progress("a", TaskStatus.Failed, error = "err")
        event(HostEvent.TaskChanged(task("a", TaskStatus.Failed)))
        seen.clear()
        progress("a", TaskStatus.Preparing)
        assertEquals(listOf<HostOccurrence>(HostOccurrence.TaskReopened("a")), seen)
    }

    @Test fun resyncTrustsFailuresOnlyWhenNothingAwaitsARetry() {
        load(task("a", TaskStatus.Downloading))
        val failed = arrayOf(task("a", TaskStatus.Failed), task("old", TaskStatus.Failed))
        load(*failed, retryPending = 1)
        assertTrue(finished.isEmpty())
        load(*failed)
        assertEquals(listOf(NotificationEvent.Kind.Failed to "a"), finished)
    }

    @Test fun reconnectIsSilent() {
        load(task("a", TaskStatus.Downloading))
        mirror.apply(HostSignal.Stale, now)
        load(task("a", TaskStatus.Completed))
        assertTrue(finished.isEmpty())
    }

    @Test fun downloadingAgainOrDeletingWithdrawsTheOldResult() {
        load(
            task("done", TaskStatus.Completed), task("bad", TaskStatus.Failed), task("idle", TaskStatus.Paused),
            task("gone", TaskStatus.Completed),
        )
        seen.clear()
        for (id in listOf("done", "bad", "idle")) event(HostEvent.TaskChanged(task(id, TaskStatus.Pending)))
        // 重同步后才发现少了的任务。
        val rest = arrayOf(task("done", TaskStatus.Pending), task("bad", TaskStatus.Pending), task("idle", TaskStatus.Pending))
        load(*rest)
        assertEquals(
            listOf(
                HostOccurrence.TaskReopened("done"), HostOccurrence.TaskReopened("bad"), HostOccurrence.PauseEnded("idle"),
                HostOccurrence.TaskRemoved("gone"),
            ),
            seen.filterNot { it is HostOccurrence.Synced },
        )
    }

    /** 「已暂停」的通知靠它撤下：不论在哪里继续、删除，也不论继续后是排队还是起跑。 */
    @Test fun leavingThePausedStateIsReportedOnceAndCounted() {
        load(task("a", TaskStatus.Paused), task("b", TaskStatus.Paused), task("c", TaskStatus.Downloading))
        assertEquals(2, mirror.state().pausedTasks)
        progress("c", TaskStatus.Paused)
        assertEquals(3, mirror.state().pausedTasks)
        seen.clear()
        event(HostEvent.TaskChanged(task("a", TaskStatus.Pending)))
        progress("a", TaskStatus.Preparing)
        progress("c", TaskStatus.Preparing)
        event(HostEvent.TaskDeleted("b"))
        assertEquals(
            listOf(HostOccurrence.PauseEnded("a"), HostOccurrence.PauseEnded("c"), HostOccurrence.TaskRemoved("b")),
            seen,
        )
        assertEquals(0, mirror.state().pausedTasks)
    }

    @Test fun partialTaskTableIsNotABaseline() {
        load(loading = true)
        event(HostEvent.TaskChanged(task("a", TaskStatus.Completed)))
        assertTrue(seen.isEmpty())
        load(task("a", TaskStatus.Completed))
        assertEquals(listOf(HostOccurrence.Synced(listOf(task("a", TaskStatus.Completed)))), seen)
    }

    @Test fun deletionMarkerRemovesTheTaskWithoutAFailure() {
        load(task("a", TaskStatus.Downloading))
        progress("a", TaskStatus.Failed, error = NotificationTracker.DELETED_MARKER)
        assertTrue(finished.isEmpty())
        assertTrue(HostOccurrence.TaskRemoved("a") in seen)
        assertNull(mirror.task("a"))
    }

    @Test fun fragmentCountsReplaceByteProgressUntilTheyBecomeInvalid() {
        load(task("vod", TaskStatus.Downloading, total = 0), fragments = mapOf("vod" to HlsFragmentProgress(50, 100)))
        assertEquals(0.5f, mirror.state().transfers.single().fraction!!, 1e-6f)
        event(HostEvent.FragmentsChanged("vod", HlsFragmentProgress(5, 0)))
        assertNull(mirror.state().transfers.single().fraction)
    }

    @Test fun selectionsRaiseAndClearOnce() {
        load(task("a", TaskStatus.Downloading))
        val request = SelectionRequest("s", "a", SelectionRequest.Kind.FileExists)
        repeat(2) { event(HostEvent.SelectionPending(request)) }
        assertEquals(listOf(request), mirror.state().selections)
        repeat(2) { event(HostEvent.SelectionResolved("s")) }
        assertEquals(
            listOf(HostOccurrence.SelectionRaised(request), HostOccurrence.SelectionCleared("s")),
            seen.filterNot { it is HostOccurrence.Synced },
        )
    }

    @Test fun defaultQueueFallsBackWhenTheConfiguredOneIsGone() {
        load(config = mapOf("default_queue_id" to "later"))
        assertEquals("later", mirror.state().defaultQueueId())
        event(HostEvent.QueuesChanged(listOf("other", "main")))
        assertEquals("main", mirror.state().defaultQueueId())
    }
}
