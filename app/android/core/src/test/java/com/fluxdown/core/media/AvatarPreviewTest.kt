package com.fluxdown.core.media

import org.junit.Assert.assertEquals
import org.junit.Test

/** 头像预览的采样倍数与摆正后的尺寸。 */
class AvatarPreviewTest {
    @Test fun sampleSizeKeepsLongestEdgeWithinBudget() {
        assertEquals(1, AvatarPreview.sampleSize(800, 600))
        assertEquals(1, AvatarPreview.sampleSize(1024, 10))
        assertEquals(2, AvatarPreview.sampleSize(2000, 1500))
        assertEquals(4, AvatarPreview.sampleSize(4000, 3000))
        assertEquals(8, AvatarPreview.sampleSize(8000, 6000))
    }

    @Test fun orientedSizeSwapsWhenDeclaredOrientationContradictsPreview() {
        assertEquals(3000 to 4000, AvatarPreview.orientedSize(4000, 3000, 750, 1000))
        assertEquals(4000 to 3000, AvatarPreview.orientedSize(3000, 4000, 1000, 750))
        assertEquals(4000 to 3000, AvatarPreview.orientedSize(4000, 3000, 1000, 750))
        // 近方形缩小后取整相等，无法判断方向，不交换。
        assertEquals(1000 to 999, AvatarPreview.orientedSize(1000, 999, 500, 500))
    }
}
