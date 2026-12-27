package com.fluxdown.core.capture

import com.fluxdown.core.bridge.Failure
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 唤起的排队与合并，以及交给界面的字段。 */
class CaptureQueueTest {
    private val queue = CaptureQueue()

    private fun request(
        id: String,
        download: ExternalDownload = ExternalDownload("https://h.test/$id"),
        route: CaptureRoute = CaptureRoute(),
        source: CaptureSource = CaptureSource.Url,
    ) = CaptureRequest(id, source, listOf(download), route = route)

    private fun urls(request: CaptureRequest?) = request?.downloads?.map { it.url.substringAfterLast('/') }

    @Test fun oneRequestAtATimeAndTheOpenOneIsNeverChanged() {
        queue.offer(request("a"))
        assertEquals(listOf("a"), urls(queue.next()))
        queue.offer(request("b"))
        queue.offer(request("c"))
        assertNull(queue.next())
        assertEquals(listOf("a"), urls(queue.current))
        assertFalse(queue.finish("b"))
        assertTrue(queue.finish("a"))
        assertEquals(listOf("b", "c"), urls(queue.next()))
        assertTrue(queue.finish("b"))
        assertTrue(queue.isEmpty)
    }

    @Test fun onlyInterchangeableContextsAreMerged() {
        val base = ExternalDownload("https://h.test/base")
        val separate = listOf(
            request("cookie", base.copy(url = "https://h.test/cookie", cookies = "sid=1")),
            request("routed", route = CaptureRoute("cloud:pc")),
            request("unavailable", route = CaptureRoute("cloud:pc", RoutingError.TargetUnavailable)),
            request("context", route = CaptureRoute(error = RoutingError.ContextRequired)),
            request("tile", source = CaptureSource.Tile),
            request("base", base),
        )
        queue.offer(request("base", base))
        separate.forEach(queue::offer)
        val groups = generateSequence { queue.next()?.also { queue.finish(it.id) } }.map(::urls).toList()
        assertEquals(listOf("base", "cookie", "routed", "unavailable", "context", "tile", "base").map(::listOf), groups)
    }

    @Test fun aBatchSharingOneContextKeepsEachFileName() {
        fun part(name: String, size: Long?) =
            ExternalDownload("https://h.test/$name", fileName = "$name.zip", cookies = "sid=1", size = size)
        queue.offer(request("a", part("a", 5)))
        queue.offer(request("b", part("b", null)))
        val wire = queue.next()?.toWire().orEmpty()
        assertEquals("sid=1", wire["cookies"])
        assertEquals(
            listOf("a" to 5L, "b" to null).map { (name, size) ->
                mapOf("url" to "https://h.test/$name", "fileName" to "$name.zip", "size" to size)
            },
            wire["links"],
        )
        assertTrue(queue.finish("a"))
        assertTrue(queue.isEmpty)
    }

    @Test fun differentDirectoryStatesStaySeparate() {
        val download = ExternalDownload("https://h.test/a", saveDir = "/d")
        queue.offer(CaptureRequest("a", CaptureSource.Url, listOf(download), saveDirState = SaveDirState.Ready))
        queue.offer(
            CaptureRequest("b", CaptureSource.Url, listOf(download.copy(url = "https://h.test/b")), saveDirState = SaveDirState.Confirm),
        )
        assertEquals(listOf("a"), urls(queue.next()))
    }

    @Test fun burstWaitAppliesOnlyWhileTheHeadCanStillGrow() {
        queue.offer(request("a"))
        assertTrue(queue.mayGrow)
        queue.next()
        assertFalse(queue.mayGrow)
        queue.finish("a")
        queue.offer(request("b", source = CaptureSource.Tile))
        assertFalse(queue.mayGrow)
    }

    @Test fun anIncompleteLinkIsHandedOverAsTextOnly() {
        val broken = request("a", ExternalIntake.fromView("fluxdown://download?url=https%3A%2F%2Fh.test%2Fa%20b.zip&cookies=c").single())
        val wire = broken.toWire()
        assertEquals(emptyList<Any>(), wire["links"])
        assertEquals("https://h.test/a b.zip", wire["text"])
        assertEquals("c", wire["cookies"])
        assertFalse(broken.mergeable)
    }

    @Test fun selectionMergesByContextEvenWhenNotAdjacent() {
        fun item(id: String, cookies: String, failure: Failure? = null) = CaptureRequest(
            id, CaptureSource.Browser, listOf(ExternalDownload("https://h.test/$id", fileName = id, cookies = cookies)), failure = failure,
        )
        val full = Failure("ioError", "full")
        val merged = mergeSelection(
            listOf(item("a", "x"), item("b", "y"), item("c", "x"), item("d", "x", full), item("e", "x", full)),
        )
        assertEquals(listOf(listOf("a", "c"), listOf("b"), listOf("d", "e")), merged.map(::urls))
        assertEquals(listOf(null, null, full), merged.map { it.failure })
    }

    @Test fun mergedTextCoversEveryLink() {
        val plain = request("a")
        val shared = request("b").copy(text = "看 https://h.test/b")
        assertEquals(null, plain.merge(request("c")).text)
        assertEquals("https://h.test/a\n看 https://h.test/b", plain.merge(shared).text)
        assertEquals("看 https://h.test/b\nhttps://h.test/a", shared.merge(plain).text)
    }

    @Test fun wireSeparatesUserAgentAndNamesRouting() {
        val wire = request(
            "a",
            ExternalDownload("https://h.test/a", fileName = "a.zip", headers = mapOf("user-agent" to "UA", "X-T" to "1")),
            CaptureRoute("link:fp", RoutingError.DispatchFailed),
        ).toWire()
        assertEquals("UA", wire["userAgent"])
        assertEquals(mapOf("X-T" to "1"), wire["headers"])
        assertEquals("link:fp", wire["suggestedTarget"])
        assertEquals("captureRoutingDispatchFailed", wire["routingError"])
        assertEquals("none", wire["saveDirState"])
        assertNull(wire["cookies"])
        assertEquals(listOf(mapOf("url" to "https://h.test/a", "fileName" to "a.zip", "size" to null)), wire["links"])
    }
}
