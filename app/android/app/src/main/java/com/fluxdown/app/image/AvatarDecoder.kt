package com.fluxdown.app.image

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorSpace
import android.graphics.ImageDecoder
import android.graphics.Matrix
import android.graphics.PorterDuff
import android.media.ExifInterface
import android.os.Build
import android.util.Base64
import androidx.annotation.RequiresApi
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.core.media.AvatarFormat
import com.fluxdown.core.media.AvatarPreview
import com.fluxdown.core.media.ExifTransform
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.nio.ByteBuffer

/**
 * 选好的头像。[upload] 是交给 `agent.profile.setAvatar` 的字节，[width] / [height] 是它摆正后的尺寸，
 * 裁剪区域按这个坐标系换算。预览已摆正，最长边不超过 [AvatarPreview.MAX_EDGE]，长宽比一致。
 */
internal class DecodedAvatar(val upload: ByteArray, val dataUrl: String, val width: Int, val height: Int)

/** [width] / [height] 是摆正后原图的尺寸，[bitmap] 可能经过缩小采样。 */
private class Decoded(val bitmap: Bitmap, val width: Int, val height: Int)

/** 转换后的最长边：头像最终只有 256 像素，更大只增加内存；agent 也不接受超过 8192 的图片。 */
private const val CONVERTED_MAX_EDGE = 4096

private val JPEG_QUALITIES = intArrayOf(92, 80, 65, 50, 30)

/**
 * agent 能解码的格式原样上传，其他格式（如 HEIC）先转成不超过 [maxBytes] 的 JPEG。
 * 无法解码、尺寸非法或内存不够时为 null。会阻塞，在后台线程调用。
 */
internal fun decodeAvatar(bytes: ByteArray, maxBytes: Int): DecodedAvatar? = try {
    val upload = if (AvatarFormat.isUploadable(bytes)) bytes else convertToJpeg(bytes, maxBytes)
    upload?.let(::preview)
} catch (e: IOException) {
    unreadable(e)
} catch (e: RuntimeException) {
    // 损坏的文件在部分系统的解码器里抛出各种运行时异常。
    unreadable(e)
} catch (e: OutOfMemoryError) {
    // 声明尺寸极大的图片；失败的只是这一次分配。
    unreadable(e)
}

private fun preview(upload: ByteArray): DecodedAvatar? {
    val decoded = decode(upload, AvatarPreview.MAX_EDGE) ?: return null
    try {
        return DecodedAvatar(upload, decoded.bitmap.toDataUrl(), decoded.width, decoded.height)
    } finally {
        decoded.bitmap.recycle()
    }
}

/** 像素已经摆正，写出的 JPEG 不带方向标记。 */
private fun convertToJpeg(bytes: ByteArray, maxBytes: Int): ByteArray? {
    val bitmap = decode(bytes, CONVERTED_MAX_EDGE)?.bitmap ?: return null
    try {
        // JPEG 没有透明度，不铺底色时透明处会变黑。
        if (bitmap.hasAlpha()) Canvas(bitmap).drawColor(Color.WHITE, PorterDuff.Mode.DST_OVER)
        for (quality in JPEG_QUALITIES) {
            val out = ByteArrayOutputStream()
            if (bitmap.compress(Bitmap.CompressFormat.JPEG, quality, out) && out.size() <= maxBytes) return out.toByteArray()
        }
        AppDiagnostics.event("avatar: converted image does not fit the upload limit")
        return null
    } finally {
        bitmap.recycle()
    }
}

private fun unreadable(error: Throwable): DecodedAvatar? {
    AppDiagnostics.event("avatar: image not readable (${error.javaClass.simpleName})")
    return null
}

/** 摆正并转为 sRGB（agent 不读色彩配置）；得到的位图可以直接绘制。 */
private fun decode(bytes: ByteArray, maxEdge: Int): Decoded? =
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) decodeOriented(bytes, maxEdge) else decodeWithExif(bytes, maxEdge)

/** `ImageDecoder` 自己按 EXIF 摆正；只有一部分数据的图片会抛 `DecodeException`。 */
@RequiresApi(Build.VERSION_CODES.P)
private fun decodeOriented(bytes: ByteArray, maxEdge: Int): Decoded {
    var width = 0
    var height = 0
    val bitmap = ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { decoder, info, _ ->
        width = info.size.width
        height = info.size.height
        // 硬件位图不能直接压缩。
        decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        decoder.isMutableRequired = true
        decoder.setTargetColorSpace(ColorSpace.get(ColorSpace.Named.SRGB))
        decoder.setTargetSampleSize(AvatarPreview.sampleSize(width, height, maxEdge))
    }
    // 各版本的 info.size 不一定已经摆正，以解码结果的横竖为准。
    val (w, h) = AvatarPreview.orientedSize(width, height, bitmap.width, bitmap.height)
    return Decoded(bitmap, w, h)
}

private fun decodeWithExif(bytes: ByteArray, maxEdge: Int): Decoded? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    val options = BitmapFactory.Options().apply {
        inSampleSize = AvatarPreview.sampleSize(bounds.outWidth, bounds.outHeight, maxEdge)
        inMutable = true
        inPreferredColorSpace = ColorSpace.get(ColorSpace.Named.SRGB)
    }
    val raw = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options) ?: return null
    val transform = exifTransform(bytes)
    val matrix = Matrix().apply {
        postRotate(transform.rotation.toFloat())
        if (transform.flipX) postScale(-1f, 1f)
    }
    val bitmap = Bitmap.createBitmap(raw, 0, 0, raw.width, raw.height, matrix, true)
    if (bitmap !== raw) raw.recycle()
    return if (transform.swapsDimensions) {
        Decoded(bitmap, bounds.outHeight, bounds.outWidth)
    } else {
        Decoded(bitmap, bounds.outWidth, bounds.outHeight)
    }
}

/** PNG、GIF 等没有 EXIF 的格式按原样显示。 */
private fun exifTransform(bytes: ByteArray): ExifTransform = try {
    val exif = ExifInterface(ByteArrayInputStream(bytes))
    ExifTransform.of(exif.getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL))
} catch (_: IOException) {
    ExifTransform.None
}

private fun Bitmap.toDataUrl(): String {
    val out = ByteArrayOutputStream()
    val mime = if (hasAlpha()) {
        compress(Bitmap.CompressFormat.PNG, 100, out)
        "image/png"
    } else {
        compress(Bitmap.CompressFormat.JPEG, 90, out)
        "image/jpeg"
    }
    return "data:$mime;base64,${Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP)}"
}
