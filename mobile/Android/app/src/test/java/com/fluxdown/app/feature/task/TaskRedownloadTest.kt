package com.fluxdown.app.feature.task

import com.fluxdown.app.actions.canRedownload
import com.fluxdown.app.actions.redownloadRequest
import com.fluxdown.app.ui.TaskVisualState
import com.fluxdown.core.host.CreateTaskRequest
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.core.store.HostState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TaskRedownloadTest {
    private fun completed(url: String, originUrl: String = "") = Task(
        taskId = "test",
        url = url,
        originUrl = originUrl,
        fileName = "a.bin",
        saveDir = "/downloads",
        status = TaskStatus.Completed,
        downloadedBytes = 1,
        totalBytes = 1,
        queueId = "saved-queue",
    )

    private fun detail(task: Task): DetailModel = checkNotNull(
        buildDetailModel(HostState(tasks = listOf(task)), task.taskId, CategoryIndexCache()),
    )

    @Test fun recreationUsesCurrentSourceInsteadOfOriginalWrapper() {
        val failed = completed("https://mirror.example/a.bin", "thunder://obsolete").copy(status = TaskStatus.Failed)
        assertTrue(failed.canRedownload)
        assertEquals(
            CreateTaskRequest(url = "https://mirror.example/a.bin", fileName = "a.bin", saveDir = "/downloads", queueId = "saved-queue"),
            failed.redownloadRequest(),
        )
    }

    @Test fun browserOnlyTasksHaveNoRedownloadInMissingDetailOrAvailableMenu() {
        for (url in listOf("  BLoB:https://example.com/opaque", "data:application/octet-stream;base64,AA==")) {
            val available = completed(url, "https://example.com/page")
            assertFalse(available.canRedownload)
            val missing = detail(available.copy(fileMissing = true))
            assertEquals(TaskVisualState.Missing, missing.visual)
            assertFalse(missing.showsMissingFileRedownload)
        }
    }

    @Test fun missingDetailPreservesReplayableProtocols() {
        assertTrue(detail(completed("https://example.com/a.bin").copy(fileMissing = true)).showsMissingFileRedownload)
        assertTrue(detail(completed("magnet:?xt=urn:btih:abc").copy(fileMissing = true)).showsMissingFileRedownload)
        assertFalse(detail(completed("torrent-file://local").copy(fileMissing = true)).showsMissingFileRedownload)
    }
}
