package com.fluxdown.core.media

import kotlin.math.max

/** 头像预览解码用的尺寸计算；裁剪框由界面计算。 */
object AvatarPreview {
    /** 预览最长边（契约 `image.pickAvatar`）。 */
    const val MAX_EDGE = 1024

    /** 采样倍数：2 的幂，使解码后最长边 ≤ [maxEdge]（`BitmapFactory.Options.inSampleSize` 语义）。 */
    fun sampleSize(srcW: Int, srcH: Int, maxEdge: Int = MAX_EDGE): Int {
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
