package com.fluxdown.core.notify

import com.fluxdown.core.host.TaskStatus
import com.fluxdown.core.store.Transfer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 进度通知的条数、顺序与划除规则。 */
class ProgressPlanTest {
    private val planner = ProgressPlanner()

    private fun transfer(id: String, status: TaskStatus = TaskStatus.Downloading) =
        Transfer(id, "$id.bin", 10, 100, 1, status)

    private fun plan(vararg transfers: Transfer, cards: Boolean = true) =
        planner.plan(LocalActivity(active = transfers.size, transfers = transfers.toList()), cards)

    private fun cards(vararg ids: String) = plan(*ids.map { transfer(it) }.toTypedArray()).cards.map { it.taskId }

    @Test fun oneTaskHasExactlyOneNotification() {
        val single = plan(transfer("a"))
        assertEquals(ProgressPlan.Summary.One(transfer("a"), waiting = 0), single.summary)
        assertTrue(single.cards.isEmpty())
        // 第二个任务只是在准备：总进度算两个，卡片只给正在下载的。
        val two = plan(transfer("a"), transfer("b", TaskStatus.Preparing))
        assertEquals(listOf("a"), two.cards.map { it.taskId })
        assertTrue((two.summary as ProgressPlan.Summary.Many).details.isEmpty())
    }

    @Test fun detailsMoveIntoTheSummaryWhenCardsAreOff() {
        val plan = plan(transfer("a"), transfer("b"), cards = false)
        assertTrue(plan.cards.isEmpty())
        assertEquals(listOf("a", "b"), (plan.summary as ProgressPlan.Summary.Many).details.map { it.taskId })
    }

    @Test fun shownCardsKeepTheirOrderAndPlace() {
        assertEquals(listOf("a", "b", "c"), cards("a", "b", "c"))
        // 队列重排不移动已显示的卡片，新任务排在最后。
        assertEquals(listOf("a", "b", "c", "y"), cards("y", "c", "b", "a"))
    }

    @Test fun cardsAreCappedAndFreedSlotsAreReused() {
        assertEquals(listOf("a", "b", "c", "d"), cards("a", "b", "c", "d", "e"))
        assertEquals(listOf("b", "c", "d", "e"), cards("b", "c", "d", "e"))
    }

    @Test fun dismissedCardStaysAwayUntilTheTaskEnds() {
        cards("a", "b", "c")
        planner.dismissCard("b")
        assertEquals(listOf("a", "c"), cards("a", "b", "c"))
        // 等待自动重试时暂时不活跃，不算结束。
        cards("a", "c")
        assertEquals(listOf("a", "c"), cards("a", "b", "c"))
        planner.onTaskEnded("b")
        assertEquals(listOf("a", "c", "b"), cards("a", "b", "c"))
    }

    @Test fun dismissalSurvivesPreparingAndRetryWait() {
        plan(transfer("a", TaskStatus.Preparing))
        planner.dismissSummary()
        assertTrue(cards("a").isEmpty())

        planner.endRound()
        plan(transfer("a"))
        // 任务正等着重试，这时划掉的仍是它的通知。
        plan()
        planner.dismissSummary()
        assertTrue(cards("a").isEmpty())
    }

    @Test fun dismissedSummaryReturnsInTheNextRound() {
        planner.dismissSummary()
        assertTrue(planner.summaryDismissed)
        planner.endRound()
        assertFalse(planner.summaryDismissed)
    }

    @Test fun dismissingTheOnlyTaskDoesNotBringItBackAsACard() {
        plan(transfer("a"))
        planner.dismissSummary()
        assertTrue(cards("a").isEmpty())
        assertEquals(listOf("b"), cards("a", "b"))
    }

    @Test fun theLastTaskKeepsItsCardOnceTheSummaryIsDismissed() {
        cards("a", "b")
        planner.dismissSummary()
        assertEquals(listOf("b"), cards("b"))
    }

    @Test fun queuedTasksAloneDoNotKeepTheDeviceAwake() {
        val queued = LocalActivity(pending = 3)
        assertTrue(queued.busy)
        assertFalse(queued.needsCpu)
        assertTrue(LocalActivity(retryPending = 1).needsCpu)
        assertFalse(LocalActivity(retryPending = 1).transferring)
        assertTrue(LocalActivity(active = 1).transferring)
    }

    @Test fun everyActiveTransferIsPromoted() {
        assertTrue(plan(transfer("a")).promote)
        assertTrue(plan(transfer("a", TaskStatus.Preparing)).promote)
        assertTrue(plan(transfer("a"), transfer("b")).promote)
        // 只在排队时没有进度可显示。
        assertFalse(planner.plan(LocalActivity(pending = 2), cardsEnabled = true).promote)
    }

    @Test fun pluginToolsKeepTheProcessAliveWithoutADownload() {
        val working = LocalActivity(localWork = 1)
        assertTrue(working.busy)
        assertTrue(working.needsCpu)
        assertFalse(working.transferring)
        assertEquals(ProgressPlan.Summary.Working, planner.plan(working, cardsEnabled = true).summary)
        assertEquals(
            ProgressPlan.Summary.Counting(active = 0, waiting = 1, downBps = 0),
            planner.plan(working.copy(pending = 1), cardsEnabled = true).summary,
        )
    }

    @Test fun exportAloneKeepsTheServiceBusy() {
        val export = ExportActivity("a.zip", copied = 1, total = 2, waiting = 0)
        val activity = LocalActivity(export = export)
        assertTrue(activity.busy)
        assertEquals(ProgressPlan.Summary.Exporting(export), planner.plan(activity, cardsEnabled = true).summary)
        // 仍有任务在排队时，先说明下载。
        assertEquals(
            ProgressPlan.Summary.Counting(active = 0, waiting = 2, downBps = 0),
            planner.plan(activity.copy(pending = 2), cardsEnabled = true).summary,
        )
    }
}
