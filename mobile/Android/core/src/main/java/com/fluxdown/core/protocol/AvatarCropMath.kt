package com.fluxdown.core.protocol

import kotlin.math.max
import kotlin.math.min
import kotlin.math.nextDown

/**
 * 头像裁剪的纯计算（同 `assets` 契约「头像裁剪」：四端 + 官网一致），与界面解耦以便单测。
 *
 * 坐标系 = 按 EXIF 摆正后的源图：宽 `srcW`、高 `srcH`（均 > 0），短边 `S = min(W, H)`。
 * 视口为正方形、边长 `V`（像素）；缩放 `z ∈ [1, 4]`；显示比例 `s = V / S * z`（源图像素 → 视口像素）。
 * 状态以裁剪框左上角占源图宽 / 高的比例保存（与线上 `x` / `y` 同义），与视口像素尺寸无关，
 * 视口大小变化（旋转 / 分屏）时无需重算。任何时刻图片都覆盖整个视口（平移 / 缩放后夹回）。
 */
object AvatarCropMath {
    const val MIN_ZOOM: Double = 1.0
    const val MAX_ZOOM: Double = 4.0

    /** 裁剪窗口：[zoom] 缩放；[x] / [y] = 裁剪框左 / 上边占源图宽 / 高的比例。 */
    data class CropState(val zoom: Double, val x: Double, val y: Double)

    fun clampZoom(zoom: Double): Double = if (zoom.isNaN()) MIN_ZOOM else zoom.coerceIn(MIN_ZOOM, MAX_ZOOM)

    /** 初始：1×（短边恰好填满视口，cover），居中。 */
    fun initial(srcW: Int, srcH: Int): CropState = clamp(CropState(MIN_ZOOM, 0.5, 0.5), srcW, srcH, centered = true)

    /** 显示比例 `s = V / S * z`。 */
    fun scale(viewport: Double, srcW: Int, srcH: Int, zoom: Double): Double = viewport / min(srcW, srcH) * zoom

    /** 图片左上角相对视口的偏移（≤ 0）：`o = -left * s`。 */
    fun offsetX(state: CropState, viewport: Double, srcW: Int, srcH: Int): Double =
        -state.x * srcW * scale(viewport, srcW, srcH, state.zoom)

    fun offsetY(state: CropState, viewport: Double, srcW: Int, srcH: Int): Double =
        -state.y * srcH * scale(viewport, srcW, srcH, state.zoom)

    /** 把状态夹回「图片覆盖整个视口」：缩放夹到 [1, 4]，`left ∈ [0, W - S/z]`、`top ∈ [0, H - S/z]`。 */
    fun clamp(state: CropState, srcW: Int, srcH: Int): CropState = clamp(state, srcW, srcH, centered = false)

    private fun clamp(state: CropState, srcW: Int, srcH: Int, centered: Boolean): CropState {
        val zoom = clampZoom(state.zoom)
        val side = min(srcW, srcH) / zoom
        val maxLeft = max(0.0, srcW - side)
        val maxTop = max(0.0, srcH - side)
        val left = if (centered) maxLeft / 2 else (state.x * srcW).coerceIn(0.0, maxLeft)
        val top = if (centered) maxTop / 2 else (state.y * srcH).coerceIn(0.0, maxTop)
        return CropState(zoom, left / srcW, top / srcH)
    }

    /** 平移：图片在视口内移动 (dx, dy) 个视口像素（手指向右 = 图片向右 = 裁剪框向左）。 */
    fun pan(state: CropState, dx: Double, dy: Double, viewport: Double, srcW: Int, srcH: Int): CropState {
        val s = scale(viewport, srcW, srcH, state.zoom)
        return clamp(CropState(state.zoom, state.x - dx / s / srcW, state.y - dy / s / srcH), srcW, srcH)
    }

    /**
     * 以视口内一点 ([focalX], [focalY]，视口像素) 为不动点把缩放改为 [newZoom]（滑块用视口中心，捏合用双指中心）。
     * 缩放后重新夹取，使图片仍覆盖视口。
     */
    fun zoomAbout(
        state: CropState,
        newZoom: Double,
        focalX: Double,
        focalY: Double,
        viewport: Double,
        srcW: Int,
        srcH: Int,
    ): CropState {
        val zoom = clampZoom(newZoom)
        val oldScale = scale(viewport, srcW, srcH, state.zoom)
        val newScale = scale(viewport, srcW, srcH, zoom)
        // 焦点下的源图像素坐标保持不变。
        val pivotX = state.x * srcW + focalX / oldScale
        val pivotY = state.y * srcH + focalY / oldScale
        val left = pivotX - focalX / newScale
        val top = pivotY - focalY / newScale
        return clamp(CropState(zoom, left / srcW, top / srcH), srcW, srcH)
    }

    /** 线上裁剪框：`x = left / W`、`y = top / H`、`size = 1 / z`（`x`、`y` 严格小于 1，`size ∈ (0, 1]`）。 */
    fun toCrop(state: CropState, srcW: Int, srcH: Int): AvatarCrop {
        val c = clamp(state, srcW, srcH)
        val below1 = 1.0.nextDown()
        return AvatarCrop(c.x.coerceIn(0.0, below1), c.y.coerceIn(0.0, below1), (1.0 / c.zoom).coerceAtMost(1.0))
    }

    /**
     * 预览缩小的采样倍数：2 的幂，使解码后最长边 ≤ [maxEdge]（`BitmapFactory.Options.inSampleSize` 语义）。
     */
    fun previewSampleSize(srcW: Int, srcH: Int, maxEdge: Int): Int {
        var sample = 1
        val longest = max(srcW, srcH)
        while ((longest + sample - 1) / sample > maxEdge) sample *= 2
        return sample
    }

    /**
     * 声明尺寸 ([declaredW]×[declaredH]) 的横竖与实际解码出的已摆正预览 ([previewW]×[previewH]) 相反时交换宽高；
     * 任一方为方形（无法判断方向）时保持原样。返回摆正后的 (W, H)。
     */
    fun orientedSize(declaredW: Int, declaredH: Int, previewW: Int, previewH: Int): Pair<Int, Int> {
        val declared = declaredW.compareTo(declaredH)
        val preview = previewW.compareTo(previewH)
        return if (declared * preview < 0) declaredH to declaredW else declaredW to declaredH
    }
}
