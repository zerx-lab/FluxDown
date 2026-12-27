package com.fluxdown.core.capture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** 何时把打开窗口的那次唤起记为已处理。 */
class OpeningCaptureTest {
    private val opening = OpeningCapture()

    @Test fun aSplitShareIsHandledOnlyAfterItsLastRequest() {
        opening.offered("w", "a")
        opening.offered("w", "b")
        assertNull(opening.finished("b"))
        assertEquals("w", opening.finished("a"))
    }

    @Test fun laterCapturesInTheSameWindowDoNotCount() {
        assertNull(opening.finished("later"))
        opening.offered("w", "a")
        assertNull(opening.finished("later"))
        assertEquals("w", opening.finished("a"))
        assertNull(opening.finished("a"))
    }

    @Test fun aNewWindowDoesNotWaitForAnAbandonedOne() {
        opening.offered("old", "a")
        opening.offered("new", "b")
        assertNull(opening.finished("a"))
        assertEquals("new", opening.finished("b"))
    }
}
