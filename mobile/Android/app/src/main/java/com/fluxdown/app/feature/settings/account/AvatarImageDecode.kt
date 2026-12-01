package com.fluxdown.app.feature.settings.account

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.graphics.Matrix
import android.media.ExifInterface
import android.os.Build
import androidx.annotation.RequiresApi
import com.fluxdown.core.protocol.AvatarCropMath
import java.io.ByteArrayInputStream
import java.io.IOException
import java.nio.ByteBuffer

/* 头像裁剪的源图：解码为「已按 EXIF 方向摆正」的预览位图，并给出摆正后的原图尺寸（线上 crop 的坐标系）。 */

/** 预览位图长边上限（像素）：控制内存，裁剪精度由原图尺寸换算，与预览尺寸无关。 */
internal const val AVATAR_PREVIEW_MAX_EDGE: Int = 1024

/**
 * 裁剪对话框的输入：[bytes] 为用户所选原始字节（原样上传，agent 负责解码重编码）；
 * [preview] 已摆正且长边 ≤ [AVATAR_PREVIEW_MAX_EDGE]；[width] / [height] 是**摆正后的原图**像素尺寸（不是预览尺寸）。
 */
internal class AvatarCropSource(
    val bytes: ByteArray,
    val preview: Bitmap,
    val width: Int,
    val height: Int,
)

/** EXIF 方向 → 摆正所需变换：先顺时针旋转 [rotation] 度，再按 [flipX] 水平镜像。1 / 未知 = 无变换。 */
internal class ExifTransform(val rotation: Int, val flipX: Boolean) {
    /** 90° / 270° 变换会交换宽高。 */
    val swapsDimensions: Boolean get() = rotation == 90 || rotation == 270

    val isIdentity: Boolean get() = rotation == 0 && !flipX

    companion object {
        fun of(orientation: Int): ExifTransform = when (orientation) {
            2 -> ExifTransform(0, true)
            3 -> ExifTransform(180, false)
            4 -> ExifTransform(180, true)
            5 -> ExifTransform(90, true)
            6 -> ExifTransform(90, false)
            7 -> ExifTransform(270, true)
            8 -> ExifTransform(270, false)
            else -> ExifTransform(0, false)
        }
    }
}

/**
 * 解码所选图片字节；无法解码 / 尺寸非法返回 null（调用方提示「图片不受支持」）。阻塞，须在 IO 线程调用。
 * API 28+ 用 `ImageDecoder`（输出与 `info.size` 均已摆正）；26–27 用 `BitmapFactory` + EXIF 手动摆正。
 */
internal fun decodeAvatarSource(bytes: ByteArray): AvatarCropSource? = try {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) decodeWithImageDecoder(bytes) else decodeWithBitmapFactory(bytes)
} catch (_: IOException) {
    null
} catch (_: RuntimeException) {
    null
}

@RequiresApi(Build.VERSION_CODES.P)
private fun decodeWithImageDecoder(bytes: ByteArray): AvatarCropSource? {
    var width = 0
    var height = 0
    val preview = ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { decoder, info, _ ->
        width = info.size.width
        height = info.size.height
        if (width > 0 && height > 0) {
            decoder.setTargetSampleSize(AvatarCropMath.previewSampleSize(width, height, AVATAR_PREVIEW_MAX_EDGE))
        }
    }
    if (width <= 0 || height <= 0) return null
    // 不依赖 info.size 是否已摆正：以实际解码出的（已摆正）预览位图横竖为准。
    val (w, h) = AvatarCropMath.orientedSize(width, height, preview.width, preview.height)
    return AvatarCropSource(bytes, preview, w, h)
}

private fun decodeWithBitmapFactory(bytes: ByteArray): AvatarCropSource? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    val transform = ExifTransform.of(readExifOrientation(bytes))
    val sample = AvatarCropMath.previewSampleSize(bounds.outWidth, bounds.outHeight, AVATAR_PREVIEW_MAX_EDGE)
    val raw = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
        ?: return null
    val preview = if (transform.isIdentity) raw else applyExif(raw, transform)
    val width = if (transform.swapsDimensions) bounds.outHeight else bounds.outWidth
    val height = if (transform.swapsDimensions) bounds.outWidth else bounds.outHeight
    return AvatarCropSource(bytes, preview, width, height)
}

private fun readExifOrientation(bytes: ByteArray): Int = try {
    ByteArrayInputStream(bytes).use { ExifInterface(it).getAttributeInt(ExifInterface.TAG_ORIENTATION, 1) }
} catch (_: IOException) {
    1
}

private fun applyExif(src: Bitmap, transform: ExifTransform): Bitmap {
    val matrix = Matrix().apply {
        postRotate(transform.rotation.toFloat())
        if (transform.flipX) postScale(-1f, 1f)
    }
    val out = Bitmap.createBitmap(src, 0, 0, src.width, src.height, matrix, true)
    if (out !== src) src.recycle()
    return out
}
