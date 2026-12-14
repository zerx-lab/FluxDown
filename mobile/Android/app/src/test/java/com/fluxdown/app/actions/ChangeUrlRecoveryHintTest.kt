package com.fluxdown.app.actions

import com.fluxdown.app.R
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskStatus
import org.junit.Assert.assertEquals
import org.junit.Test

class ChangeUrlRecoveryHintTest {
    @Test
    fun thunderWrappedFtpUsesRestartHintButHttpUsesProgressHint() {
        val ftp = Task(
            taskId = "wrapped-ftp",
            url = "ftp://example.com/file.bin",
            originUrl = "thunder://QUFmdHA6Ly9leGFtcGxlLmNvbS9maWxlLmJpblpa",
            fileName = "file.bin",
            saveDir = "/downloads",
            status = TaskStatus.Paused,
            downloadedBytes = 4,
            totalBytes = 10,
        )
        assertEquals(R.string.webChangeUrlRestartHint, changeUrlRecoveryHint(ftp))
        assertEquals(
            R.string.webChangeUrlProgressHint,
            changeUrlRecoveryHint(ftp.copy(url = "https://example.com/file.bin")),
        )
    }
}
