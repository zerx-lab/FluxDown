package com.fluxdown.app.image

import android.graphics.Bitmap
import android.graphics.Color
import com.fluxdown.core.media.QrEncoder
import com.fluxdown.core.media.QrPicture
import java.io.ByteArrayOutputStream

/**
 * 二维码的 PNG，边长不小于 [minEdge] 像素；文字为空或超出容量时为 null。
 * 固定为白底黑码并自带静区，与界面主题无关，深色模式下也能扫。
 */
internal fun qrPng(text: String, minEdge: Int): ByteArray? {
    val picture = QrPicture(QrEncoder.encode(text) ?: return null, minEdge)
    val modules = picture.modules
    val pixels = IntArray(modules * modules) { i ->
        if (picture.isDark(i % modules, i / modules)) Color.BLACK else Color.WHITE
    }
    val small = Bitmap.createBitmap(pixels, modules, modules, Bitmap.Config.RGB_565)
    val image = Bitmap.createScaledBitmap(small, picture.edge, picture.edge, false)
    val out = ByteArrayOutputStream()
    image.compress(Bitmap.CompressFormat.PNG, 100, out)
    return out.toByteArray()
}
