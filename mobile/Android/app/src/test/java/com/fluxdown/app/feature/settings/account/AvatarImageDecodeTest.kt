package com.fluxdown.app.feature.settings.account

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AvatarImageDecodeTest {
    @Test
    fun exifOrientationMapsToRotationThenFlip() {
        // (orientation, rotation, flipX)：先旋转再水平镜像（同常见图片库的摆正矩阵）。
        val expected = listOf(
            Triple(1, 0, false),
            Triple(2, 0, true),
            Triple(3, 180, false),
            Triple(4, 180, true),
            Triple(5, 90, true),
            Triple(6, 90, false),
            Triple(7, 270, true),
            Triple(8, 270, false),
        )
        for ((orientation, rotation, flip) in expected) {
            val t = ExifTransform.of(orientation)
            assertEquals("rotation of $orientation", rotation, t.rotation)
            assertEquals("flip of $orientation", flip, t.flipX)
        }
    }

    @Test
    fun onlyQuarterTurnOrientationsSwapDimensions() {
        assertEquals(setOf(5, 6, 7, 8), (0..9).filter { ExifTransform.of(it).swapsDimensions }.toSet())
    }

    @Test
    fun unknownOrientationIsIdentity() {
        for (o in listOf(0, 1, 9, -1, 255)) assertTrue(ExifTransform.of(o).isIdentity)
        assertFalse(ExifTransform.of(6).isIdentity)
    }
}
