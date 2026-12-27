package com.fluxdown.core.browser

import java.nio.ByteBuffer
import java.util.Base64
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** 网页脚本交回的文件内容，以及 `data:` 地址。 */
class PageFileReplyTest {
    private fun binary(id: Int, offset: Double, data: ByteArray): ByteArray =
        ByteBuffer.allocate(12 + data.size).putInt(id).putDouble(offset).put(data).array()

    @Test fun bytesArriveTheSameEitherWay() {
        val data = byteArrayOf(0, -1, 127, -128)
        val offset = 5L shl 30
        val text = """file:{"t":"bytes","id":3,"offset":$offset,"data":"${Base64.getEncoder().encodeToString(data)}"}"""
        for (reply in listOf(PageFileReply.parse(text), PageFileReply.parse(binary(3, offset.toDouble(), data)))) {
            val bytes = reply as PageFileReply.Bytes
            assertEquals(3, bytes.id)
            assertEquals(offset, bytes.offset)
            assertArrayEquals(data, bytes.data)
        }
    }

    @Test fun damagedRepliesAreIgnored() {
        for (text in listOf(
            "file:", "file:[]", """{"t":"missing","id":1}""", """file:{"t":"missing"}""", """file:{"t":"found","id":1}""",
            """file:{"t":"found","id":1,"size":-1}""", """file:{"t":"bytes","id":1,"offset":0,"data":"*"}""",
            """file:{"t":"other","id":1}""",
        )) assertNull(text, PageFileReply.parse(text))
        assertNull(PageFileReply.parse(ByteArray(11)))
        assertNull(PageFileReply.parse(ByteArray(12 + PageFileReply.BINARY_CHUNK + 1)))
    }

    @Test fun foundFilesKeepOnlyUsefulNamesAndTypes() {
        assertEquals(
            PageFileReply.Found(1, 0, null, "text/csv"),
            PageFileReply.parse("""file:{"t":"found","id":1,"size":0,"name":" ","mime":"Text/CSV; charset=utf-8"}"""),
        )
    }

    @Test fun dataUrlsDecode() {
        fun text(url: String) = DataUrl.parse(url)?.bytes?.toString(Charsets.UTF_8)
        assertEquals("a,b", text("data:,a,b"))
        assertEquals("报 +%", text("DATA:text/plain;charset=utf-8,报%20+%"))
        assertEquals("hello", text("data:text/plain;base64,aGVsbG8="))
        assertEquals("hello", text("data:text/plain;base64,aGVs%0AbG8"))
        assertEquals("text/plain", DataUrl.parse("data:Text/Plain;base64,aGVsbG8=")?.mime)
        assertNull(DataUrl.parse("data:;base64,aGVsbG8=")?.mime)
        assertNull(DataUrl.parse("data:text/plain"))
        assertNull(DataUrl.parse("https://a.test/,x"))
    }
}
