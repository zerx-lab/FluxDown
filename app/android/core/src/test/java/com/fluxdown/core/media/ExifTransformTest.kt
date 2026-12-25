package com.fluxdown.core.media

import org.junit.Assert.assertEquals
import org.junit.Test

class ExifTransformTest {
    /** 把 EXIF 方向的定义（存储图的左上角像素应显示在哪个角）与变换结果对照。 */
    @Test fun putsStoredOriginWhereExifSaysItBelongs() {
        // 角以 (x, y) 表示，-1 = 左 / 上，1 = 右 / 下。
        val expected = mapOf(
            1 to (-1 to -1), 2 to (1 to -1), 3 to (1 to 1), 4 to (-1 to 1),
            5 to (-1 to -1), 6 to (1 to -1), 7 to (1 to 1), 8 to (-1 to 1),
        )
        for ((orientation, corner) in expected) {
            val transform = ExifTransform.of(orientation)
            var x = -1
            var y = -1
            repeat(transform.rotation / 90) {
                val turned = -y to x
                x = turned.first
                y = turned.second
            }
            if (transform.flipX) x = -x
            assertEquals("orientation $orientation", corner, x to y)
            assertEquals("orientation $orientation", orientation >= 5, transform.swapsDimensions)
        }
    }

    @Test fun unknownOrientationIsLeftAlone() {
        assertEquals(ExifTransform.None, ExifTransform.of(0))
        assertEquals(ExifTransform.None, ExifTransform.of(9))
    }
}
