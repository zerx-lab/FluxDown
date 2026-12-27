package com.fluxdown.core.browser

import com.fluxdown.core.capture.CaptureDeviceRules
import com.fluxdown.core.capture.CapturePlanner
import com.fluxdown.core.capture.CaptureRequest
import com.fluxdown.core.capture.CaptureSource
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 地址由谁处理、哪些下载引擎取不到、文件名与来源页。 */
class BrowserLinksTest {
    @Test fun everySchemeHasOneOwner() {
        for (url in listOf("https://a.test/", "HTTP://a.test", "about:blank", "blob:https://a.test/1", "javascript:void(0)")) {
            assertEquals(url, LinkKind.Page, BrowserLinks.kindOf(url))
        }
        for (url in listOf("magnet:?xt=urn:btih:a", "ed2k://|file|a|1|b|/", "ftp://a.test/f", "fluxdown://download?url=x")) {
            assertEquals(url, LinkKind.Download, BrowserLinks.kindOf(url))
        }
        for (url in listOf("intent://x#Intent;end", "market://details?id=a", "tel:1", "weixin://dl")) {
            assertEquals(url, LinkKind.External, BrowserLinks.kindOf(url))
        }
        for (url in listOf("file:///data/a", "CONTENT://a/b", "chrome-extension://a", "chrome://version", "no scheme", ":a", "")) {
            assertEquals(url, LinkKind.Blocked, BrowserLinks.kindOf(url))
        }
    }

    @Test fun onlyWebPagesOpenInTabs() {
        assertTrue(BrowserLinks.isWebPage("https://a.test/x y"))
        assertFalse(BrowserLinks.isWebPage("javascript:alert(1)"))
        assertFalse(BrowserLinks.isWebPage("https://a.test/\n"))
        assertFalse(BrowserLinks.isWebPage("https://a.test/" + "a".repeat(ExternalIntake.MAX_URL_LEN)))
    }

    @Test fun contentTheEngineCannotFetchIsRefused() {
        assertEquals(DownloadRefusal.InMemory, BrowserLinks.refusal("blob:https://a.test/1", "GET"))
        assertEquals(DownloadRefusal.InMemory, BrowserLinks.refusal("data:text/plain,a", null))
        assertEquals(DownloadRefusal.PostOnly, BrowserLinks.refusal("https://a.test/export", "POST"))
        assertNull(BrowserLinks.refusal("https://a.test/a.zip", null))
        assertNull(BrowserLinks.refusal("https://a.test/a.zip", "get"))
    }

    @Test fun originDropsCredentialsAndPath() {
        assertEquals("https://a.test:8443", BrowserLinks.originOf("https://u:p@A.test:8443/x?y#z"))
        assertNull(BrowserLinks.originOf("about:blank"))
        assertNull(BrowserLinks.originOf("https:///x"))
    }

    @Test fun dispositionNames() {
        val cases = mapOf(
            "attachment; filename=\"a;b.zip\"" to "a;b.zip",
            "attachment; filename=plain.zip; size=3" to "plain.zip",
            "attachment; filename=\"x.zip\"; filename*=UTF-8''%E6%8A%A5%E5%91%8A.zip" to "报告.zip",
            "attachment; filename*=GBK''%B1%A8.zip" to "报.zip",
            // 损坏的扩展写法退回普通写法。
            "attachment; filename*=UTF-8''%E6%8A; filename=ok.zip" to "ok.zip",
            "attachment; filename=\"%E6%8A%A5.zip\"" to "报.zip",
            "attachment; filename=\"100%.zip\"" to "100%.zip",
            "attachment; filename=\"" + String("报.zip".toByteArray(), Charsets.ISO_8859_1) + "\"" to "报.zip",
            "attachment; filename=\"a\\\"b.zip\"" to "a\"b.zip",
            "attachment; filename=\"C:\\dir\\b.zip\"" to "b.zip",
            "attachment; filename=\"../../etc/passwd\"" to "passwd",
            "filename=bare.zip" to "bare.zip",
            "attachment; filename=\"..\"" to null,
            "attachment" to null,
            "" to null,
        )
        for ((header, name) in cases) assertEquals(header, name, ContentDisposition.fileName(header))
    }

    @Test fun pageTitlesBecomeSafeNamesWithTheLinkExtension() {
        val video = "https://a.test/v/1.mp4?sig=x"
        assertEquals("第 1 集.mp4", BrowserDownload.chosenName(" 第 1 集 ", video))
        assertEquals("v1.2 发布.mp4", BrowserDownload.chosenName("v1.2 发布", video))
        assertEquals("clip.mkv", BrowserDownload.chosenName("clip.mkv", video))
        assertEquals(".._a_b.mp4", BrowserDownload.chosenName("../a\\b", video))
        // 清单的扩展名不是成品的。
        assertEquals("电影", BrowserDownload.chosenName("电影", "https://a.test/index.m3u8"))
        assertNull(BrowserDownload.chosenName("  ", video))
        assertNull(BrowserDownload.chosenName(null, video))
        assertTrue(BrowserDownload.chosenName("长".repeat(9_000), video)!!.length <= ExternalIntake.MAX_NAME_LEN)
    }

    @Test fun filesFromThePageGetAnExtension() {
        assertEquals("报表.csv", BrowserDownload.pageFileName(listOf(null, " ", "报表"), "csv"))
        assertEquals("a.pdf", BrowserDownload.pageFileName(listOf("a.pdf", "b.txt"), "bin"))
        assertEquals("报表 2026.12.xlsx", BrowserDownload.pageFileName(listOf("报表 2026.12"), "xlsx"))
        assertEquals(".._x.txt", BrowserDownload.pageFileName(listOf("../x"), "txt"))
        assertEquals("download", BrowserDownload.pageFileName(listOf(null), null))
    }

    @Test fun aFormStaysOnTheHostThatWasAsked() {
        val form = PageReport.Form("https://a.test/export", body = "id=42", origin = "https://a.test")
        val export = BrowserDownload.of("https://a.test/export", null, null, "UA", null, null, form = form)
        assertEquals("id=42", export.form)
        assertEquals("https://a.test", export.headers["Origin"])
        // 设备只收得到链接，拿不到同一个文件。
        assertFalse(CaptureDeviceRules.canDispatch(export))
    }

    @Test fun refererFollowsTheBrowserDefault() {
        val page = "https://a.test/private?id=1#top"
        assertEquals("https://a.test/private?id=1", BrowserDownload.referer("https://a.test/f.zip", page))
        assertEquals("https://a.test/", BrowserDownload.referer("https://cdn.test/f.zip", page))
        assertNull(BrowserDownload.referer("http://cdn.test/f.zip", page))
        assertNull(BrowserDownload.referer("https://cdn.test/f.zip", "about:blank"))
    }

    private fun download(cookies: String?, authorization: String? = null, unprompted: Boolean = false) = BrowserDownload.of(
        "https://a.test/f.zip", "f.zip", ResourceKind.File, "UA", cookies, "https://a.test/", authorization, unprompted,
    )

    @Test fun siteSignInCountsAsLogin() {
        val signedIn = download(null, authorization = "Basic eDp5")
        assertEquals("Basic eDp5", signedIn.headers["Authorization"])
        assertTrue(CapturePlanner.sharesLogin(CaptureSource.Browser, listOf(signedIn), localHost = false))
        assertFalse(CapturePlanner.sharesLogin(CaptureSource.Browser, listOf(signedIn), localHost = true))
        assertFalse(CaptureDeviceRules.canDispatch(signedIn))
    }

    @Test fun loginStaysOnThisDeviceUnlessConfirmed() {
        val login = listOf(download("sid=1"))
        assertTrue(CapturePlanner.sharesLogin(CaptureSource.Browser, login, localHost = false))
        assertFalse(CapturePlanner.sharesLogin(CaptureSource.Browser, login, localHost = true))
        assertFalse(CapturePlanner.sharesLogin(CaptureSource.Browser, listOf(download(null)), localHost = false))
        // 外部唤起沿用原来的规则。
        assertFalse(CapturePlanner.sharesLogin(CaptureSource.Url, login, localHost = false))
        assertFalse(CaptureDeviceRules.canDispatch(login.single()))
        assertTrue(CaptureDeviceRules.canDispatch(download(null)))
    }

    @Test fun downloadsWithoutATouchOrWithLostLoginAreReviewed() {
        assertEquals(false, download(null, unprompted = true).autoStart)
        val oversized = download("a".repeat(ExternalIntake.MAX_COOKIES_LEN + 1))
        assertEquals("", oversized.cookies)
        assertTrue(oversized.needsReview)
    }

    @Test fun onlyRealContentSizesAreShown() {
        fun sizeOf(kind: ResourceKind?, size: Long?) =
            BrowserDownload.of("https://a.test/f", null, kind, "UA", null, null, size = size).size
        assertEquals(7L, sizeOf(ResourceKind.File, 7))
        assertEquals(7L, sizeOf(null, 7))
        for (unknown in listOf(0L, -1L, null)) assertNull(sizeOf(ResourceKind.Video, unknown))
        assertNull(sizeOf(ResourceKind.Hls, 7))
        assertNull(sizeOf(ResourceKind.Dash, 7))
    }

    @Test fun requestsCarryWhatTheSheetShows() {
        val wire = CaptureRequest("1", CaptureSource.Browser, listOf(download("sid=1"))).toWire()
        assertEquals("browser", wire["source"])
        assertEquals("UA", wire["userAgent"])
        assertEquals("https://a.test/", wire["referer"])
        assertEquals("sid=1", wire["cookies"])
        val refused = BrowserDownload.refused("2", "https://a.test/page", DownloadRefusal.PostOnly, "why")
        assertEquals(emptyList<Any>(), refused["links"])
        assertEquals("https://a.test/page", refused["referer"])
        assertEquals(
            jsonObject("code" to "unsupported", "message" to "the engine cannot fetch this content: PostOnly", "text" to "why"),
            refused["failure"],
        )
    }
}
