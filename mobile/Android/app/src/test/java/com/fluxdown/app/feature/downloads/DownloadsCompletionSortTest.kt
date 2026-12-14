package com.fluxdown.app.feature.downloads

import com.fluxdown.app.data.GroupBy
import com.fluxdown.app.data.SortKey
import com.fluxdown.app.data.ViewPrefs
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskGroup
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.core.store.HostState
import com.fluxdown.core.store.LiveSpeed
import org.junit.Assert.assertEquals
import org.junit.Test

class DownloadsCompletionSortTest {
    private fun task(id: String, status: TaskStatus, completedAt: Long, createdAt: Long = 0, groupId: String = "") = Task(
        taskId = id, url = "https://example.com/$id.pdf", originUrl = "", fileName = "$id.pdf", saveDir = "/d",
        status = status, downloadedBytes = 0, totalBytes = 1, createdAt = createdAt,
        completedAt = completedAt, groupId = groupId,
    )

    @Test
    fun completionSortReordersTheSameTaskAndKeepsUndatedRowsLast() {
        val restarted = task("restarted", TaskStatus.Downloading, 99, 40)
        val history = listOf(
            task("undated", TaskStatus.Completed, 0, 30), task("older", TaskStatus.Completed, 10, 20),
            task("tie-b", TaskStatus.Completed, 30, 10), task("tie-a", TaskStatus.Completed, 30, 10),
        )
        val cache = DeriveCache()
        fun order(first: Task, ascending: Boolean = false): List<String> {
            val input = DeriveInput(
                HostState(tasks = listOf(first) + history), ViewPrefs(sortKey = SortKey.CompletedAt, ascending = ascending),
                DownloadsFilter(), emptySet(),
            )
            return derive(input, cache, nowMs = 1000, interactionMs = 0).list.visibleIds
        }
        assertEquals(listOf("tie-a", "tie-b", "older", "restarted", "undated"), order(restarted))
        assertEquals(listOf("older", "tie-a", "tie-b", "restarted", "undated"), order(restarted, ascending = true))
        assertEquals(listOf("restarted", "tie-a", "tie-b", "older", "undated"), order(restarted.copy(status = TaskStatus.Completed, completedAt = 50)))
        assertEquals(listOf("tie-a", "tie-b", "older", "restarted", "undated"), order(restarted.copy(completedAt = 0)))
    }

    @Test
    fun completionSortKeepsTheActiveTransferSummaryAndRowOrder() {
        val state = HostState(
            tasks = listOf(
                task("older", TaskStatus.Downloading, 99, 10),
                task("newer", TaskStatus.Preparing, 0, 20),
                task("finished", TaskStatus.Completed, 50, 30),
            ),
            speeds = mapOf("older" to LiveSpeed(400, 50), "newer" to LiveSpeed(200, 0), "finished" to LiveSpeed(900, 0)),
        )
        val input = DeriveInput(
            state, ViewPrefs(sortKey = SortKey.CompletedAt), DownloadsFilter(folder = StatusFolder.Active), emptySet(),
        )
        val list = derive(input, DeriveCache(), nowMs = 1000, interactionMs = 0).list
        assertEquals(FlowHeaderEntry(count = 2, downSpeed = 600), list.entries.first())
        assertEquals(listOf("newer", "older"), list.visibleIds)
    }

    @Test
    fun completionSortUsesTheNewestMatchingMemberOfEachGroup() {
        val state = HostState(
            tasks = listOf(
                task("match-old", TaskStatus.Completed, 10, groupId = "g1"),
                task("hidden-new", TaskStatus.Completed, 30, groupId = "g1"),
                task("match-mid", TaskStatus.Completed, 20, groupId = "g2"),
                task("match-unknown", TaskStatus.Downloading, 99, groupId = "g3"),
            ),
            groups = listOf("g1", "g2", "g3").map { TaskGroup(it, it, "", "/d", 0) },
        )
        val cache = DeriveCache()
        fun order(ascending: Boolean = false, query: String = ""): List<String> {
            val input = DeriveInput(
                state, ViewPrefs(groupBy = GroupBy.Group, sortKey = SortKey.CompletedAt, ascending = ascending),
                DownloadsFilter(query = query), emptySet(),
            )
            return derive(input, cache, nowMs = 1000, interactionMs = 0).list.entries
                .filterIsInstance<GroupHeaderEntry>().map { it.groupKey }
        }
        assertEquals(listOf("group:g1", "group:g2", "group:g3"), order())
        assertEquals(listOf("group:g2", "group:g1", "group:g3"), order(ascending = true))
        assertEquals(listOf("group:g2", "group:g1", "group:g3"), order(query = "match"))
    }
}
