package com.fluxdown.core.store

import com.fluxdown.core.host.SelectionRequest
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 完成 / 失败迁移检测与合批。 */
class NotificationTrackerTest {
    @Test fun soundOnlyMergesEachCompletedBatchIntoOneItem() {
        fun event(kind: NotificationEvent.Kind, id: String) =
            NotificationEvent(kind, TaskInfo(id, "$id.bin", "/d", TaskStatus.Completed))
        val done = listOf(event(NotificationEvent.Kind.Completed, "a"), event(NotificationEvent.Kind.Completed, "b"))
        val failed = listOf(event(NotificationEvent.Kind.Failed, "c"), event(NotificationEvent.Kind.Failed, "d"))
        assertEquals(
            listOf(NotificationItem.Summary(NotificationEvent.Kind.Completed, 2, listOf("a.bin", "b.bin"))) +
                failed.map { NotificationItem.Single(it) },
            NotificationBatch.plan(done + failed, singleCompletion = true),
        )
        assertEquals(done.map { NotificationItem.Single(it) }, NotificationBatch.plan(done))
    }

    private val now = 1_760_000_000L

    private fun task(id: String, status: TaskStatus, error: String = "", createdAt: Long = 0, completedAt: Long = 0) = TaskInfo(
        taskId = id, fileName = "$id.bin", saveDir = "/dl", status = status, errorMessage = error,
        createdAt = createdAt, completedAt = completedAt,
    )

    private fun selection(id: String) = SelectionRequest(id, "t-$id", SelectionRequest.Kind.Other)

    private fun seeded(vararg tasks: TaskInfo, selections: List<SelectionRequest> = emptyList()) =
        NotificationTracker().apply { seed(tasks.toList(), selections) }

    private fun event(id: String, kind: NotificationEvent.Kind = NotificationEvent.Kind.Completed) =
        NotificationEvent(kind, task(id, if (kind == NotificationEvent.Kind.Failed) TaskStatus.Failed else TaskStatus.Completed))

    @Test fun baselineIsSilentAndTransitionsNotifyOnce() {
        val tracker = seeded(task("old", TaskStatus.Completed), task("a", TaskStatus.Downloading), task("b", TaskStatus.Downloading))
        assertNull(tracker.onTask(task("old", TaskStatus.Completed), now))
        val done = task("a", TaskStatus.Completed)
        val failed = task("b", TaskStatus.Failed, error = "timeout")
        assertEquals(NotificationEvent(NotificationEvent.Kind.Completed, done), tracker.onTask(done, now))
        assertEquals(NotificationEvent(NotificationEvent.Kind.Failed, failed), tracker.onTask(failed, now))
        assertNull(tracker.onTask(done, now))
        assertNull(tracker.onTask(failed, now))
    }

    @Test fun nothingIsReportedWithoutABaseline() {
        val tracker = NotificationTracker()
        assertNull(tracker.onTask(task("a", TaskStatus.Completed, completedAt = now), now))
        // 断线会丢弃基线：重连后同步来的完成不是新事件。
        tracker.seed(listOf(task("b", TaskStatus.Downloading)), emptyList())
        tracker.reset()
        assertNull(tracker.onTask(task("b", TaskStatus.Completed, completedAt = now), now))
        assertFalse(tracker.onSelection("s"))
    }

    @Test fun redownloadNotifiesAgain() {
        val tracker = seeded(task("a", TaskStatus.Completed))
        assertNull(tracker.onTask(task("a", TaskStatus.Pending), now))
        assertEquals("a", tracker.onTask(task("a", TaskStatus.Completed), now)?.task?.taskId)
    }

    @Test fun deletedMarkerIsNotAFailure() {
        val tracker = seeded(task("a", TaskStatus.Downloading))
        assertNull(tracker.onTask(task("a", TaskStatus.Failed, error = NotificationTracker.DELETED_MARKER), now))
    }

    @Test fun unseenTerminalTasksNotifyOnlyWhenFresh() {
        val tracker = seeded(task("removed", TaskStatus.Completed))
        tracker.onRemoved("removed")
        val reported = listOf(
            task("quick", TaskStatus.Completed, completedAt = now - 5),
            task("history", TaskStatus.Completed, completedAt = now - 3600),
            task("undated", TaskStatus.Completed),
            task("bad", TaskStatus.Failed, error = "x", createdAt = now - 2),
            task("badHistory", TaskStatus.Failed, error = "x", createdAt = now - 9999),
            task("removed", TaskStatus.Completed),
        ).mapNotNull { tracker.onTask(it, now)?.task?.taskId }
        assertEquals(listOf("quick", "bad"), reported)
    }

    @Test fun selectionsAlreadyPendingAreNotNewButAreCleared() {
        val tracker = seeded(selections = listOf(selection("old")))
        assertFalse(tracker.onSelection("old"))
        assertTrue(tracker.onSelection("new"))
        assertFalse(tracker.onSelection("new"))
        assertTrue(tracker.onSelectionResolved("old"))
        assertFalse(tracker.onSelectionResolved("old"))
    }

    // ── 合批 ──

    @Test fun fewEventsStayIndividual() {
        assertEquals(
            listOf(NotificationItem.Single(event("a")), NotificationItem.Single(event("b"))),
            NotificationBatch.plan(listOf(event("a"), event("b"))),
        )
    }

    @Test fun completionsAndFailuresSummarizeIndependently() {
        val failed = NotificationEvent.Kind.Failed
        val items = NotificationBatch.plan(
            listOf(event("a"), event("x", failed), event("b"), event("c"), event("d"), event("y", failed)),
        )
        assertEquals(
            listOf(
                NotificationItem.Summary(NotificationEvent.Kind.Completed, 4, listOf("a.bin", "b.bin", "c.bin")),
                NotificationItem.Single(event("x", failed)),
                NotificationItem.Single(event("y", failed)),
            ),
            items,
        )
    }
}
