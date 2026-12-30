package com.fluxdown.app.nav

import com.fluxdown.app.feature.selection.conflictPresentation
import com.fluxdown.core.model.FileExistsAction
import com.fluxdown.core.model.SelectionKind
import com.fluxdown.core.model.SelectionOutcome
import com.fluxdown.core.model.SelectionRequest
import com.fluxdown.core.host.HostSession
import java.lang.reflect.Proxy
import org.junit.Assert.assertNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AppNavigatorTest {
    private fun session() = Proxy.newProxyInstance(
        HostSession::class.java.classLoader, arrayOf(HostSession::class.java),
    ) { _, method, _ -> error("Navigation must not call ${method.name}") } as HostSession

    @Test
    fun diagnosticFocusIsSingleAndLaterResumesOnlyOtherUndeferredConflicts() {
        fun request(id: String) = SelectionRequest(
            id, "task-$id", SelectionKind.FileExists(id, "/dl", null, null, null, id, listOf(FileExistsAction.Rename)),
            SelectionOutcome.FileExists(FileExistsAction.Rename), 60_000,
        )
        val owner = session()
        val nav = AppNavigator()
        val a = request("a")
        val b = request("b")
        val scope = DiagnosticScope(owner, a.taskId, 7)
        nav.push(Route.Settings(SettingsPage.Diagnostics).apply { diagnosticScope = scope })
        assertTrue(nav.conflictPresentation(owner, listOf(b)).visible)
        nav.deferFileConflicts(setOf("a"))
        assertFalse(nav.conflictPresentation(owner, listOf(a)).visible)
        var valid = true
        scope.conflict = DiagnosticConflict(a.requestId) { valid }
        val focused = nav.conflictPresentation(owner, listOf(a))
        assertTrue(focused.visible)
        assertTrue(focused.current(nav, owner, listOf(b, a)))
        assertEquals(listOf(a), nav.conflictPresentation(owner, listOf(b, a)).requests)
        assertFalse(focused.current(nav, session(), listOf(a)))
        assertFalse(focused.current(nav, owner, listOf(b)))
        assertFalse(focused.current(nav, owner, listOf(a.copy(requestId = "replacement"))))
        assertEquals(listOf(b), nav.conflictPresentation(owner, listOf(b)).requests)
        valid = false
        assertFalse(focused.current(nav, owner, listOf(a)))
        scope.conflict = DiagnosticConflict(a.requestId) { true }
        assertFalse(focused.current(nav, owner, listOf(a)))
        nav.conflictPresentation(owner, listOf(a)).later(nav)
        assertNull(scope.conflict)
        assertFalse(focused.current(nav, owner, listOf(b, a)))
        val resumed = nav.conflictPresentation(owner, listOf(b, a))
        assertTrue(resumed.visible)
        assertEquals(listOf(b), resumed.requests)
        resumed.later(nav)
        assertFalse(nav.conflictPresentation(owner, listOf(b, a)).visible)
        nav.reopenFileConflicts()
        assertEquals(listOf(b, a), nav.conflictPresentation(owner, listOf(b, a)).requests)
    }

    @Test
    fun diagnosticsOnlyRestoresTaskOnItsOriginalSession() {

        val owner = session()
        val nav = AppNavigator()
        val detail = Route.TaskDetail("same-id").apply { selectedTab = "Speed" }
        nav.push(detail)
        val route = Route.Settings(SettingsPage.Diagnostics).apply {
            diagnosticScope = DiagnosticScope(owner, detail.taskId, 7)
        }
        nav.push(route)
        nav.bindDiagnostics(route, owner)
        assertEquals("same-id", route.diagnosticScope?.taskId)
        nav.pop()
        assertEquals("Speed", (nav.top as Route.TaskDetail).selectedTab)
        nav.push(route)
        nav.bindDiagnostics(route, session())
        assertNull(route.diagnosticScope)
        nav.pop()
        assertNull(nav.top)
    }

    @Test
    fun settledSwipeSelectsRoot() {
        val nav = AppNavigator()
        assertTrue(nav.selectTabFromSwipe(AppTab.Devices, nav.revision))
        assertEquals(AppTab.Devices, nav.tab)
        assertTrue(nav.stack.isEmpty())
    }

    @Test
    fun returningToSamePageDoesNotInvalidateNextGesture() {
        val nav = AppNavigator()
        val revision = nav.revision
        assertTrue(nav.selectTabFromSwipe(AppTab.Downloads, revision))
        assertEquals(revision, nav.revision)
        assertTrue(nav.selectTabFromSwipe(AppTab.Rss, revision))
    }

    @Test
    fun dockTapWinsOverOlderSwipe() {
        val nav = AppNavigator()
        val revision = nav.revision
        nav.selectTab(AppTab.Settings)
        assertFalse(nav.selectTabFromSwipe(AppTab.Rss, revision))
        assertEquals(AppTab.Settings, nav.tab)
    }

    @Test
    fun tappingSelectedTabStillCancelsOlderSwipeWithoutPoppingRoute() {
        val nav = AppNavigator()
        val revision = nav.revision
        nav.selectTab(AppTab.Downloads)
        assertFalse(nav.selectTabFromSwipe(AppTab.Rss, revision))
        nav.push(Route.TaskDetail("task"))
        nav.selectTab(AppTab.Downloads)
        assertEquals(Route.TaskDetail("task"), nav.top)
    }

    @Test
    fun fastNavigationAwayAndBackCannotBeUndoneByOldSwipe() {
        val nav = AppNavigator()
        val revision = nav.revision
        nav.selectTab(AppTab.Settings)
        nav.selectTab(AppTab.Downloads)
        assertFalse(nav.selectTabFromSwipe(AppTab.Rss, revision))
        assertEquals(AppTab.Downloads, nav.tab)
    }

    @Test
    fun pushedRouteAndEvenCompletedPushPopInvalidateSwipe() {
        val nav = AppNavigator()
        val revision = nav.revision
        nav.push(Route.TaskDetail("task"))
        assertFalse(nav.selectTabFromSwipe(AppTab.Rss, nav.revision))
        assertTrue(nav.pop())
        assertFalse(nav.selectTabFromSwipe(AppTab.Rss, revision))
        assertTrue(nav.selectTabFromSwipe(AppTab.Rss, nav.revision))
    }

    @Test
    fun sheetSearchAndSelectionBlockPagingAndInvalidateOldCompletions() {
        val blockers: List<Pair<(AppNavigator) -> Unit, (AppNavigator) -> Unit>> = listOf(
            ({ nav: AppNavigator -> nav.openSheet(SheetRoute.ViewOptions) }) to AppNavigator::closeSheet,
            AppNavigator::openSearch to AppNavigator::closeSearch,
            ({ nav: AppNavigator -> nav.enterSelection("task") }) to AppNavigator::exitSelection,
        )
        blockers.forEach { (open, close) ->
            val nav = AppNavigator()
            val revision = nav.revision
            open(nav)
            assertFalse(nav.selectTabFromSwipe(AppTab.Settings, nav.revision))
            close(nav)
            assertFalse(nav.selectTabFromSwipe(AppTab.Settings, revision))
            assertEquals(AppTab.Downloads, nav.tab)
        }
    }

    @Test
    fun detailsStillReplaceAndBackKeepsExistingPriority() {
        val nav = AppNavigator()
        nav.selectTab(AppTab.Settings)
        nav.push(Route.TaskDetail("first"))
        nav.push(Route.TaskDetail("second"))
        assertEquals(listOf(Route.TaskDetail("second")), nav.stack.toList())
        nav.enterSelection("second")
        nav.openSheet(SheetRoute.Activity)
        nav.openSearch()
        assertTrue(nav.back())
        assertFalse(nav.searchOpen)
        assertEquals(SheetRoute.Activity, nav.sheet)
        assertTrue(nav.back())
        assertTrue(nav.selecting)
        assertTrue(nav.back())
        assertEquals(Route.TaskDetail("second"), nav.top)
        assertTrue(nav.back())
        assertEquals(AppTab.Settings, nav.tab)
        assertTrue(nav.back())
        assertEquals(AppTab.Downloads, nav.tab)
        assertFalse(nav.back())
    }
}
