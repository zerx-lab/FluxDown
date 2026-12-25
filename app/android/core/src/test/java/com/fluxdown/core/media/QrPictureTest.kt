package com.fluxdown.core.media

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class QrPictureTest {
    private val short = checkNotNull(QrEncoder.encode("fluxdown"))
    private val longest = checkNotNull(QrEncoder.encode("x".repeat(QrEncoder.maxBytes)))

    @Test
    fun edgeReachesTheMinimumInWholePixelsPerModule() {
        for (matrix in listOf(short, longest)) {
            val picture = QrPicture(matrix, 720)
            assertTrue(picture.edge >= 720)
            assertTrue(picture.edge - picture.modules < 720)
            assertEquals(0, picture.edge % picture.modules)
        }
        assertEquals(longest.size + 8, QrPicture(longest, 1).edge)
    }

    @Test
    fun codeIsSurroundedByALightQuietZone() {
        val picture = QrPicture(short, 720)
        val last = picture.modules - 1
        for (i in 0..last) for (depth in 0 until 4) {
            assertFalse(picture.isDark(i, depth))
            assertFalse(picture.isDark(i, last - depth))
            assertFalse(picture.isDark(depth, i))
            assertFalse(picture.isDark(last - depth, i))
        }
        // 三个定位图形的外角紧贴静区。
        assertTrue(picture.isDark(4, 4))
        assertTrue(picture.isDark(last - 4, 4))
        assertTrue(picture.isDark(4, last - 4))
    }
}
