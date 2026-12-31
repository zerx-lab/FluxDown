package com.fluxdown.core.browser

import com.fluxdown.core.bridge.CallArgs
import com.fluxdown.core.capture.CaptureDeviceRules
import com.fluxdown.core.capture.CapturePlan
import com.fluxdown.core.capture.CaptureRequest
import com.fluxdown.core.capture.CaptureSource
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.get
import com.fluxdown.core.json.strOrNull
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 分开的音轨与插件给的请求头，一路带到建任务。 */
class BrowserDownloadTest {
    private val audio = "https://cdn.test/a.m4a"

    private fun download(
        url: String = "https://cdn.test/v.mp4",
        audioUrl: String? = null,
        referer: String? = null,
        headers: Map<String, String> = emptyMap(),
    ) = BrowserDownload.of(
        url, "v.mp4", ResourceKind.Video, "UA", "sid=1", "https://a.test/page",
        audioUrl = audioUrl, suppliedReferer = referer, suppliedHeaders = headers,
    )

    @Test fun audioReachesTheConfirmationAndTheTask() {
        val request = CaptureRequest("1", CaptureSource.Browser, listOf(download(audioUrl = audio), download("https://cdn.test/w.mp4")))
        val links = request.toWire()["links"] as List<*>
        assertEquals(audio, (links[0] as Map<*, *>)["audioUrl"])
        assertFalse((links[1] as Map<*, *>).keys.contains("audioUrl"))

        val state = HostState(connection = Connection.Live, config = mapOf("default_save_dir" to "/d"))
        val silent = SilentCapture.plan(download(audioUrl = audio), state, silent = true)!!
        val params = Json.parse(CapturePlan.Create(silent.request).paramsJson())
        assertEquals(audio, params["request"].strOrNull("audioUrl"))
    }

    @Test fun linksDifferingOnlyInAudioShareOneConfirmation() {
        val first = CaptureRequest("1", CaptureSource.Browser, listOf(download(audioUrl = audio)))
        val second = CaptureRequest("2", CaptureSource.Browser, listOf(download("https://cdn.test/w.mp4")))
        assertTrue(first.canMerge(second))
        assertEquals(listOf(audio, null), first.merge(second).downloads.map { it.audioUrl })
    }

    @Test fun aLinkOnlyDeviceCannotTakeAnAudioTrack() {
        val plain = ExternalDownload("https://cdn.test/v.mp4")
        assertTrue(CaptureDeviceRules.canDispatch(plain))
        assertFalse(CaptureDeviceRules.canDispatch(plain.copy(audioUrl = audio)))
    }

    @Test fun onlyListedSingleLineHeadersPass() {
        val result = download(
            headers = mapOf(
                "cookie" to "stolen=1", "Authorization" to "Bearer x", "Host" to "evil", "ORIGIN" to "https://a.test",
                "accept" to "a/b", "x-requested-with" to "x", "Accept-Language" to "zh\r\nCookie: y",
                "user-agent" to "Plugin/1", "referer" to "https://ref.test/",
            ),
        )
        assertEquals(
            mapOf("User-Agent" to "Plugin/1", "Origin" to "https://a.test", "Accept" to "a/b", "X-Requested-With" to "x"),
            result.headers,
        )
        assertEquals("sid=1", result.cookies)
        // 指定的来源页与 UA 下发到别的设备时不能丢。
        assertEquals("https://ref.test/", result.referrer)
        assertFalse(result.pageReferrerHint)
        assertFalse(result.fallbackUserAgentHint)
    }

    @Test fun anUnusableRefererFallsBackToThePage() {
        for (referer in listOf("javascript:1", "https://a.test/\nX: 1", "")) {
            val result = download(referer = referer)
            assertEquals(referer, "https://a.test/page", result.referrer)
            assertTrue(result.pageReferrerHint)
        }
        assertEquals("https://item.test/", download(referer = "https://item.test/", headers = mapOf("Referer" to "https://h.test/")).referrer)
    }

    @Test fun itemsAreReadWithTheirSuppliedContext() {
        val link = BrowserLink.of(
            CallArgs(mapOf("url" to "https://a.test/v", "fileName" to null, "size" to 3, "headers" to mapOf("Accept" to "a", "n" to 1))),
        )
        assertEquals(BrowserLink("https://a.test/v", null, 3, null, mapOf("Accept" to "a")), link)
        assertEquals(emptyMap<String, String>(), BrowserLink.of(CallArgs(mapOf("url" to "https://a.test/v"))).headers)
    }
}
