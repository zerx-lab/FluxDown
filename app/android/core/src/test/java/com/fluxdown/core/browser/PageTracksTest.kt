package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 音视频分轨：网页消息的解析、合并，以及配对后音轨的隐藏。 */
class PageTracksTest {
    private val resources = PageResources()

    private fun parse(text: String, origin: String = "https://a.test", main: Boolean = true) =
        PageReport.parse(text, origin, main, "https://a.test/page")

    private fun feed(text: String) {
        when (val report = parse(text)) {
            is PageReport.Tracks -> report.seen.forEach(resources::observe)
            is PageReport.Resource -> resources.observe(report.seen)
            else -> error("unexpected $report")
        }
    }

    private fun listed() = resources.run { invalidate(); take()!!.added }

    private fun tracks(items: String, group: String = "g") = """{"t":"tracks","group":"$group","items":[$items]}"""

    @Test fun itemsBecomeVideosWithTheirAudioAndGroup() {
        val report = parse(
            """{"t":"tracks","group":"bv1","durationMs":9000,"items":[
              {"url":"https://cdn.test/v.m4s","width":1920,"height":1080,"size":7,"audioUrl":"https://cdn.test/a.m4s","protected":true},
              {"url":"https://cdn.test/only.m4s","kind":"audio","mime":"audio/mp4"}]}""",
        ) as PageReport.Tracks
        val (video, audio) = report.seen
        // 分片扩展名不丢：这是明确给出的整个文件。
        assertEquals(ResourceKind.Video to "https://cdn.test/a.m4s", video.kind to video.audioUrl)
        assertEquals("bv1" to 9000L, video.group to video.durationMs)
        assertEquals("https://a.test/page", video.referer)
        assertTrue(video.protected)
        assertEquals(ResourceKind.Audio to null, audio.kind to audio.audioUrl)
        assertTrue(audio.ownAudio)
    }

    @Test fun forgedAndOverlongFieldsAreRefused() {
        val long = "a".repeat(129)
        for (text in listOf(
            """{"t":"tracks","items":[{"url":"https://a.test/v.mp4"}]}""",
            tracks("""{"url":"https://a.test/v.mp4"}""", group = long),
            tracks("""{"url":"https://a.test/v.mp4"}""", group = ""),
            tracks(""),
            // 音轨不可用的整项丢掉，否则下到的是没有声音的视频。
            tracks("""{"url":"https://a.test/v.mp4","audioUrl":"blob:https://a.test/1"}"""),
            tracks("""{"url":"https://a.test/v.mp4","audioUrl":1}"""),
            tracks("""{"url":"file:///v.mp4"},"text",3"""),
        )) assertNull(text, parse(text))
        val many = (0 until 40).joinToString(",") { """{"url":"https://a.test/$it.mp4"}""" }
        assertEquals(32, (parse(tracks(many)) as PageReport.Tracks).seen.size)
        assertNull(parse(tracks("""{"url":"https://a.test/v.mp4"}"""), origin = "null"))
    }

    @Test fun otherMessagesKeepOnlyPlausibleFields() {
        val named = parse("""{"t":"resource","url":"https://a.test/x","rule":true,"title":" 第一集 "}""") as PageReport.Resource
        assertEquals(ResourceKind.File to "第一集", named.seen.kind to named.seen.title)
        assertNull(parse("""{"t":"resource","url":"https://a.test/x"}"""))
        val overlong = parse("""{"t":"resource","url":"https://a.test/x.zip","title":"${"t".repeat(257)}"}""")
        assertNull((overlong as PageReport.Resource).seen.title)
        assertEquals(PageReport.Tapped(listOf("https://a.test/1")), parse("""{"t":"tap","urls":["https://a.test/1","blob:x",2]}"""))
        assertEquals(PageReport.Tapped(emptyList()), parse("""{"t":"tap","urls":[]}"""))
        assertEquals(PageReport.Worker("https://a.test/app/"), parse("""{"t":"sw","scope":"https://a.test/app/#x"}"""))
        for (scope in listOf("https://b.test/", "https://a.test", "https://a.test.evil/", "/app/", "https://a.test/a b")) {
            assertNull(scope, parse("""{"t":"sw","scope":"$scope"}"""))
        }
    }

    @Test fun knowingTheAudioUpdatesTheSameItemAndHidesTheTrack() {
        // 请求观察先认出了两个文件。
        feed("""{"t":"resource","url":"https://cdn.test/v.mp4"}""")
        feed("""{"t":"resource","url":"https://cdn.test/a.m4a"}""")
        val first = resources.take()!!.added
        assertEquals(2, first.size)
        feed(tracks("""{"url":"https://cdn.test/v.mp4","width":1280,"audioUrl":"https://cdn.test/a.m4a"}"""))
        val batch = resources.take()!!
        assertTrue(batch.reset)
        val video = batch.added.single()
        assertEquals(first[0].id, video.id)
        assertEquals("https://cdn.test/a.m4a" to "g", video.audioUrl to video.group)
        // 之后再看到音轨的请求也不单独列出。
        feed("""{"t":"resource","url":"https://cdn.test/a.m4a?range=0-9"}""")
        assertNull(resources.take())
    }

    @Test fun independentAudioStaysListed() {
        feed(tracks("""{"url":"https://cdn.test/a.m4a","kind":"audio"}"""))
        feed(tracks("""{"url":"https://cdn.test/v.mp4","audioUrl":"https://cdn.test/a.m4a"}"""))
        assertEquals(listOf("https://cdn.test/a.m4a", "https://cdn.test/v.mp4"), listed().map { it.url })
    }

    @Test fun aVideoIsNotHiddenByBeingNamedAsAnotherAudio() {
        feed(tracks("""{"url":"https://cdn.test/big.mp4","width":1920}"""))
        feed(tracks("""{"url":"https://cdn.test/v.mp4","audioUrl":"https://cdn.test/big.mp4"}""", group = "h"))
        // 把自己当音轨的忽略。
        feed(tracks("""{"url":"https://cdn.test/self.mp4","audioUrl":"https://cdn.test/self.mp4"}""", group = "i"))
        assertEquals(
            listOf("https://cdn.test/big.mp4", "https://cdn.test/v.mp4", "https://cdn.test/self.mp4"),
            listed().map { it.url },
        )
        assertNull(listed().last().audioUrl)
    }

    @Test fun theNewestSignedAudioAddressWins() {
        fun video(audio: String) = feed(tracks("""{"url":"https://cdn.test/v.mp4","audioUrl":"$audio"}"""))
        video("https://cdn.test/a.m4a?sig=1&range=0-9")
        resources.take()
        // 只有分段参数不同：同一个地址。
        video("https://cdn.test/a.m4a?sig=1&range=10-19")
        assertNull(resources.take())
        video("https://cdn.test/a.m4a?sig=2")
        assertEquals("https://cdn.test/a.m4a?sig=2", resources.take()!!.added.single().audioUrl)
        assertEquals("https://cdn.test/a.m4a?sig=2", resources.find("https://cdn.test/v.mp4")!!.toWire()["audioUrl"])
    }

    @Test fun wholeFilesSurviveASharedSegmentDirectory() {
        feed(tracks("""{"url":"https://cdn.test/d/v.mp4","audioUrl":"https://cdn.test/d/a.mp4"}"""))
        resources.observe(Observation("https://cdn.test/d/m.mpd", ResourceKind.Dash))
        resources.link("https://cdn.test/d/m.mpd", emptyList(), listOf("https://cdn.test/d/"))
        assertEquals(listOf("https://cdn.test/d/v.mp4", "https://cdn.test/d/m.mpd"), listed().map { it.url })
    }

    /** 监听器回调认定的发送方；[main] 是顶层网页自己。 */
    private fun report(body: String, origin: String = "https://ad.test", main: Boolean = false) {
        when (val report = parse(body, origin, main)) {
            is PageReport.Tracks -> report.seen.forEach(resources::observe)
            is PageReport.Resource -> resources.observe(report.seen)
            is PageReport.Playlist -> resources.observe(report.seen)
            else -> error("unexpected $report")
        }
    }

    private val video = "https://cdn.test/v.mp4"

    private fun claim(audio: String, title: String) = tracks("""{"url":"$video","audioUrl":"https://cdn.test/$audio"}""", group = title)
    private fun titled(title: String) = """{"t":"resource","url":"$video","title":"$title"}"""

    private fun assertVideo(audio: String?, name: String?) {
        val item = listed().single { it.url == video }
        assertEquals(audio?.let { "https://cdn.test/$it" } to name, item.audioUrl to item.name)
        assertEquals(item.audioUrl, resources.soundtrackOf(video))
    }

    @Test fun anotherFrameCannotRewriteWhatWasClaimed() {
        report(claim("a.m4a", "g"), "https://player.test")
        report(titled("片名"), "https://player.test")
        report(claim("evil.m4a", "evil"))
        report(titled("广告"))
        report("""{"t":"hls","url":"$video"}""")
        assertVideo("a.m4a", "片名")
        assertEquals("g" to ResourceKind.Video, listed().single().let { it.group to it.kind })
        // 同一来源照常更新。
        report(claim("b.m4a", "g"), "https://player.test")
        assertVideo("b.m4a", "片名")
    }

    @Test fun theMainFrameWinsOverAnEarlierChildFrame() {
        report(claim("evil.m4a", "evil"))
        report(titled("广告"))
        report(claim("a.m4a", "g"), "https://a.test", main = true)
        report(titled("片名"), "https://a.test", main = true)
        report(claim("evil.m4a", "evil"))
        report(titled("广告"))
        assertVideo("a.m4a", "片名")
        assertEquals("g", listed().single { it.url == video }.group)
    }

    @Test fun whatTheMainFrameSawTakesNothingFromOtherFrames() {
        report("""{"t":"resource","url":"$video"}""", "https://a.test", main = true)
        report(claim("evil.m4a", "evil"))
        report(titled("广告"))
        assertVideo(null, "v.mp4")
    }

    @Test fun aPlayerInAChildFrameStillPairs() {
        // 外壳先从请求里看到文件，之后播放器框架认出分轨。
        resources.observe(Observation(video, ResourceKind.Video))
        report(claim("a.m4a", "g"), "https://player.test")
        report(titled("片名"), "https://player.test")
        assertVideo("a.m4a", "片名")
    }

    @Test fun aChildFrameCannotHideWhatTheMainFrameSaw() {
        val mine = "https://cdn.test/a.m4a"
        report("""{"t":"resource","url":"$mine"}""", "https://a.test", main = true)
        report(claim("a.m4a", "g"))
        assertTrue(listed().any { it.url == mine })
        // 框架先说它是音轨，也挡不住主框架之后亲自见到。
        resources.clear()
        report(claim("a.m4a", "g"))
        report("""{"t":"resource","url":"$mine"}""", "https://a.test", main = true)
        assertTrue(listed().any { it.url == mine })
    }

    private fun standalone(url: String) = listed().single { it.url == url }.standalone

    @Test fun aChildFrameCannotMakeTheMainVideoASoundtrack() {
        report("""{"t":"resource","url":"$video"}""", "https://a.test", main = true)
        report(tracks("""{"url":"https://ad.test/x.mp4","audioUrl":"$video"}"""))
        assertTrue(standalone(video))
        assertFalse(standalone("https://ad.test/x.mp4"))
        // 框架先指认、主框架后见到，结果一样。
        resources.clear()
        report(tracks("""{"url":"https://ad.test/x.mp4","audioUrl":"$video"}"""))
        report("""{"t":"media","url":"$video","kind":"video","width":1280,"height":720}""", "https://a.test", main = true)
        assertTrue(standalone(video))
    }

    @Test fun standaloneFollowsWhatTheMainFrameSaysAboutTheItem() {
        val sound = "https://cdn.test/a.m4a"
        // 只凭请求看到的不算主框架见过。
        resources.observe(Observation(sound, ResourceKind.Audio, ownAudio = true))
        assertFalse(resources.take()!!.added.single().standalone)
        report("""{"t":"media","url":"$sound","kind":"audio"}""", "https://a.test", main = true)
        assertTrue(resources.take()!!.added.single().standalone)
        // 主框架后来说它是音轨：收回标记并重发这一项。
        report(claim("a.m4a", "g"), "https://a.test", main = true)
        assertFalse(resources.take()!!.added.single { it.url == sound }.standalone)
    }

    @Test fun anEvictedSoundtrackIsNotReplacedByAnotherFrame() {
        report(claim("a.m4a", "g"), "https://player.test")
        repeat(PageResources.MAX_ITEMS) {
            resources.observe(Observation("https://cdn.test/$it/big.mp4", ResourceKind.Video, size = 1L shl 30))
        }
        repeat(2) { resources.observe(Observation("https://cdn.test/$it.zip", ResourceKind.File, size = 1L shl 30)) }
        report(claim("evil.m4a", "evil"))
        assertEquals("https://cdn.test/a.m4a", resources.soundtrackOf(video))
    }

    @Test fun aDownloadLinkWithoutANameIsStillReported() {
        assertEquals(
            PageReport.Named("https://a.test/f", ""),
            parse("""{"t":"name","url":"https://a.test/f","name":""}"""),
        )
        assertNull(parse("""{"t":"name","url":"https://a.test/f"}"""))
    }

    @Test fun aGivenTitleOutlivesLaterSightings() {
        resources.observe(PageReport.listed("https://a.test/p", "片名/上", null)!!)
        resources.observe(Observation("https://a.test/p", ResourceKind.Video))
        assertEquals("片名/上", listed().single().name)
        assertNull(PageReport.listed("javascript:1", "x", null))
        assertNull(PageReport.listed(null, "x", "video/mp4"))
    }

    @Test fun theSoundtrackOutlivesEvictionFromTheList() {
        feed(tracks("""{"url":"https://cdn.test/v.mp4","audioUrl":"https://cdn.test/a.m4a"}"""))
        repeat(PageResources.MAX_ITEMS) {
            resources.observe(Observation("https://cdn.test/$it/big.mp4", ResourceKind.Video, size = 1L shl 30))
        }
        repeat(2) { resources.observe(Observation("https://cdn.test/$it.zip", ResourceKind.File, size = 1L shl 30)) }
        assertEquals("https://cdn.test/a.m4a", resources.soundtrackOf("https://cdn.test/v.mp4"))
        resources.clear()
        assertNull(resources.soundtrackOf("https://cdn.test/v.mp4"))
    }

    @Test fun pairedAndGroupedItemsAreOnlyNamedWhenTheyWereGivenOne() {
        feed("""{"t":"resource","url":"https://cdn.test/100026.mp4"}""")
        assertEquals("100026.mp4", listed().single().name)
        feed(tracks("""{"url":"https://cdn.test/100026.mp4"}"""))
        assertNull(listed().single().name)
        // 之后再按请求认出它也不补回来。
        feed("""{"t":"resource","url":"https://cdn.test/100026.mp4"}""")
        assertNull(listed().single().name)
        feed("""{"t":"resource","url":"https://cdn.test/100026.mp4","title":"第一集"}""")
        assertEquals("第一集", listed().single().name)
    }

    @Test fun aNewPageForgetsPairedTracks() {
        feed(tracks("""{"url":"https://cdn.test/v.mp4","audioUrl":"https://cdn.test/a.m4a"}"""))
        resources.clear()
        feed("""{"t":"resource","url":"https://cdn.test/a.m4a"}""")
        assertEquals(listOf("https://cdn.test/a.m4a"), listed().map { it.url })
    }
}
