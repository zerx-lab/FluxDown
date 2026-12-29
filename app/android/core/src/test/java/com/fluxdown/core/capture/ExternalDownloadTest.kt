package com.fluxdown.core.capture

import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.boolOrNull
import com.fluxdown.core.json.get
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.json.stringOrNull
import com.fluxdown.core.store.AgentPreferences
import com.fluxdown.core.store.HostState
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 外部唤起载荷解析与免打扰建任务计划。 */
class ExternalDownloadTest {
    @Test fun onlyExplicitMediaOnTheOriginalHttpUrlReachesSilentCreation() {
        val url = "https://cdn.example/play?sign=a%2Fb+c"
        val media = ExternalIntake.fromView(
            url,
            fileName = "clip.mp4",
            userAgent = "Browser",
            referer = "https://cdn.example/watch",
            headersJson = """{"User-Agent":"Browser"}""",
            routingHintsJson = """{"pageReferrer":true,"fallbackUserAgent":true}""",
            hlsHint = "1",
        ).single()
        val plan = SilentCapture.plan(media, state(mapOf(SilentCapture.SILENT_PREF to true)))!!
        assertEquals(url, plan.request.url)
        assertEquals("clip.mp4", plan.request.fileName)
        assertEquals("https://cdn.example/watch", plan.request.referrer)
        assertEquals(mapOf("User-Agent" to "Browser"), plan.request.headers)
        assertTrue(media.pageReferrerHint)
        assertTrue(media.fallbackUserAgentHint)
        assertTrue(plan.request.hlsHint)
        assertTrue(plan.request.nameIsHint)
        assertFalse(ExternalIntake.fromView(url, fileName = "stations.m3u").single().hlsHint)
        assertFalse(ExternalIntake.fromView(url, hlsHint = "0").single().hlsHint)
        assertFalse(ExternalIntake.fromView("magnet:?xt=urn:btih:abc", hlsHint = "1").single().hlsHint)
        assertFalse(ExternalIntake.fromView("text $url", hlsHint = "1").single().hlsHint)
        assertFalse(ExternalIntake.fromView(url + "x".repeat(ExternalIntake.MAX_URL_LEN), hlsHint = "1").single().hlsHint)
    }

    // ── 浏览器「外部下载器」VIEW ──

    @Test fun viewCarriesBrowserExtrasAsRequestContext() {
        val d = ExternalIntake.fromView(
            "  https://cdn.test/f.zip?t=1  ",
            userAgent = " Mozilla/5.0 X ",
            cookie = "sid=1; a=2",
            referer = " https://site.test/page ",
        ).single()
        assertEquals("https://cdn.test/f.zip?t=1", d.url)
        assertEquals(mapOf("User-Agent" to "Mozilla/5.0 X"), d.headers)
        assertEquals("sid=1; a=2", d.cookies)
        assertEquals("https://site.test/page", d.referrer)
        assertEquals("", d.fileName)
    }

    @Test fun viewWithoutExtrasAndNonDownloadableDataAreHandled() {
        assertEquals(ExternalDownload("magnet:?xt=urn:btih:abc"), ExternalIntake.fromView("magnet:?xt=urn:btih:abc").single())
        assertEquals("ed2k://|file|a.iso|1|ABC|/", ExternalIntake.fromView("ed2k://|file|a.iso|1|ABC|/").single().url)
        assertEquals(emptyList<ExternalDownload>(), ExternalIntake.fromView("content://media/1"))
        assertEquals(emptyList<ExternalDownload>(), ExternalIntake.fromView("   "))
        assertEquals(emptyList<ExternalDownload>(), ExternalIntake.fromView(null))
    }

    @Test fun extensionIntentExtrasCarryFileNameAndHeaders() {
        val d = ExternalIntake.fromView(
            "https://cdn.test/a.zip",
            userAgent = "UA/extra",
            fileName = "  报告 v2;final.zip ",
            headersJson = """{"user-agent":"UA/json","Authorization":"Bearer x"}""",
        ).single()
        assertEquals("报告 v2;final.zip", d.fileName)
        // 请求头里已有 User-Agent（不区分大小写）时不再用 extra 覆盖或重复。
        assertEquals(mapOf("user-agent" to "UA/json", "Authorization" to "Bearer x"), d.headers)

        val noUaInJson = ExternalIntake.fromView("magnet:?xt=urn:btih:abc", userAgent = "UA/1", headersJson = """{"X-T":"1"}""").single()
        assertEquals(mapOf("X-T" to "1", "User-Agent" to "UA/1"), noUaInJson.headers)
        // 损坏的请求头 JSON 整体丢弃，不影响其余字段。
        assertEquals(mapOf("User-Agent" to "UA/1"), ExternalIntake.fromView("https://h.test/x", userAgent = "UA/1", headersJson = "{oops").single().headers)
    }

    @Test fun extensionIntentDirectoryOverridesCaptureRulesAndKeepsLocalContext() {
        val dir = "/storage/emulated/0/下载  📁"
        val parsed = ExternalIntake.fromView(
            "https://cdn.test/file.zip",
            fileName = "sub/file.zip",
            saveDir = dir,
            cookie = "sid=1",
            referer = "https://origin.test/page",
            headersJson = """{"Authorization":"Bearer secret"}""",
        ).single()
        assertEquals(dir, parsed.saveDir)
        assertEquals("file.zip", parsed.fileName)
        assertEquals("sid=1", parsed.cookies)
        assertEquals("https://origin.test/page", parsed.referrer)
        assertEquals("Bearer secret", parsed.headers["Authorization"])
        val otherwisePortable = parsed.copy(cookies = "", referrer = "", headers = emptyMap())
        assertNull(CaptureDeviceRules.targetId("zip=link:other", otherwisePortable))
        assertFalse(CaptureDeviceRules.canDispatch(otherwisePortable))
        assertNull(SilentCapture.plan(parsed, state(mapOf(SilentCapture.SILENT_PREF to true))))
    }

    // ── fluxdown://download 协议 ──

    @Test fun protocolDecodesQueryParameters() {
        val headers = """{"User-Agent":"UA/1","X-Token":"t"}"""
        val data = "FluxDown://Download?url=" + enc("https://x.test/a b.zip") +
            "&filename=" + enc(" 名字.zip ") + "&cookies=" + enc("k=v; q=+") +
            "&referrer=" + enc(" https://x.test/ ") + "&headers=" + enc(headers) + "&url=https://ignored.test/"
        val d = ExternalIntake.fromView(data).single()
        // 链接从参数里提取首个 URL，遇空白截断。
        assertEquals("https://x.test/a", d.url)
        assertEquals("名字.zip", d.fileName)
        assertEquals("k=v; q=+", d.cookies)
        assertEquals("https://x.test/", d.referrer)
        assertEquals(mapOf("User-Agent" to "UA/1", "X-Token" to "t"), d.headers)
        // 查询串语义：`+` = 空格；非法百分号序列原样保留。
        assertEquals("a b%zz", ExternalIntake.fromView("fluxdown://download?url=https://x.test/&filename=a+b%zz").single().fileName)
    }

    @Test fun protocolRequiresDownloadHostAndUrl() {
        assertEquals(emptyList<ExternalDownload>(), ExternalIntake.fromView("fluxdown://open?url=https://x.test/a.zip"))
        assertEquals(emptyList<ExternalDownload>(), ExternalIntake.fromView("fluxdown://download?filename=a.zip"))
        assertEquals(emptyList<ExternalDownload>(), ExternalIntake.fromView("fluxdown://download?url=%20%20"))
        // 认不出链接时把原文交给用户修改。
        val unknown = ExternalIntake.fromView("fluxdown://download?url=h.test%3A8080%2Fa").single()
        assertEquals("h.test:8080/a", unknown.editText)
        assertTrue(unknown.needsReview)
    }

    @Test fun protocolDirectoryAndAutoStartRespectUserPreference() {
        val link = "fluxdown://download?url=https%3A%2F%2Fx.test%2Fa.zip"
        val dir = "/storage/emulated/0/下载  📁"
        val explicit = ExternalIntake.fromView("$link&dir=/ignored&saveDir=${enc(dir)}&autoStart=1&filename=sub%2Ffile.zip").single()
        val prefs = mapOf(
            SilentCapture.SILENT_PREF to true,
            "download.remember_last_save_dir" to true,
            "download.last_save_dir" to "/last",
        )
        assertEquals(dir, explicit.saveDir)
        assertEquals("/alias", ExternalIntake.fromView("$link&dir=/alias").single().saveDir)
        assertNull(SilentCapture.plan(explicit, state(emptyMap())))
        val planned = SilentCapture.plan(explicit, state(prefs))!!.request
        assertEquals(dir, planned.saveDir)
        assertEquals("file.zip", planned.fileName)
        assertTrue(planned.nameIsHint)
        assertFalse(planned.startPaused)
        assertNull(planned.offeredSaveDir)
        val noDir = SilentCapture.plan(ExternalIntake.fromView("$link&autoStart=1").single(), state(prefs))!!.request
        assertEquals("/dl", noDir.saveDir)
        assertNull(noDir.offeredSaveDir)
        assertNull(SilentCapture.plan(ExternalIntake.fromView("$link&autoStart=0").single(), state(prefs)))
        assertNull(SilentCapture.plan(ExternalIntake.fromView("$link&saveDir=${enc(dir)}").single(), state(prefs)))
    }

    @Test fun protocolIgnoresEmptyDirectoryAndConfirmsUnknownAutoStartValues() {
        val link = "fluxdown://download?url=https%3A%2F%2Fx.test%2Fa.zip"
        val prefs = mapOf(SilentCapture.SILENT_PREF to true)
        val invalidStart = ExternalIntake.fromView("$link&autoStart=2&dir=/dl").single()
        assertEquals(false, invalidStart.autoStart)
        assertNull(SilentCapture.plan(invalidStart, state(prefs)))

        val emptyDir = ExternalIntake.fromView("$link&saveDir=").single()
        assertNull(emptyDir.saveDir)
        assertEquals("/dl", SilentCapture.plan(emptyDir, state(prefs))!!.request.offeredSaveDir)
    }

    // ── 分享文本 ──

    @Test fun sharedTextMayDescribeItsLinks() {
        assertEquals(listOf("https://x.test/f.zip"), ExternalIntake.extractUrls("看看这个\u3000https://x.test/f.zip 很好用"))
        assertEquals(listOf("magnet:?xt=urn:btih:abc", "https://x.test"), ExternalIntake.extractUrls("magnet:?xt=urn:btih:abc https://x.test"))
        assertEquals(listOf("FTP://x.test/a"), ExternalIntake.extractUrls("FTP://x.test/a"))
        assertEquals(emptyList<String>(), ExternalIntake.extractUrls("no links here"))
        assertEquals(emptyList<String>(), ExternalIntake.extractUrls(null))
    }

    @Test fun sharedFileNamesWithSpacesStayInTheLink() {
        val magnet = "magnet:?xt=urn:btih:abc&dn=My File.mkv&tr=http://t.test/announce"
        val ed2k = "ed2k://|file|My File.iso|1|ABC|/"
        assertEquals(listOf(magnet, ed2k), ExternalIntake.extractUrls("$magnet\n $ed2k "))
        assertEquals(
            listOf("magnet:?dn=My File（1）.mkv", "https://x.test/a"),
            ExternalIntake.extractUrls("magnet:?dn=My File（1）.mkv  https://x.test/a"),
        )
        // 说明文字不能混进散列值。
        assertEquals(listOf("magnet:?xt=urn:btih:abc"), ExternalIntake.extractUrls("magnet:?xt=urn:btih:abc 很好用"))
        assertEquals(listOf("magnet:?dn=a", "https://x.test"), ExternalIntake.extractUrls("magnet:?dn=a https://x.test"))
    }

    /** 界面、Android、iOS 共用的用例：`app/src/features/newtask/__tests__/text-links.json`。 */
    @Test fun linksInTextFollowTheSharedCases() {
        val path = "app/src/features/newtask/__tests__/text-links.json"
        val file = generateSequence(File("").absoluteFile) { it.parentFile }.map { File(it, path) }.first(File::isFile)
        val cases = (Json.parse(file.readText()) as JsonValue.Arr).items
        assertTrue(cases.isNotEmpty())
        for (case in cases) {
            val text = case["text"].stringOrNull!!
            val links = (case["links"] as JsonValue.Arr).items.map { it.stringOrNull }
            val name = "${case["name"].stringOrNull}: $text"
            val read = ExternalIntake.readText(text)
            // `formOnly`：输入框取链接另有规则，要不要确认仍然一致。
            if (case["formOnly"].boolOrNull != true) assertEquals(name, links, read.urls)
            if (links.isNotEmpty()) assertEquals("确认 $name", case["confirm"].boolOrNull == true, read.incomplete)
        }
    }

    /** 用时不能随链接条数或网址长度按平方增长。 */
    @Test fun thousandsOfLinksInOneLineAreFast() {
        val many = (1..5_000).joinToString(",") { "https://a.example/$it.zip" }
        // 去重之后只有两条，5000 条都要看过。
        val repeated = (1..5_000).joinToString(";") { "https://a.example/${it % 2}.zip" }
        val nested = "sftp://x/" + "https://a.example/,".repeat(5_000)
        val commas = "https://a.example/" + ",".repeat(50_000) + "1.zip"
        val spaced = "https://a.example/1.zip?id=1 说明 ".repeat(5_000)
        val dots = "https://a.example/1.zip?id=1 " + ".a".repeat(50_000) + "!".repeat(50_000) + "x"
        // CI 上同时在编译 Rust 核心，单次用时会被抢占拉长；取几次里最快的。
        val millis = (1..5).minOf {
            val started = System.nanoTime()
            assertEquals((1..ExternalIntake.MAX_URLS).map { "https://a.example/$it.zip" }, ExternalIntake.extractUrls(many))
            assertEquals(listOf("https://a.example/1.zip", "https://a.example/0.zip"), ExternalIntake.extractUrls(repeated))
            assertEquals(emptyList<String>(), ExternalIntake.extractUrls(nested))
            assertEquals(1, ExternalIntake.extractUrls(commas).size)
            assertEquals(1, ExternalIntake.extractUrls(spaced).size)
            assertEquals(1, ExternalIntake.extractUrls(dots).size)
            (System.nanoTime() - started) / 1_000_000
        }
        assertTrue("$millis ms", millis < 1_000)
    }

    @Test fun joinedLinksInsideAnUnsupportedAddressStayInside() {
        assertEquals(emptyList<String>(), ExternalIntake.extractUrls("sftp://a.example/ftp://b.example,https://c.example/1.zip"))
        assertEquals(
            listOf("https://c.example/1.zip"),
            ExternalIntake.extractUrls("sftp://a.example/ftp://b.example https://c.example/1.zip"),
        )
        // 迅雷链接外壳不取，但不能并进前一条。
        assertEquals(listOf("https://a.example/1.zip"), ExternalIntake.extractUrls("https://a.example/1.zip,thunder://QUFodHRw"))
    }

    @Test fun ed2kNamesMayContainAnything() {
        val first = "ed2k://|file|电影（2024），上.mkv|1|ABC|h=DEF|/"
        val second = "ed2k://|file|My File.iso|2|ABC|/|sources,1.2.3.4:4662|/"
        assertEquals(listOf(first, second), ExternalIntake.extractUrls("看 $first，$second 很好"))
        assertEquals(listOf(first, "https://x.test/a"), ExternalIntake.extractUrls("$first；https://x.test/a。"))
    }

    @Test fun punctuationInAWholeAddressBelongsToIt() {
        for (address in listOf("https://x.test/报告（1）.zip", "https://x.test/a，b.", "https://x.test/f)")) {
            val opened = ExternalIntake.fromView(address).single()
            assertEquals(address to false, opened.url to opened.needsReview)
            val sent = ExternalIntake.fromView("fluxdown://download?url=" + enc(address)).single()
            assertEquals(address to false, sent.url to sent.needsReview)
        }
        // 交来的不只是地址时按文字处理，并由用户确认。
        val mixed = ExternalIntake.fromView("https://x.test/1.zip，密码 123").single()
        assertEquals("https://x.test/1.zip" to true, mixed.url to mixed.needsReview)
    }

    // ── 截断上限 ──

    @Test fun headersAreBoundedAndTyped() {
        val fields = LinkedHashMap<String, Any?>()
        fields["n"] = 1
        fields["k".repeat(ExternalIntake.MAX_HEADER_KEY_LEN + 1)] = "skip"
        fields["Long"] = "v".repeat(ExternalIntake.MAX_HEADER_VALUE_LEN + 5)
        for (i in 0 until 100) fields["H$i"] = "$i"
        val decoded = ExternalIntake.decodeHeaders(JsonValue.from(fields).toJson())
        assertEquals(ExternalIntake.MAX_HEADERS, decoded.size)
        assertEquals(ExternalIntake.MAX_HEADER_VALUE_LEN, decoded.getValue("Long").length)
        assertFalse("n" in decoded)
        assertEquals("Long", decoded.keys.first())
        assertEquals(emptyMap<String, String>(), ExternalIntake.decodeHeaders("[1]"))
        assertEquals(emptyMap<String, String>(), ExternalIntake.decodeHeaders("{broken"))
        val huge = """{"a":"${"x".repeat(ExternalIntake.MAX_HEADERS_JSON_LEN)}"}"""
        assertEquals(emptyMap<String, String>(), ExternalIntake.decodeHeaders(huge))
    }

    @Test fun oversizedFieldsAreTruncated() {
        val url = "https://x.test/" + "a".repeat(ExternalIntake.MAX_URL_LEN)
        val d = ExternalIntake.fromView(url, cookie = "c".repeat(ExternalIntake.MAX_COOKIES_LEN + 1)).single()
        assertEquals(ExternalIntake.MAX_URL_LEN, d.url.length)
        assertEquals(ExternalIntake.MAX_COOKIES_LEN, d.cookies.length)
    }

    // ── 免打扰 ──

    private fun state(prefs: Map<String, Any?>, config: Map<String, String> = mapOf("default_save_dir" to "/dl")): HostState =
        HostState(
            queueIds = listOf("later", "main"),
            config = config,
            preferences = AgentPreferences.parse(jsonObject("revision" to 1, "values" to prefs).toJson()),
        )

    private val video = ExternalDownload(url = "https://x.test/v/movie.mp4", cookies = "c=1", referrer = "https://x.test/")

    @Test fun silentPlanRequiresPreference() {
        assertNull(SilentCapture.plan(video, state(emptyMap())))
        assertNull(SilentCapture.plan(video, state(mapOf(SilentCapture.SILENT_PREF to false))))
    }

    @Test fun silentPlanUsesBrowserFilenameAsProvisional() {
        val state = state(mapOf(SilentCapture.SILENT_PREF to true))
        val capture = ExternalIntake.fromView("https://example.com/file", fileName = "browser.zip").single()
        val request = SilentCapture.plan(capture, state)!!.request
        assertEquals("browser.zip", request.fileName)
        assertTrue(request.nameIsHint)
        val withoutName = ExternalIntake.fromView(capture.url).single()
        assertFalse(SilentCapture.plan(withoutName, state)!!.request.nameIsHint)
    }

    @Test fun silentPlanSaveDirPrecedence() {
        val categories = listOf(
            mapOf("id" to "builtin_video", "name" to "", "extensions" to listOf("mp4"), "position" to 1,
                "isBuiltin" to true, "builtinType" to "video", "saveDir" to "/videos"),
        )
        val remembered = mapOf(
            SilentCapture.SILENT_PREF to true,
            "download.remember_last_save_dir" to true,
            "download.last_save_dir" to " /last ",
        )
        // 目录仍按跟随上次 > 默认优先；分类开关开启（缺省）才交由 Rust 路由。
        val withCategories = SilentCapture.plan(video, state(remembered + ("custom_categories" to categories)))!!.request
        assertEquals("/last", withCategories.saveDir)
        assertEquals("/last", withCategories.offeredSaveDir)
        assertEquals("/last", SilentCapture.plan(video, state(remembered))?.request?.saveDir)
        val fallback = SilentCapture.plan(video, state(remembered - "download.remember_last_save_dir"))!!.request
        assertEquals("/dl", fallback.saveDir)
        assertEquals("/dl", fallback.offeredSaveDir)
        val disabled = SilentCapture.plan(video, state(remembered + (SilentCapture.AUTO_CATEGORY_PREF to false)))!!.request
        assertEquals("/last", disabled.saveDir)
        assertNull(disabled.offeredSaveDir)
        val defaultOnly = SilentCapture.plan(video, state(remembered + (SilentCapture.AUTO_CATEGORY_PREF to false) - "download.remember_last_save_dir"))!!.request
        assertEquals("/dl", defaultOnly.saveDir)
        assertNull(defaultOnly.offeredSaveDir)
        // 一个目录都算不出：退回确认弹层
        assertNull(SilentCapture.plan(video, state(mapOf(SilentCapture.SILENT_PREF to true), config = emptyMap())))
    }

    @Test fun silentPlanUsesHostDefaultsAndBuildsCreateRequest() {
        val prefs = mapOf(SilentCapture.SILENT_PREF to true, SilentCapture.SKIP_SELECTION_PREF to true)
        val plan = SilentCapture.plan(video, state(prefs, mapOf("default_save_dir" to "/dl", "default_segments" to "16")))!!
        assertTrue(plan.unattended)
        val request = plan.request
        assertEquals("main", request.queueId)
        assertEquals(16, request.segments)
        assertEquals("https://x.test/v/movie.mp4", request.url)
        assertEquals("/dl", request.saveDir)
        assertEquals("c=1", request.cookies)
        assertEquals("https://x.test/", request.referrer)
        assertTrue(request.headers.isEmpty())
        val withHeaders = SilentCapture.plan(video.copy(headers = mapOf("User-Agent" to "UA")), state(prefs))!!
        assertEquals("UA", withHeaders.request.headers["User-Agent"])
        assertFalse(SilentCapture.plan(video, state(mapOf(SilentCapture.SILENT_PREF to true)))!!.unattended)
    }

    private fun enc(s: String): String = java.net.URLEncoder.encode(s, Charsets.UTF_8)
}
