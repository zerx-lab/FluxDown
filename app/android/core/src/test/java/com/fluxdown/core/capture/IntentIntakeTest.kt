package com.fluxdown.core.capture

import java.net.URLEncoder
import org.junit.Assert.assertEquals
import org.junit.Test

/** 不同来源应用的唤起内容识别。 */
class IntentIntakeTest {
    private val view = "android.intent.action.VIEW"
    private val url = "https://cdn.test/f.zip"

    private fun links(content: IntentContent) = IntentIntake.parse(content) as IntentRequest.Links

    @Test fun browserExtrasBelongToTheOpenedLink() {
        val request = links(
            IntentContent(view, data = url, extras = mapOf("User-Agent" to "UA", "Cookie" to "sid=1", "Referer" to "https://site.test/")),
        )
        assertEquals(
            listOf(ExternalDownload(url, cookies = "sid=1", referrer = "https://site.test/", headers = mapOf("User-Agent" to "UA"))),
            request.downloads,
        )
        assertEquals(null, request.text)
    }

    @Test fun otherDownloaderConventionsAreUnderstood() {
        val download = links(
            IntentContent(
                action = null,
                data = url,
                extras = mapOf(
                    "extra_filename" to "报告.zip", "extra_cookies" to "sid=1",
                    "extra_referer" to "https://site.test/", "extra_useragent" to "UA",
                ),
                headers = mapOf("Authorization" to "Bearer x"),
            ),
        ).downloads.single()
        assertEquals("报告.zip", download.fileName)
        assertEquals("sid=1", download.cookies)
        assertEquals("https://site.test/", download.referrer)
        assertEquals(mapOf("Authorization" to "Bearer x", "User-Agent" to "UA"), download.headers)
    }

    @Test fun unreadableExtrasKeepTheLinkOnThisHost() {
        val download = links(IntentContent(view, data = url, extrasLost = true)).downloads.single()
        assertEquals(url, download.url)
        assertEquals(false, CaptureDeviceRules.canDispatch(download))
        assertEquals(true, CaptureDeviceRules.canDispatch(links(IntentContent(view, data = url)).downloads.single()))
    }

    @Test fun aLineSeparatedLinkFieldIsKeptWhole() {
        fun envelope(url: String, more: String = "") =
            links(IntentContent(view, data = "fluxdown://download?url=${URLEncoder.encode(url, "UTF-8")}$more")).downloads
        val list = envelope("https://h.test/a\r\n\n https://h.test/b \nhttps://h.test/a", "&dir=%2Fd&cookies=sid%3D1")
        assertEquals(listOf("https://h.test/a", "https://h.test/b"), list.map { it.url })
        assertEquals(listOf("/d", "/d"), list.map { it.saveDir })
        assertEquals(listOf("sid=1", "sid=1"), list.map { it.cookies })
        assertEquals(listOf(false, false), list.map { it.needsReview })
        // 一个文件名说不清属于哪条链接。
        val named = envelope("https://h.test/a\nhttps://h.test/b", "&filename=a.zip")
        assertEquals(listOf("" to true, "" to true), named.map { it.fileName to it.needsReview })
        val single = envelope("https://h.test/a\n\nhttps://h.test/a", "&filename=a.zip").single()
        assertEquals(ExternalDownload("https://h.test/a", fileName = "a.zip"), single)
        // 有一行不是完整的 HTTP(S) 链接就整段交给用户。
        for (line in listOf("h.test/b", "https://h.test/b c", "https://", "https:///b", "ftp://h.test/b", "magnet:?xt=urn:btih:abc", "ed2k://|file|a|1|A|/")) {
            for (broken in listOf("https://h.test/a\n$line", "$line\nhttps://h.test/a", "$line\n$line/2")) {
                assertEquals(broken to true, envelope(broken).single().let { it.editText to it.needsReview })
            }
        }
    }

    /** 三端共用的情形在 `text-links.json`，这里只补外壳自己的。 */
    @Test fun sharedTextIsReviewedOnlyWhenSomethingWouldBeLost() {
        fun review(text: String) = links(IntentContent(IntentIntake.ACTION_SEND, texts = listOf(text))).downloads.map { it.needsReview }
        assertEquals(listOf(true), review("$url\n  \$ CURL.exe -O https://h.test/f.zip").take(1))
        assertEquals(listOf(true), review("wget\t$url"))
        assertEquals(listOf(true), review("$url\nsmb://nas/b.zip"))
        assertEquals("残缺的 ed2k", listOf(true), review("ed2k://|file|my file.iso|1|ABC"))
        assertEquals(listOf(true), review("https://h.test/get?name=a, b.zip"))
        assertEquals(listOf(true), review("https://h.test/" + "a".repeat(ExternalIntake.MAX_URL_LEN)))
        val tooMany = (0..ExternalIntake.MAX_URLS).joinToString("\n") { "https://h.test/$it" }
        assertEquals(List(ExternalIntake.MAX_URLS) { true }, review(tooMany))

        assertEquals(listOf(false), review("magnet:?xt=urn:btih:abc 很好用"))
        assertEquals(listOf(false), review("https://h.test/1.zip，密码 123"))
        assertEquals(listOf(false), review("curling 比赛 $url"))
        assertEquals("参数的值不是另一条链接", listOf(false), review("来源 from=https $url"))
        assertEquals(listOf(false), review("https://h.test/get?id=1，说明 a=b"))

        // 链接没有扩展名，同一行里后面的文字有。
        assertEquals(listOf(true), review("https://h.test/My Holiday Video.mp4"))
        assertEquals(listOf(true), review("看 https://h.test/d/《流浪地球》4K.mkv"))
        assertEquals(listOf(true), review("https://h.test/d/《流浪地球.mkv》"))
        assertEquals(listOf(true, true), review("https://h.test/My File.zip https://h.test/f.zip"))
        assertEquals(listOf(false), review("流浪地球.mkv https://h.test/d/1"))
        assertEquals(listOf(false), review("https://h.test/1.zip 说明.txt"))
        assertEquals(listOf(false), review("https://h.test/1.zip?id=1 说明"))
        assertEquals(listOf(false), review("https://h.test/d/1\n流浪地球.mkv"))
        assertEquals(listOf(false), review("https://h.test/d/1 大小 1.2GB"))
        assertEquals(listOf(false), review("magnet:?xt=urn:btih:abc 说明.txt"))
        assertEquals(listOf(false), review("https://h.test/报告（最终版）.zip"))
        assertEquals(listOf(false), review("**https://h.test/f.zip**"))
        assertEquals(listOf(false), review("下载：“https://h.test/f.zip”。"))
        assertEquals(listOf(false), review("(https://h.test/f.zip)."))
        assertEquals(listOf(false), review("magnet:?xt=urn:btih:abc&dn=my file.zip"))
        assertEquals(listOf(false), review("Title https://h.test/f.zip \nsent from my phone"))
        assertEquals(listOf(false, false), review("https://h.test/a\nhttps://h.test/b"))
    }

    /** 界面靠原文说明哪些文字没有当作链接。 */
    @Test fun theOriginalTextReachesTheInterface() {
        fun wire(content: IntentContent) = links(content).let { CaptureRequest("1", CaptureSource.Share, it.downloads, it.text).toWire() }
        val text = "https://files.example/My Holiday Video.mp4"
        val shared = wire(IntentContent(IntentIntake.ACTION_SEND, texts = listOf(text)))
        assertEquals(text, shared["text"])
        assertEquals(listOf("https://files.example/My"), (shared["links"] as List<*>).map { (it as Map<*, *>)["url"] })
        val withCookie = IntentContent(IntentIntake.ACTION_SEND, texts = listOf(text), extras = mapOf("Cookie" to "sid=1"))
        assertEquals(text, wire(withCookie)["text"])
        // 直接打开的地址只给原文，不给截断的那一段。
        val opened = wire(IntentContent(view, data = text))
        assertEquals(text to emptyList<Any>(), opened["text"] to opened["links"])
    }

    @Test fun pageTitleIsNotAFileName() {
        fun name(title: String) =
            links(IntentContent(view, data = url, extras = mapOf("android.intent.extra.TITLE" to title))).downloads.single().fileName
        assertEquals("movie.mkv", name("movie.mkv"))
        assertEquals("", name("Downloads - Example Site"))
        assertEquals("", name("Example.com: 下载 / 首页"))
    }

    @Test fun unknownActionsWithALinkAreDownloads() {
        assertEquals(url, links(IntentContent("com.other.DOWNLOAD", texts = listOf("see $url"))).downloads.single().url)
        assertEquals(IntentRequest.Unrecognized, IntentIntake.parse(IntentContent("android.intent.action.MAIN")))
        assertEquals(IntentRequest.Unrecognized, IntentIntake.parse(IntentContent(view, data = "geo:0,0")))
    }

    @Test fun onlyAPlainLaunchOpensTheMainScreen() {
        val main = "android.intent.action.MAIN"
        assertEquals(true, IntentIntake.isLaunch(IntentContent(main)))
        assertEquals(true, IntentIntake.isLaunch(IntentContent(main, hasExtras = true)))
        assertEquals(true, IntentIntake.isLaunch(IntentContent(action = null)))
        for (content in listOf(
            IntentContent(main, data = url),
            IntentContent("com.other.DOWNLOAD"),
            IntentContent("com.other.DOWNLOAD", texts = listOf("没有链接")),
            IntentContent(view, data = "geo:0,0"),
            IntentContent(action = null, data = "geo:0,0"),
            IntentContent(action = null, texts = listOf("没有链接")),
            IntentContent(action = null, hasExtras = true),
        )) assertEquals(content.toString(), false, IntentIntake.isLaunch(content))
    }

    @Test fun alternatingHeaderNamesAndValuesAreRead() {
        assertEquals(
            HeaderExtras(mapOf("Authorization" to "Bearer x", "X-Empty" to "")),
            HeaderExtras.of(listOf("Authorization", "Bearer x", "X-Empty", "")),
        )
        assertEquals(HeaderExtras(), HeaderExtras.of(emptyList()))
        // 没有值的键不算丢失。
        assertEquals(HeaderExtras(mapOf("A" to "1")), HeaderExtras.of(listOf("Cookie", null, "A", "1", "", "")))
        val kept = HeaderExtras(mapOf("A" to "1"), lost = true)
        assertEquals("落单", kept, HeaderExtras.of(listOf("A", "1", "Cookie")))
        assertEquals("键为空", kept, HeaderExtras.of(listOf("", "sid=1", "A", "1")))
        assertEquals("键为 null", kept, HeaderExtras.of(listOf(null, "sid=1", "A", "1")))
        assertEquals("类型不对", kept, HeaderExtras.of(listOf("A", "1", "B", 2)))
        assertEquals("同名不同值", kept, HeaderExtras.of(listOf("A", "0", "A", "1")))
    }

    @Test fun linksPassedAsUrisAreRecognized() {
        val request = links(IntentContent("com.other.DOWNLOAD", streams = listOf(url, url), extras = mapOf("Cookie" to "sid=1")))
        assertEquals(listOf(ExternalDownload(url, cookies = "sid=1")), request.downloads)
        val several = links(
            IntentContent(IntentIntake.ACTION_SEND_MULTIPLE, texts = listOf("没有链接"), streams = listOf(url, "https://b.test/2"), extras = mapOf("Cookie" to "sid=1")),
        )
        assertEquals(
            listOf(ExternalDownload(url, contextUnknown = true), ExternalDownload("https://b.test/2", contextUnknown = true)),
            several.downloads,
        )
        assertEquals(IntentRequest.Unrecognized, IntentIntake.parse(IntentContent(IntentIntake.ACTION_SEND, streams = listOf("geo:0,0"))))
    }

    @Test fun extrasBelongToTheOnlyLinkInSharedText() {
        fun shared(vararg texts: String, extras: Map<String, String> = emptyMap(), headers: Map<String, String> = emptyMap(), lost: Boolean = false) =
            links(IntentContent(IntentIntake.ACTION_SEND, texts = texts.toList(), extras = extras, headers = headers, extrasLost = lost))
        val cookie = mapOf("Cookie" to "sid=1")
        val one = shared("看这个 $url", "看这个 $url", extras = cookie, headers = mapOf("Authorization" to "Bearer x"))
        assertEquals(listOf(ExternalDownload(url, cookies = "sid=1", headers = mapOf("Authorization" to "Bearer x"))), one.downloads)
        assertEquals("看这个 $url", one.text)
        assertEquals("还有没取走的链接时仍要确认", true, shared("$url sftp://h.test/b", extras = cookie).downloads.single().needsReview)
        assertEquals(true, shared(url, lost = true).downloads.single().contextUnknown)

        val other = "https://b.test/2"
        val unknown = listOf(ExternalDownload(url, contextUnknown = true), ExternalDownload(other, contextUnknown = true))
        assertEquals(unknown, shared("$url\n$other", extras = cookie).downloads)
        assertEquals(unknown, shared("$url\n$other", headers = mapOf("Authorization" to "Bearer x")).downloads)
        assertEquals("链接分在两段文字里", unknown.take(1), shared(url, other, extras = cookie).downloads)
        // 没有随附内容，或只有分享标题时，不影响发给其他设备。
        val plain = listOf(ExternalDownload(url), ExternalDownload(other))
        assertEquals(plain, shared("$url\n$other").downloads)
        assertEquals(plain, shared("$url\n$other", extras = mapOf("android.intent.extra.TITLE" to "a.zip")).downloads)
        assertEquals(plain.take(1), shared(url, extras = mapOf("android.intent.extra.TITLE" to "example.com")).downloads)
    }

    @Test fun clipboardFallsBackToACopiedLinkButNotAFile() {
        assertEquals("文字", IntentIntake.clipText("文字", url))
        assertEquals(url, IntentIntake.clipText(null, url))
        assertEquals(url, IntentIntake.clipText(" ", url))
        assertEquals(null, IntentIntake.clipText(null, "content://files/1"))
        assertEquals(null, IntentIntake.clipText("", "FILE:///sdcard/a.txt"))
        assertEquals(null, IntentIntake.clipText(null, null))
    }

    @Test fun copiedImagesAndFilesAreNotRead() {
        val expected = mapOf(
            listOf("text/plain") to true,
            listOf("text/html") to true,
            listOf("text/uri-list") to true,
            listOf("image/png", "TEXT/plain") to true,
            listOf("image/png") to false,
            listOf("image/png", "text/uri-list") to false,
            listOf("application/pdf", "text/uri-list") to false,
            emptyList<String>() to false,
        )
        assertEquals(expected, expected.mapValues { IntentIntake.clipMayHaveText(it.key) })
    }

    @Test fun aFileAddressContainingALinkIsStillAFile() {
        val file = "content://files/https://a.test/1.torrent"
        assertEquals(IntentRequest.Files(listOf(file)), IntentIntake.parse(IntentContent(view, data = file)))
    }

    @Test fun shareWithoutTextFallsBackToItsData() {
        assertEquals(url, links(IntentContent(IntentIntake.ACTION_SEND, data = url)).downloads.single().url)
        val magnet = "magnet:?xt=urn:btih:abc"
        assertEquals(magnet, links(IntentContent(IntentIntake.ACTION_SEND, data = url, texts = listOf(magnet))).downloads.single().url)
    }

    @Test fun everyRegisteredSchemeOpensADownload() {
        for (link in listOf("http://h.test/a", url, "magnet:?xt=urn:btih:abc", "ed2k://|file|a.zip|1|0123456789ABCDEF0123456789ABCDEF|/")) {
            assertEquals(link, links(IntentContent(view, data = link)).downloads.single().url)
        }
        val protocol = "fluxdown://download?url=https%3A%2F%2Fcdn.test%2Ff.zip&filename=a.zip&autoStart=1&saveDir=%2Fd"
        assertEquals(
            ExternalDownload(url, fileName = "a.zip", saveDir = "/d", autoStart = true),
            links(IntentContent(view, data = protocol)).downloads.single(),
        )
        assertEquals(IntentRequest.Unrecognized, IntentIntake.parse(IntentContent(view, data = "fluxdown://settings")))
    }

    @Test fun sharedTextKeepsEveryDistinctLinkInOrder() {
        val text = "一 https://a.test/1.zip 二 magnet:?xt=urn:btih:abc https://a.test/1.zip"
        val request = links(IntentContent(IntentIntake.ACTION_SEND, texts = listOf("没有链接", text)))
        assertEquals(listOf("https://a.test/1.zip", "magnet:?xt=urn:btih:abc"), request.downloads.map { it.url })
        assertEquals(text, request.text)
    }

    @Test fun localFilesAreHandedOverForInspection() {
        val torrent = "content://files/1"
        assertEquals(IntentRequest.Files(listOf(torrent)), IntentIntake.parse(IntentContent(view, data = torrent)))
        assertEquals(
            IntentRequest.Files(listOf(torrent, "file:///sdcard/b.torrent")),
            IntentIntake.parse(
                IntentContent(
                    IntentIntake.ACTION_SEND_MULTIPLE,
                    streams = listOf(torrent, "file:///sdcard/b.torrent", torrent, "https://not.a/file"),
                ),
            ),
        )
    }
}
