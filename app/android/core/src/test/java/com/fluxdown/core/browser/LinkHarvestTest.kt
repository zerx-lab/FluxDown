package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 向各框架要链接，以及长按内存图片的凭据。 */
class LinkHarvestTest {
    private fun reply(id: Int, done: Boolean, vararg urls: String) = LinkHarvest.parse(
        "links:{\"id\":$id,\"done\":$done,\"links\":[" +
            urls.joinToString(",") { """{"url":"$it","text":"t","tag":"a"}""" } + "]}",
    )!!

    @Test fun collectsFromAskedFramesUntilAllAreDone() {
        val harvest = LinkHarvest(3, listOf("top", "frame"))
        harvest.accept("top", reply(3, false, "https://a.test/1", "https://a.test/2"))
        harvest.accept("stranger", reply(3, true, "https://a.test/forged"))
        harvest.accept("frame", reply(2, true, "https://a.test/stale"))
        harvest.accept("frame", reply(3, true, "https://a.test/1", "magnet:?xt=urn:btih:1"))
        assertFalse(harvest.complete)
        harvest.accept("top", reply(3, true))
        assertTrue(harvest.complete)
        harvest.accept("top", reply(3, true, "https://a.test/late"))
        assertEquals(
            listOf("https://a.test/1", "https://a.test/2", "magnet:?xt=urn:btih:1"),
            harvest.links.map { it.url },
        )
    }

    @Test fun framesThatLeftAreNotWaitedFor() {
        val harvest = LinkHarvest(1, listOf("gone", "live"))
        harvest.lost("gone")
        assertFalse(harvest.complete)
        harvest.accept("live", reply(1, true, "https://a.test/1"))
        assertTrue(harvest.complete)
    }

    @Test fun oneFrameCannotKeepAnsweringOrOverflow() {
        val chatty = LinkHarvest(1, listOf("f"))
        repeat(64) { chatty.accept("f", reply(1, false)) }
        assertTrue(chatty.complete)
        val full = LinkHarvest(1, listOf("f", "g"))
        full.accept("f", reply(1, false, *Array(4_000) { "https://a.test/$it" }))
        full.accept("f", reply(1, false, *Array(2_000) { "https://b.test/$it" }))
        assertTrue(full.complete)
        assertEquals(LinkHarvest.MAX_LINKS, full.links.size)
    }

    @Test fun onlyDownloadableAddressesAndPlainFields() {
        val parsed = LinkHarvest.parse(
            """links:{"id":1,"done":true,"links":[{"url":"javascript:1"},{"url":"data:,x"},3,
              {"url":"ftp://a.test/f","text":"${"x".repeat(600)}","tag":"<a>"},{"url":"ed2k://|file|a b|1|x|/"}]}""",
        )!!
        assertEquals(listOf("ftp://a.test/f", "ed2k://|file|a b|1|x|/"), parsed.links.map { it.url })
        assertEquals(512 to "", parsed.links.first().run { text.length to tag })
        for (text in listOf("file:{}", "links:", "links:[]", "links:{\"links\":[]}", "links:{\"id\":1,\"p\":\"${"x".repeat(300_000)}\"}")) {
            assertNull(text.take(40), LinkHarvest.parse(text))
        }
    }

    @Test fun aMemoryImageTokenWorksUntilReplaced() {
        val image = MemoryImage()
        val first = image.hold("data:image/png;base64,AAAA")
        assertTrue(first.length < 64)
        assertEquals("data:image/png;base64,AAAA", image.resolve(first))
        assertEquals("https://a.test/x.png", image.resolve("https://a.test/x.png"))
        val second = image.hold("blob:https://a.test/1")
        // 作废的凭据不是可下载的地址，按「只有网页里才有」说明。
        assertEquals(first, image.resolve(first))
        assertEquals(DownloadRefusal.InMemory, BrowserLinks.refusal(first, "GET"))
        image.clear()
        assertEquals(second, image.resolve(second))
    }
}
