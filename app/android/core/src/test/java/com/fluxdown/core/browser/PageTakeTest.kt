package com.fluxdown.core.browser

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 向几个框架要同一个文件时，答复怎么汇总。 */
class PageTakeTest {
    private fun reply(body: String) = PageFileReply.parse("""file:{"id":1,$body}""")!!

    private val found = reply(""""t":"found","size":3""")
    private val pending = reply(""""t":"pending"""")
    private val missing = reply(""""t":"missing"""")
    private val unknown = reply(""""t":"missing","unknown":true""")

    @Test fun waitsUntilSomeoneHasItOrAllCannot() {
        val none = PageTake(listOf("a", "b"))
        assertNull(none.accept("a", unknown))
        assertFalse(none.exhausted)
        assertNull(none.accept("b", missing))
        assertTrue(none.exhausted)
        val one = PageTake(listOf("a", "b"))
        assertNull(one.accept("a", missing))
        assertEquals(found, one.accept("b", found))
    }

    @Test fun onlyAFrameStillReceivingIsWorthALongWait() {
        val take = PageTake(listOf("a"))
        assertFalse(take.receiving)
        assertNull(take.accept("a", pending))
        assertTrue(take.receiving)
        assertNotNull(take.accept("a", found))
    }

    @Test fun framesThatWereNotAskedDoNotCount() {
        val take = PageTake(listOf("a"))
        assertNull(take.accept("stranger", found))
        assertNull(take.accept("stranger", pending))
        assertNull(take.accept("stranger", missing))
        assertFalse(take.receiving)
        assertFalse(take.exhausted)
    }
}
