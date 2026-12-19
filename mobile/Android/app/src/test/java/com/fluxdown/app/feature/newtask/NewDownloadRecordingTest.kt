package com.fluxdown.app.feature.newtask

import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class NewDownloadRecordingTest {
    private val stream = "https://example.com/live.flv#recordFlv=true"

    private fun draft(prefill: String = "", target: String? = null) = NewDownloadState(
        prefill = prefill, defaultSaveDir = "/dl", offeredSaveDir = "/dl", defaultQueueId = "",
        defaultSegments = 8, initialTargetId = target,
    )

    private fun NewDownloadState.plan() = submission(true, "later", "", saveDir)

    @Test fun olderHostRejectionsAreDistinctFromNetworkAndOtherRpcFailures() {
        assertTrue(HostException(HostErrorCode.Unsupported, message = "agent RPC failed").recordingUnsupported())
        assertTrue(HostException(HostErrorCode.Internal, message = "RPC error (-32601)").recordingUnsupported())
        assertTrue(HostException(HostErrorCode.Internal, reason = "-32601").recordingUnsupported())
        assertTrue(HostException(HostErrorCode.Internal, message = "Method not found: daemon.task.recordFlv").recordingUnsupported())
        assertFalse(HostException(HostErrorCode.Internal, message = "agent RPC failed").recordingUnsupported())
        assertFalse(HostException(HostErrorCode.Unavailable, message = "timeout").recordingUnsupported())
        assertFalse(HostException(HostErrorCode.InvalidArgument, message = "invalid port -326011").recordingUnsupported())
    }

    @Test fun recordingIsOptInOnlyBeforeEnteringAUrlOnTheCurrentHost() {
        val manual = draft().apply { urlText = stream }
        val capture = draft().apply { addExternal(ExternalDownload(stream, cookies = "private")) }
        for (form in listOf(manual, capture, draft(stream))) {
            form.chooseRecording(true)
            val ordinary = form.plan() as NewDownloadSubmission.Import
            assertEquals(stream, ordinary.requests.single().url)
        }
        for (form in listOf(capture, draft(stream), draft(target = "cloud:other"))) {
            form.urlText = ""
            form.chooseRecording(true)
            assertFalse(form.recordFlv)
        }
        manual.urlText = ""
        manual.chooseRecording(true)
        manual.urlText = stream
        manual.chooseRecording(false)
        assertTrue(manual.plan() is NewDownloadSubmission.RecordFlv)
        manual.urlText = ""
        manual.chooseRecording(false)
        manual.urlText = stream
        assertTrue(manual.plan() is NewDownloadSubmission.Import)
    }

    @Test fun noBatchDeduplicationOptionParsingOrRangeExpansionForRecordings() {
        val form = draft().apply { chooseRecording(true) }
        for (input in listOf(
            "", "ftp://example.com/live", "rtmp://example.com/live", "https:///missing-host",
            "http://example.com:99999/live", "magnet:?xt=urn:btih:x", "aria2c $stream",
            "$stream\n$stream", "$stream https://other.test/", "$stream\n  out=name.flv",
            "$stream\n  checksum=sha-256:abc", "https://example.com/[001-002].flv",
        )) {
            form.urlText = input
            assertNull(input, form.plan())
            assertTrue(form.entries.isEmpty())
        }
        form.urlText = stream
        form.advanced.checksumHex = "ab".repeat(32)
        assertNull(form.plan())
    }

    @Test fun recordingPreservesTheDirectUrlAndSingleRequestOptionsOnly() {
        val form = draft().apply {
            chooseRecording(true)
            addExternal(ExternalDownload(stream, cookies = "other", hlsHint = true))
            assertEquals(0, addImported(listOf(UrlEntry(stream))))
            chooseTarget("link:other")
            setSaveDirManually("D:\\下载  目录\\录制")
            rename = "节目  01.flv"
            advanced.proxyChoice = ProxyChoice.Direct
            advanced.referrer = "https://example.com/watch"
        }
        assertNull(form.targetId)
        assertFalse(form.remoteContextSupported())
        assertTrue(form.urlText.isEmpty())
        for (url in listOf("http://[::1]:8080/live", "https://例子.测试/节目?sig=%2F%3D", "https://a.test/play?k=" + "a".repeat(4096))) {
            form.urlText = " $url "
            assertTrue(form.dispatchItems().isEmpty())
            val request = (form.plan() as NewDownloadSubmission.RecordFlv).request
            assertEquals(url, request.url)
            assertEquals("节目  01.flv", request.fileName)
            assertEquals("D:\\下载  目录\\录制", request.saveDir)
            assertNull(request.offeredSaveDir)
            assertEquals("https://example.com/watch", request.referrer)
            assertEquals("direct://", request.proxyUrl)
            assertEquals("later", request.queueId)
            assertTrue(request.startPaused)
            assertEquals(0, request.segments)
            assertTrue(request.cookies.isEmpty())
            assertFalse(request.hlsHint)
        }
    }
}
