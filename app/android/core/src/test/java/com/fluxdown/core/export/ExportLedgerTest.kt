package com.fluxdown.core.export

import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.host.TaskStatus
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

/** 导出状态机：中断后不遗忘半成品，失败不影响其余条目。 */
class ExportLedgerTest {
    private fun entry(id: String, tree: String = "content://tree/1") =
        ExportEntry(id, "$id.zip", "/dl/$id.zip", tree, move = false)

    private fun ledger(vararg ids: String) = ids.fold(ExportLedger()) { ledger, id -> ledger.enqueue(entry(id)) }

    private val other = ExportFailureReason.Other

    @Test fun entriesRunOneAfterAnother() {
        var ledger = ledger("a", "b").start("a", total = 10)
        assertNull(ledger.next)
        assertEquals("a", ledger.active?.taskId)
        assertEquals(1, ledger.waitingCount)
        ledger = ledger.finish("a", "content://doc/a")
        assertEquals("b", ledger.next?.taskId)
        assertEquals(ExportState.Done to 10L, ledger["a"]?.let { it.state to it.copied })
    }

    @Test fun progressNeverGoesBackOrPastTheTotal() {
        val started = ledger("a").start("a", total = 10).progress("a", 4)
        assertEquals(4L, started.progress("a", 2)["a"]?.copied)
        assertEquals(10L, started.progress("a", 50)["a"]?.copied)
        // 已失败的条目不再接受迟到的进度。
        assertEquals(0L, started.fail("a", "x", other).progress("a", 8)["a"]?.copied)
    }

    @Test fun interruptedCopyRestartsAndStillKnowsItsPartialFile() {
        val interrupted = ledger("a").start("a", total = 10).partial("a", "content://doc/part").progress("a", 6)
        val restored = ExportLedger.decode(interrupted.encode())
        assertEquals(interrupted, restored)
        val recovered = restored.recover()["a"]!!
        assertEquals(ExportState.Waiting, recovered.state)
        assertEquals(0L, recovered.copied)
        assertEquals("content://doc/part", recovered.partial)
    }

    @Test fun retryUsesTheCurrentFolderAndOnlyAppliesToFailures() {
        val failed = ledger("a").start("a", 10).partial("a", "content://doc/part").fail("a", "ENOSPC", ExportFailureReason.NoSpace)
        assertEquals("ENOSPC", failed["a"]?.toWire("空间不足")?.get("message"))
        assertEquals("空间不足", failed["a"]?.toWire("空间不足")?.get("text"))
        assertFalse("text" in failed["a"]!!.toWire())
        val retried = failed.retry("a", "content://tree/2")["a"]!!
        assertEquals(ExportState.Waiting to "content://tree/2", retried.state to retried.tree)
        assertNull(retried.error)
        assertEquals("content://doc/part", retried.partial)
        val done = ledger("a").start("a", 10).finish("a", "content://doc/a")
        assertSame(done, done.retry("a", "content://tree/2"))
        assertEquals(ExportState.Done, done.fail("a", "late", other)["a"]?.state)
    }

    @Test fun sameFileIsNotQueuedTwiceButANewDownloadStartsOver() {
        val copying = ledger("a").start("a", 10)
        assertSame(copying, copying.enqueue(entry("a")))
        val again = copying.finish("a", "content://doc/a").enqueue(entry("a"))
        assertEquals(ExportState.Waiting, again["a"]?.state)
        assertNull(again["a"]?.target)
    }

    @Test fun historyIsBoundedAndPendingEntriesAreKept() {
        var ledger = ledger("waiting")
        for (i in 0..ExportLedger.MAX_DONE) {
            ledger = ledger.enqueue(entry("t$i")).start("t$i", 1).finish("t$i", "content://doc/$i")
        }
        ledger = ledger.enqueue(entry("last"))
        assertNull(ledger["t0"])
        assertEquals(ExportLedger.MAX_DONE, ledger.entries.count { it.state == ExportState.Done })
        assertEquals(2, ledger.waitingCount)
    }

    @Test fun changingTheFolderMovesOnlyEntriesThatHaveNotStarted() {
        val ledger = ledger("copying", "waiting", "failed").start("copying", 10).fail("failed", "x", other).retarget("content://tree/2")
        assertEquals("content://tree/1", ledger["copying"]?.tree)
        assertEquals("content://tree/2", ledger["waiting"]?.tree)
        assertEquals("content://tree/1", ledger["failed"]?.tree)
    }

    @Test fun tasksFinishedWhileDisconnectedArePickedUpOnce() {
        fun task(id: String, status: TaskStatus, completedAt: Long) = TaskInfo(id, "$id.zip", "/dl", status, completedAt = completedAt)
        val tasks = listOf(
            task("late", TaskStatus.Completed, 130),
            task("old", TaskStatus.Completed, 100),
            task("new", TaskStatus.Completed, 120),
            task("paused", TaskStatus.Paused, 0),
        )
        val ledger = ExportLedger().handled(100)
        assertEquals(listOf("new", "late"), ledger.missed(tasks).map { it.taskId })
        assertEquals(emptyList<TaskInfo>(), ledger.handled(130).missed(tasks))
        // 重启后仍记得，时钟回拨不会倒退。
        val restored = ExportLedger.decode(ledger.handled(130).enqueue(entry("a")).encode())
        assertEquals(130L, restored.handled(90).handledThrough)
        // 没有记录（首次使用或台账损坏）时不导出历史任务。
        assertEquals(emptyList<TaskInfo>(), ExportLedger().missed(tasks))
    }

    @Test fun removingOneEntryKeepsTheRestAndTheRecord() {
        val ledger = ledger("a", "b").handled(50).remove("a")
        assertNull(ledger["a"])
        assertEquals("b", ledger.next?.taskId)
        assertEquals(50L, ledger.handledThrough)
    }

    @Test fun clearedRecordsDoNotStopTheCopy() {
        val ledger = ledger("copying", "waiting", "failed", "done")
            .start("done", 1).finish("done", "content://doc/done")
            .start("copying", 10).fail("failed", "x", other)
        for (id in listOf("copying", "waiting", "failed")) {
            assertFalse(id, ledger.endsWithRecord(id, sourceDeleted = false))
            assertTrue(id, ledger.endsWithRecord(id, sourceDeleted = true))
        }
        assertTrue(ledger.endsWithRecord("done", sourceDeleted = false))
        assertFalse(ledger.endsWithRecord("unknown", sourceDeleted = true))
    }

    @Test fun keptOriginalIsReportedOnlyWhenMoving() {
        fun finished(entry: ExportEntry) = ExportLedger().enqueue(entry).start("a", 1).finish("a", "content://doc/a")
        assertNull(finished(entry("a"))["a"]?.toWire()?.get("sourceKept"))
        val moved = finished(entry("a").copy(move = true))
        // 删除原文件之前就中断时，重启后如实显示为保留。
        assertEquals(true, ExportLedger.decode(moved.encode())["a"]?.toWire()?.get("sourceKept"))
        assertNull(moved.sourceDeleted("a")["a"]?.toWire()?.get("sourceKept"))
        assertEquals(true, finished(entry("a").copy(move = true, shared = true))["a"]?.toWire()?.get("sourceKept"))
    }

    @Test fun failuresWithTheSameReasonAreGroupedAndAnnouncedOnce() {
        val folder = ExportFailureReason.FolderUnavailable
        var ledger = ledger("a", "b", "c", "deleted")
            .fail("a", "x", folder).fail("b", "x", folder).fail("c", "x", ExportFailureReason.NoSpace)
            // 任务已删除，只是半成品还没清掉：不打扰用户。
            .fail("deleted", "x", folder, silent = true)
        fun failures() = ExportFailures.of(ledger.entries)
        assertEquals(
            listOf(
                ExportFailures(folder, listOf("a", "b"), listOf("a.zip", "b.zip"), unannounced = true),
                ExportFailures(ExportFailureReason.NoSpace, listOf("c"), listOf("c.zip"), unannounced = true),
            ),
            failures(),
        )

        // 重启后不重复通知发过的，还没发出的要补发。
        ledger = ExportLedger.decode(ledger.announced(listOf("a", "b")).encode())
        assertEquals(listOf(false, true), failures().map { it.unannounced })
        // 同一原因又有文件失败，或重试后再次失败，都算新的。
        val another = ledger.enqueue(entry("d")).fail("d", "x", folder)
        assertTrue(ExportFailures.of(another.entries).first().unannounced)
        val again = ledger.retry("a", "content://tree/2").fail("a", "x", folder)
        assertTrue(ExportFailures.of(again.entries).first().unannounced)
    }

    @Test fun recoveredFilesLeaveTheFailureNotice() {
        val failed = ledger("a", "b")
            .fail("a", "x", ExportFailureReason.NoSpace).fail("b", "x", ExportFailureReason.NoSpace).announced(listOf("a", "b"))
        val retried = failed.retry("a", "content://tree/1")
        assertEquals(listOf("b"), ExportFailures.of(retried.entries).single().taskIds)
        val saved = retried.start("a", 1).finish("a", "content://doc/a")
        assertEquals(emptyList<ExportFailures>(), ExportFailures.of(saved.remove("b").entries))
        // 重新下载后再次完成，旧的失败不再算数。
        assertEquals(emptyList<ExportFailures>(), ExportFailures.of(saved.enqueue(entry("b")).entries))
    }

    @Test fun damagedEntriesAreDropped() {
        assertEquals(ExportLedger(), ExportLedger.decode(null))
        assertEquals(ExportLedger(), ExportLedger.decode("{broken"))
        val text = """{"items":[{"taskId":"a","source":"/dl/a","tree":"t","state":"unknown"},5,
            {"taskId":"b","source":"/dl/b.zip","tree":"t","state":"failed","error":"x"}]}"""
        val entry = ExportLedger.decode(text).entries.single()
        // 没有文件名的旧条目用源路径的末段。
        assertEquals("b" to "b.zip", entry.taskId to entry.toWire()["name"])
    }
}
