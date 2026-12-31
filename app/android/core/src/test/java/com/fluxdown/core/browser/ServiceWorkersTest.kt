package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 认出 Service Worker 拼出来的下载；拿不准时照常交给引擎，绝不让网页去探。 */
class ServiceWorkersTest {
    private val url = "https://a.test/app/file.zip"
    private val workers = ServiceWorkers().apply { register("https://a.test/app/") }

    private fun ServiceWorkers.download(
        address: String = url, watching: Boolean = true, navigating: Boolean = false, posted: Boolean = false,
        downloadLink: Boolean = false,
    ) = synthesized(address, watching, navigating, posted, downloadLink)

    @Test fun onlyAnInScopeDownloadThatNeverReachedTheNetwork() {
        assertTrue(workers.download("$url#a"))
        assertFalse("看不到 Worker 的请求", workers.download(watching = false))
        assertFalse("跳转重定向到的地址", workers.download(navigating = true))
        assertFalse("表单结果", workers.download(posted = true))
        assertFalse("带 download 的链接", workers.download(downloadLink = true))
        assertFalse(workers.download("https://a.test/other/file.zip"))
        assertFalse(workers.download("https://a.test.evil/app/file.zip"))
        assertFalse(workers.download("blob:https://a.test/app/1"))
    }

    @Test fun aRequestSettlesExactlyOneDownload() {
        // 网页直接请求或 Worker 透传：回调里记下的就是这一次。
        workers.requested("$url#x", "GET")
        assertFalse(workers.download())
        // 同一地址后来由 Worker 拼出来。
        assertTrue(workers.download())
        workers.requested(url, "get")
        assertFalse(workers.download())
    }

    @Test fun aDownloadJudgedOtherwiseStillUsesUpItsRequest() {
        workers.requested(url, "GET")
        assertFalse(workers.download(navigating = true))
        assertTrue(workers.download())
    }

    @Test fun recordsMadeBeforeTheScopeWasReportedCount() {
        val late = ServiceWorkers()
        late.requested(url, "GET")
        late.register("https://a.test/app/")
        assertFalse(late.download())
    }

    @Test fun onlyGetRequestsProveTheServerHasIt() {
        workers.requested(url, "POST")
        workers.requested(url, "HEAD")
        assertTrue(workers.download())
    }

    @Test fun theShellsOwnFetchLeavesNoRecord() {
        assertTrue(workers.download())
        workers.requested(url, "GET")
        workers.forget("$url#a")
        assertTrue(workers.download())
    }

    @Test fun bothListsAreBounded() {
        val small = ServiceWorkers(maxScopes = 2, maxRequests = 2)
        listOf("/1/", "/2/", "/1/", "/3/").forEach { small.register("https://a.test$it") }
        assertFalse("最久没上报的作用域让位", small.download("https://a.test/2/x"))
        listOf("x", "y", "x", "z").forEach { small.requested("https://a.test/1/$it", "GET") }
        assertFalse(small.download("https://a.test/1/x"))
        assertTrue(small.download("https://a.test/1/y"))
        small.clear()
        assertFalse(small.download("https://a.test/1/w"))
    }

    @Test fun workerRequestsAreAttributedByTheirSource() {
        val video = "https://cdn.test/v.mp4"
        assertEquals("https://a.test", ServiceWorkers.sourceOf(video, "https://a.test/sw.js", "https://b.test"))
        assertEquals("https://b.test", ServiceWorkers.sourceOf(video, null, "https://b.test"))
        assertEquals("https://cdn.test", ServiceWorkers.sourceOf(video, null, "null"))
    }
}
