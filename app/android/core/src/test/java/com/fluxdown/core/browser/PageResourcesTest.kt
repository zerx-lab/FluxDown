package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 资源归类、合并，以及网页消息的校验。 */
class PageResourcesTest {
    private val resources = PageResources()

    private fun see(url: String, kind: ResourceKind = ResourceKind.Video, size: Long? = null, width: Int? = null) =
        resources.observe(Observation(url, kind, size = size, width = width))

    private fun urls(batch: ResourceBatch?) = batch?.added?.map { it.url }

    @Test fun kindPrefersTheResponseType() {
        val cases = listOf(
            Triple("https://a.test/v.mp4?sig=1", null, ResourceKind.Video),
            Triple("https://a.test/play", "video/mp4", ResourceKind.Video),
            Triple("https://a.test/play", "application/vnd.apple.mpegurl", ResourceKind.Hls),
            Triple("https://a.test/a.mpd#t=1", null, ResourceKind.Dash),
            Triple("https://a.test/f.zip", "application/octet-stream", ResourceKind.File),
            Triple("https://a.test/f.zip", "application/zip", ResourceKind.File),
            // 扩展名像视频，实际是网页。
            Triple("https://a.test/v.mp4", "text/html", null),
            Triple("https://a.test/v.mp4", "application/json", null),
            Triple("https://a.test/seg.ts", null, null),
            Triple("https://a.test/seg.m4s", "video/mp4", null),
            Triple("https://a.test/x", "video/mp2t", null),
            Triple("https://a.test/a.js", null, null),
            Triple("https://a.test/", null, null),
        )
        for ((url, mime, kind) in cases) assertEquals("$url $mime", kind, ResourceKind.of(url, mime))
    }

    @Test fun repeatedSightingsBecomeOneItem() {
        see("https://a.test/v.mp4?id=1&range=0-99")
        val first = resources.take()!!
        assertFalse(first.reset)
        see("https://a.test/v.mp4?id=1&range=100-199#t=3")
        assertNull(resources.take())
        see("https://a.test/v.mp4?id=1", size = 9, width = 1920)
        val update = resources.take()!!.added.single()
        assertEquals(first.added.single().id, update.id)
        assertEquals(1920, update.width)
        see("https://a.test/v.mp4?id=2")
        assertEquals(1, resources.take()!!.added.size)
    }

    @Test fun playlistsAbsorbTheirParts() {
        see("https://a.test/hd/seg1.mp4")
        see("https://a.test/hd/index.m3u8", ResourceKind.Hls)
        see("https://a.test/other/movie.mp4")
        resources.take()
        see("https://a.test/master.m3u8", ResourceKind.Hls)
        resources.link(
            "https://a.test/master.m3u8",
            listOf("https://a.test/hd/index.m3u8", "https://a.test/master.m3u8"),
            listOf("https://a.test/hd/"),
        )
        val batch = resources.take()!!
        assertTrue(batch.reset)
        assertEquals(listOf("https://a.test/other/movie.mp4", "https://a.test/master.m3u8"), urls(batch))
        see("https://a.test/hd/seg2.mp4")
        see("https://a.test/hd/index.m3u8", ResourceKind.Hls)
        assertNull(resources.take())
    }

    @Test fun aNewPageStartsOver() {
        see("https://a.test/1.mp4")
        resources.clear()
        val cleared = resources.take()!!
        assertTrue(cleared.reset)
        assertTrue(cleared.added.isEmpty())
        see("https://a.test/2.mp4")
        assertEquals("r2", resources.take()!!.added.single().id)
        resources.invalidate()
        assertTrue(resources.take()!!.reset)
    }

    @Test fun onlyAnAcknowledgedUnchangedBatchCanResumeWithoutReplay() {
        val url = "https://a.test/v.mp4"
        see(url)
        assertTrue(resources.resume(null))
        val first = resources.take()!!
        assertTrue(first.reset)
        see(url)
        assertFalse(resources.resume(first.version))
        assertNull(resources.take())

        see(url, width = 1920)
        see("https://a.test/b.mp4")
        assertTrue(resources.resume(first.version))
        val updated = resources.take()!!
        assertTrue(updated.reset)
        assertEquals(1920, updated.added.first().width)
        assertEquals(2, updated.added.size)
        assertEquals(first.documentId, updated.documentId)
        assertFalse(resources.resume(updated.version))
        // 上一个组件取走了事件，界面还没收到就换了组件。
        assertTrue(resources.resume(first.version))
        assertEquals(updated.added, resources.take()!!.added)
        assertTrue(resources.resume(null))
        assertTrue(resources.take()!!.reset)
    }

    @Test fun emptyPagesNavigationAndRecreatedViewsHaveDistinctVersions() {
        assertTrue(resources.resume(null))
        val empty = resources.take()!!
        assertFalse(resources.resume(empty.version))
        resources.clear()
        assertTrue(resources.resume(empty.version))
        val next = resources.take()!!
        assertTrue(next.reset)
        assertFalse(next.documentId == empty.documentId)
        assertFalse(resources.resume(next.version))
        val rebuilt = PageResources()
        assertTrue(rebuilt.resume(null))
        val initial = rebuilt.take()!!
        assertFalse(initial.documentId == empty.documentId)
        assertTrue(rebuilt.resume(empty.version))
        assertTrue(rebuilt.take()!!.reset)
    }

    @Test fun withdrawnChildrenInvalidateEvenWithoutPendingAdditions() {
        val child = "https://a.test/child.m3u8"
        see(child, ResourceKind.Hls)
        val first = resources.take()!!
        resources.link("https://a.test/master.m3u8", listOf(child), emptyList())
        assertTrue(resources.resume(first.version))
        val reset = resources.take()!!
        assertTrue(reset.reset)
        assertTrue(reset.added.isEmpty())
    }

    @Test fun deltasNameTheirBaselineAndEvictionRequiresOneFullReplay() {
        repeat(PageResources.MAX_ITEMS) { see("https://a.test/$it.mp4", size = 1_000L + it) }
        assertTrue(resources.resume(null))
        val baseline = resources.take()!!
        assertNull(baseline.previousVersion)
        see("https://a.test/new.mp4")
        val eviction = resources.take()!!
        assertFalse(eviction.reset)
        assertEquals(baseline.version, eviction.previousVersion)
        assertTrue(eviction.version > baseline.version)
        // 界面可能还勾着被淘汰的最小片段。普通字段更新不能让两端重新一致。
        see("https://a.test/new.mp4", width = 1920)
        val update = resources.take()!!
        assertEquals(eviction.version, update.previousVersion)
        assertTrue(resources.resume(update.version))
        val replay = resources.take()!!
        assertTrue(replay.reset)
        assertNull(replay.previousVersion)
        assertFalse(replay.added.any { it.url == "https://a.test/0.mp4" })
        assertFalse(resources.resume(replay.version))
    }

    @Test fun aFullListMakesRoomByDroppingTheLeastValuable() {
        fun listed(url: String) = resources.find(url) != null
        val movie = "https://a.test/movie.mp4"
        val live = "https://a.test/live.m3u8"
        val ranged = "https://a.test/feature.mp4"
        see(movie, size = 900_000_000)
        see(live, ResourceKind.Hls)
        // 只取了一段：报告的大小是这一段的，不能当作小片段。
        see("$ranged?range=0-99", size = 100)
        see("https://a.test/clip.mp4?token=1", size = 5_000_000)
        see("https://a.test/clip.mp4?token=2", size = 5_000_000)
        see("https://a.test/play?token=1", size = 4_000_000)
        see("https://a.test/play?token=2", size = 4_000_000)
        see("https://a.test/beep.mp3", ResourceKind.Audio, size = 20_000)
        see("https://a.test/ad.mp4", size = 300_000)
        repeat(PageResources.MAX_ITEMS - 9) { see("https://a.test/$it.mp4", size = 1_000_000) }
        resources.take()

        see("https://a.test/new1.mp4")
        assertFalse("同一文件的旧签名最先让位", listed("https://a.test/clip.mp4?token=1"))
        assertTrue(listed("https://a.test/clip.mp4?token=2"))
        assertTrue("令牌是内容编号时不是同一个文件", listed("https://a.test/play?token=1"))
        assertTrue(listed("https://a.test/beep.mp3"))
        see("https://a.test/new2.mp4")
        assertFalse("然后是最小的片段", listed("https://a.test/beep.mp3"))
        assertTrue(listed("https://a.test/ad.mp4"))
        val batch = resources.take()!!
        assertFalse(batch.reset)
        assertEquals(listOf("https://a.test/new1.mp4", "https://a.test/new2.mp4"), urls(batch))

        repeat(3 * PageResources.MAX_ITEMS) { see("https://a.test/more$it.mp4", size = 2_000_000) }
        for (url in listOf(movie, live, ranged, "https://a.test/new1.mp4")) assertTrue(url, listed(url))
        resources.invalidate()
        assertEquals(PageResources.MAX_ITEMS, resources.take()!!.added.size)
    }

    @Test fun lowLatencyPlaylistReloadsAreOneItem() {
        see("https://a.test/live.m3u8?room=7", ResourceKind.Hls)
        val first = resources.take()!!.added.single()
        see("https://a.test/live.m3u8?room=7&_HLS_msn=12&_HLS_part=1&_HLS_skip=YES", ResourceKind.Hls)
        see("https://a.test/live.m3u8?_hls_msn=13&room=7&_hls_part=0", ResourceKind.Hls)
        assertNull(resources.take())
        assertEquals(first, resources.find("https://a.test/live.m3u8?room=7&_HLS_msn=99"))
        see("https://a.test/live.m3u8?room=8&_HLS_msn=12", ResourceKind.Hls)
        assertEquals(1, resources.take()!!.added.size)
    }

    @Test fun oneHostilePageCannotGrowTheListForever() {
        repeat(PageResources.MAX_ITEMS + 50) { see("https://a.test/$it.mp4") }
        assertEquals(PageResources.MAX_ITEMS, resources.take()!!.added.size)
    }

    private fun parse(text: String, origin: String = "https://a.test", main: Boolean = true) =
        PageReport.parse(text, origin, main, "https://a.test/page")

    @Test fun pageMessagesKeepOnlyPlausibleFields() {
        val report = parse(
            """{"t":"media","url":"https://a.test/v","kind":"video","width":1920,"height":-1,"durationMs":1e300,"size":"9"}""",
        ) as PageReport.Resource
        assertEquals(
            Observation(
                "https://a.test/v", ResourceKind.Video, width = 1920, referer = "https://a.test/page",
                sender = Sender("https://a.test", mainFrame = true),
            ),
            report.seen,
        )
        val hls = parse(
            """{"t":"hls","url":"https://a.test/m.m3u8","children":["https://a.test/1.m3u8","file:///x",3],"protected":true}""",
        ) as PageReport.Playlist
        assertEquals(listOf("https://a.test/1.m3u8"), hls.children)
        assertTrue(hls.seen.protected)
        assertNull((parse("""{"t":"resource","url":"https://a.test/a.zip","mime":"<x>"}""") as PageReport.Resource).seen.mime)
    }

    @Test fun forgedMessagesAreDropped() {
        for (text in listOf(
            "", "[]", "{", """{"t":"download","url":"https://a.test/a.apk"}""",
            """{"t":"resource","url":"file:///data/a.mp4"}""",
            """{"t":"resource","url":"https://a.test/a b.mp4"}""",
            """{"t":"resource","url":"https://a.test/page.html"}""",
            """{"t":"media","url":"https://a.test/v","kind":"exe"}""",
            """{"t":"press","url":"javascript:1"}""",
            """{"t":"page","pad":"${"a".repeat(PageReport.MAX_LENGTH)}"}""",
        )) assertNull(text.take(80), parse(text))
        assertNull(parse("""{"t":"page"}""", origin = "null"))
        // 内嵌框架不能清空整个网页的资源。
        assertNull(parse("""{"t":"page"}""", main = false))
        assertEquals(PageReport.PageChanged, parse("""{"t":"page"}"""))
    }

    @Test fun framesAreTheirOwnReferer() {
        val report = parse("""{"t":"resource","url":"https://cdn.test/v.mp4"}""", origin = "https://player.test", main = false)
        assertEquals("https://player.test/", (report as PageReport.Resource).seen.referer)
    }
}
