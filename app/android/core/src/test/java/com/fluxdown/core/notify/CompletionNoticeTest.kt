package com.fluxdown.core.notify

import com.fluxdown.core.notify.CompletionNotice.Action
import com.fluxdown.core.notify.CompletionNotice.Landing
import com.fluxdown.core.notify.CompletionNotice.Tap
import com.fluxdown.core.export.ExportSource
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

/** 「下载完成」通知点开做什么、带哪些按钮。 */
class CompletionNoticeTest {
    @get:Rule val folder = TemporaryFolder()

    private val taskOnly = CompletionNotice(Tap.ShowTask, emptyList())

    private fun outlivesRecord(file: File, volume: File? = null) =
        CompletionNotice.outlivesRecord(file.path) { ExportSource.isDeleted(File(it), volume) }

    private fun plan(
        product: LocalProduct,
        isLocal: Boolean = true,
        movesAway: Boolean = false,
        buttons: Boolean = true,
    ) = CompletionNotice.plan(isLocal, movesAway, buttons) { product }

    @Test fun aLocalFileOpensDirectlyAndOffersTheTaskInstead() {
        assertEquals(CompletionNotice(Tap.OpenFile, listOf(Action.ShowTask, Action.Share)), plan(LocalProduct.Openable))
    }

    @Test fun aFileNoAppRecognizesShowsTheTaskAndKeepsItsButtons() {
        assertEquals(CompletionNotice(Tap.ShowTask, listOf(Action.OpenFile, Action.Share)), plan(LocalProduct.Unrecognized))
    }

    @Test fun foldersAndMissingFilesOnlyShowTheTask() {
        assertEquals(taskOnly, plan(LocalProduct.Folder))
        assertEquals(taskOnly, plan(LocalProduct.Unavailable))
        assertEquals(taskOnly, plan(LocalProduct.Unshareable))
    }

    @Test fun remoteTasksAndFilesAboutToMoveAreNotLookedUp() {
        val unexpected = { throw AssertionError("must not touch the storage") }
        assertEquals(taskOnly, CompletionNotice.plan(isLocal = false, movesAway = false, buttons = true, product = unexpected))
        assertEquals(taskOnly, CompletionNotice.plan(isLocal = true, movesAway = true, buttons = true, product = unexpected))
    }

    @Test fun turningButtonsOffKeepsTheDirectOpen() {
        assertEquals(CompletionNotice(Tap.OpenFile, emptyList()), plan(LocalProduct.Openable, buttons = false))
        assertEquals(taskOnly, plan(LocalProduct.Unrecognized, buttons = false))
    }

    @Test fun cleaningTheRecordKeepsTheNotice() {
        assertTrue(outlivesRecord(folder.newFile("a.iso")))
    }

    @Test fun deletingTheFilesWithTheTaskWithdrawsTheNotice() {
        val file = folder.newFile("a.iso")
        assertTrue(file.delete())
        assertFalse(outlivesRecord(file))
    }

    @Test fun anEjectedCardKeepsTheNotice() {
        val card = File(folder.root, "ejected")
        assertTrue(outlivesRecord(File(card, "a.iso"), volume = card))
    }

    @Test fun resultsThatCannotBeCheckedKeepTheNotice() {
        assertTrue(CompletionNotice.outlivesRecord(source = null) { throw AssertionError("must not touch the storage") })
    }

    @Test fun tappingChecksTheFileAgain() {
        assertEquals(Landing.File, CompletionNotice.landing(LocalProduct.Openable))
        // 通知发出后文件被删、存储被拔出，或能打开它的应用被卸载：进任务详情并说明原因。
        assertEquals(Landing.TaskWithReason, CompletionNotice.landing(LocalProduct.Unavailable))
        assertEquals(Landing.TaskWithReason, CompletionNotice.landing(LocalProduct.Unrecognized))
        assertEquals(Landing.TaskWithReason, CompletionNotice.landing(LocalProduct.Unshareable))
        assertEquals(Landing.Task, CompletionNotice.landing(LocalProduct.Folder))
    }
}
