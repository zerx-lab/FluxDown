package com.fluxdown.core.protocol

import com.fluxdown.core.protocol.AvatarCropMath.CropState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** 头像裁剪纯计算：cover 初始居中、拖到边界被夹住、缩放后 size = 1/z、非方形图横竖两种。 */
class AvatarCropMathTest {
    private val v = 300.0
    private val eps = 1e-9

    @Test
    fun initialSquareImageCoversWholeSourceAtZoomOne() {
        val state = AvatarCropMath.initial(800, 800)
        assertEquals(CropState(1.0, 0.0, 0.0), state)
        assertEquals(AvatarCrop(0.0, 0.0, 1.0), AvatarCropMath.toCrop(state, 800, 800))
    }

    @Test
    fun initialLandscapeIsCenteredCover() {
        // W=1600,H=800,S=800：裁剪框是 800×800，水平居中 → left=400 → x=0.25。
        val state = AvatarCropMath.initial(1600, 800)
        assertEquals(0.25, state.x, eps)
        assertEquals(0.0, state.y, eps)
        assertEquals(AvatarCrop(0.25, 0.0, 1.0), AvatarCropMath.toCrop(state, 1600, 800))
        // 偏移：s = 300/800，图宽 600，居中 → ox = -(600-300)/2 = -150；y 方向恰好填满 → oy = 0。
        assertEquals(-150.0, AvatarCropMath.offsetX(state, v, 1600, 800), eps)
        assertEquals(0.0, AvatarCropMath.offsetY(state, v, 1600, 800), eps)
    }

    @Test
    fun initialPortraitIsCenteredCover() {
        val state = AvatarCropMath.initial(600, 1800)
        assertEquals(0.0, state.x, eps)
        assertEquals((1800 - 600) / 2.0 / 1800, state.y, eps)
        assertEquals(AvatarCrop(0.0, state.y, 1.0), AvatarCropMath.toCrop(state, 600, 1800))
    }

    @Test
    fun panIsClampedAtImageEdges() {
        val src = 1600 to 800
        val start = AvatarCropMath.initial(src.first, src.second)
        // 手指一直向右拖：图片向右 → 裁剪框向左，最多到 x=0。
        val left = AvatarCropMath.pan(start, 10_000.0, 0.0, v, src.first, src.second)
        assertEquals(0.0, left.x, eps)
        assertEquals(0.0, AvatarCropMath.offsetX(left, v, src.first, src.second), eps)
        // 向左拖到头：裁剪框贴右边，left = W - S = 800 → x = 0.5，偏移 = V - 图宽 = -300。
        val right = AvatarCropMath.pan(start, -10_000.0, 0.0, v, src.first, src.second)
        assertEquals(0.5, right.x, eps)
        assertEquals(-300.0, AvatarCropMath.offsetX(right, v, src.first, src.second), eps)
        // 短边方向 1× 时没有可动空间。
        val vertical = AvatarCropMath.pan(start, 0.0, 500.0, v, src.first, src.second)
        assertEquals(0.0, vertical.y, eps)
    }

    @Test
    fun portraitPanClampsVertically() {
        val start = AvatarCropMath.initial(600, 1800)
        val top = AvatarCropMath.pan(start, 0.0, 99_999.0, v, 600, 1800)
        assertEquals(0.0, top.y, eps)
        val bottom = AvatarCropMath.pan(start, 0.0, -99_999.0, v, 600, 1800)
        // left/top 上限 = H - S = 1200 → y = 1200/1800。
        assertEquals(1200.0 / 1800, bottom.y, eps)
    }

    @Test
    fun maxZoomGivesQuarterSizeAndKeepsCenter() {
        val start = AvatarCropMath.initial(800, 800)
        val zoomed = AvatarCropMath.zoomAbout(start, 4.0, v / 2, v / 2, v, 800, 800)
        val crop = AvatarCropMath.toCrop(zoomed, 800, 800)
        assertEquals(0.25, crop.size, eps)
        // 视口中心作不动点：裁剪框仍围绕图片中心，左上角 = 0.5 - 0.125。
        assertEquals(0.375, crop.x, eps)
        assertEquals(0.375, crop.y, eps)
    }

    @Test
    fun zoomClampedToRange() {
        val start = AvatarCropMath.initial(800, 800)
        assertEquals(4.0, AvatarCropMath.zoomAbout(start, 9.0, 0.0, 0.0, v, 800, 800).zoom, eps)
        assertEquals(1.0, AvatarCropMath.zoomAbout(start, 0.2, 0.0, 0.0, v, 800, 800).zoom, eps)
        assertEquals(1.0, AvatarCropMath.clampZoom(Double.NaN), eps)
    }

    @Test
    fun zoomingOutAfterPanClampsBackIntoImage() {
        // 4× 下拖到右下角，再缩回 1×：必须恢复为覆盖整图的合法状态。
        var state = AvatarCropMath.zoomAbout(AvatarCropMath.initial(800, 800), 4.0, v / 2, v / 2, v, 800, 800)
        state = AvatarCropMath.pan(state, -99_999.0, -99_999.0, v, 800, 800)
        assertEquals(0.75, state.x, eps)
        val back = AvatarCropMath.zoomAbout(state, 1.0, v / 2, v / 2, v, 800, 800)
        assertEquals(AvatarCrop(0.0, 0.0, 1.0), AvatarCropMath.toCrop(back, 800, 800))
    }

    @Test
    fun zoomKeepsPointUnderFocalFixed() {
        // 横图，1× 居中；以视口左上区域一点为焦点放大到 2×，该点下的源图像素不变。
        val start = AvatarCropMath.initial(1600, 800)
        val fx = 60.0
        val fy = 40.0
        val before = start.x * 1600 + fx / AvatarCropMath.scale(v, 1600, 800, start.zoom)
        val zoomed = AvatarCropMath.zoomAbout(start, 2.0, fx, fy, v, 1600, 800)
        val after = zoomed.x * 1600 + fx / AvatarCropMath.scale(v, 1600, 800, zoomed.zoom)
        assertEquals(before, after, 1e-6)
        assertEquals(0.5, AvatarCropMath.toCrop(zoomed, 1600, 800).size, eps)
    }

    @Test
    fun cropAlwaysWithinWireRangeAndInsideImage() {
        val sizes = listOf(1600 to 800, 800 to 1600, 500 to 500, 4000 to 3000)
        for ((w, h) in sizes) {
            for (z in listOf(1.0, 1.7, 2.5, 4.0)) {
                for (focal in listOf(0.0, 150.0, 300.0)) {
                    var st = AvatarCropMath.zoomAbout(AvatarCropMath.initial(w, h), z, focal, focal, v, w, h)
                    for (d in listOf(-1e6, 1e6, 37.0)) {
                        st = AvatarCropMath.pan(st, d, -d, v, w, h)
                        val c = AvatarCropMath.toCrop(st, w, h)
                        assertTrue(c.x >= 0.0 && c.x < 1.0)
                        assertTrue(c.y >= 0.0 && c.y < 1.0)
                        assertTrue(c.size > 0.0 && c.size <= 1.0)
                        val side = c.size * minOf(w, h)
                        assertTrue(c.x * w + side <= w + 1e-6)
                        assertTrue(c.y * h + side <= h + 1e-6)
                    }
                }
            }
        }
    }

    @Test
    fun cropIsIndependentOfViewportSize() {
        val a = AvatarCropMath.zoomAbout(AvatarCropMath.initial(1600, 800), 2.0, 150.0, 150.0, 300.0, 1600, 800)
        val b = AvatarCropMath.zoomAbout(AvatarCropMath.initial(1600, 800), 2.0, 100.0, 100.0, 200.0, 1600, 800)
        val ca = AvatarCropMath.toCrop(a, 1600, 800)
        val cb = AvatarCropMath.toCrop(b, 1600, 800)
        assertEquals(ca.x, cb.x, 1e-9)
        assertEquals(ca.y, cb.y, 1e-9)
        assertEquals(ca.size, cb.size, 1e-9)
    }

    @Test
    fun previewSampleSizeKeepsLongestEdgeWithinBudget() {
        assertEquals(1, AvatarCropMath.previewSampleSize(800, 600, 1024))
        assertEquals(1, AvatarCropMath.previewSampleSize(1024, 10, 1024))
        assertEquals(2, AvatarCropMath.previewSampleSize(2000, 1500, 1024))
        assertEquals(4, AvatarCropMath.previewSampleSize(4000, 3000, 1024))
        assertEquals(8, AvatarCropMath.previewSampleSize(8000, 6000, 1024))
    }

    @Test
    fun orientedSizeSwapsWhenDeclaredOrientationContradictsPreview() {
        // 声明横图、预览竖图（info.size 未摆正）→ 交换。
        assertEquals(3000 to 4000, AvatarCropMath.orientedSize(4000, 3000, 750, 1000))
        // 声明竖图、预览横图 → 交换。
        assertEquals(4000 to 3000, AvatarCropMath.orientedSize(3000, 4000, 1000, 750))
        // 一致 → 原样。
        assertEquals(4000 to 3000, AvatarCropMath.orientedSize(4000, 3000, 1000, 750))
        assertEquals(3000 to 4000, AvatarCropMath.orientedSize(3000, 4000, 750, 1000))
    }

    @Test
    fun orientedSizeKeepsSquareCases() {
        assertEquals(800 to 800, AvatarCropMath.orientedSize(800, 800, 512, 512))
        // 近方形缩小后取整相等，无法判断方向 → 不交换。
        assertEquals(1000 to 999, AvatarCropMath.orientedSize(1000, 999, 500, 500))
        assertEquals(800 to 800, AvatarCropMath.orientedSize(800, 800, 512, 256))
    }
}
