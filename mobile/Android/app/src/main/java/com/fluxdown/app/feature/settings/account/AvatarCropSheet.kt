package com.fluxdown.app.feature.settings.account

import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathFillType
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.protocol.AvatarCrop
import com.fluxdown.core.protocol.AvatarCropMath
import com.fluxdown.fluxui.controls.FluxSlider
import com.fluxdown.fluxui.theme.FluxText
import com.fluxdown.fluxui.theme.FluxTheme
import java.util.Locale
import kotlin.math.roundToInt

/** 圆外压暗：固定深色，亮暗主题下都要盖得住照片。 */
private val CropMaskColor = Color.Black.copy(alpha = 0.55f)

/** 视口边长上限（逻辑像素）；窄屏取可用宽度。 */
private val CropViewportMax = 320.dp

/**
 * 头像手动裁剪：正方形视口显示已摆正的预览图，圆形遮罩表示最终头像；拖动平移、双指捏合 / 滑块缩放（1×–4×）。
 * 换算全部在 [AvatarCropMath]（纯函数、可单测），这里只做手势与绘制。确认回调 [onConfirm] 给出线上 `crop`。
 */
@Composable
internal fun AvatarCropSheet(
    visible: Boolean,
    source: AvatarCropSource,
    readOnly: Boolean,
    onDismiss: () -> Unit,
    onConfirm: (AvatarCrop) -> Unit,
) {
    val c = FluxTheme.colors
    val t = FluxTheme.type
    val hint = str(R.string.accountAvatarCropHint)
    var crop by remember(source) { mutableStateOf(AvatarCropMath.initial(source.width, source.height)) }
    var viewport by remember(source) { mutableIntStateOf(0) }

    AccountSheet(
        visible = visible,
        title = str(R.string.accountAvatarCropTitle),
        onDismiss = onDismiss,
        confirmText = str(R.string.accountAvatarCropConfirm),
        canConfirm = viewport > 0,
        onConfirm = { onConfirm(AvatarCropMath.toCrop(crop, source.width, source.height)) },
        busy = false,
        readOnly = readOnly,
    ) {
        FluxText(hint, style = t.sm.copy(textAlign = TextAlign.Center), color = c.inkMuted, modifier = Modifier.fillMaxWidth())
        val image = remember(source) { source.preview.asImageBitmap() }
        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Box(
                Modifier
                    .widthIn(max = CropViewportMax)
                    .fillMaxWidth()
                    .aspectRatio(1f)
                    .clip(RoundedCornerShape(16.dp))
                    .onSizeChanged { viewport = it.width }
                    .semantics { contentDescription = hint }
                    .pointerInput(source) {
                        detectTransformGestures { centroid, pan, zoom, _ ->
                            val v = size.width.toDouble()
                            if (v <= 0.0) return@detectTransformGestures
                            var next = crop
                            if (zoom != 1f) {
                                next = AvatarCropMath.zoomAbout(
                                    next, next.zoom * zoom, centroid.x.toDouble(), centroid.y.toDouble(), v, source.width, source.height,
                                )
                            }
                            crop = AvatarCropMath.pan(next, pan.x.toDouble(), pan.y.toDouble(), v, source.width, source.height)
                        }
                    }
                    .drawWithCache {
                        val side = size.width
                        // 圆外压暗：整个视口减去内切圆（even-odd）。
                        val mask = Path().apply {
                            fillType = PathFillType.EvenOdd
                            addRect(Rect(0f, 0f, side, side))
                            addOval(Rect(0f, 0f, side, side))
                        }
                        val ring = 1.5.dp.toPx()
                        onDrawBehind {
                            val v = side.toDouble()
                            if (v > 0.0) {
                                val s = AvatarCropMath.scale(v, source.width, source.height, crop.zoom)
                                drawImage(
                                    image,
                                    dstOffset = IntOffset(
                                        AvatarCropMath.offsetX(crop, v, source.width, source.height).roundToInt(),
                                        AvatarCropMath.offsetY(crop, v, source.width, source.height).roundToInt(),
                                    ),
                                    dstSize = IntSize((source.width * s).roundToInt(), (source.height * s).roundToInt()),
                                    filterQuality = FilterQuality.Medium,
                                )
                            }
                            drawPath(mask, CropMaskColor)
                            drawCircle(Color.White.copy(alpha = 0.85f), radius = side / 2f - ring / 2f, center = Offset(side / 2f, side / 2f), style = Stroke(ring))
                        }
                    },
            )
        }
        FluxSlider(
            value = crop.zoom.toFloat(),
            onValueChange = { value ->
                val v = viewport.toDouble()
                if (v > 0.0) {
                    crop = AvatarCropMath.zoomAbout(crop, value.toDouble(), v / 2, v / 2, v, source.width, source.height)
                }
            },
            range = AvatarCropMath.MIN_ZOOM.toFloat()..AvatarCropMath.MAX_ZOOM.toFloat(),
            modifier = Modifier.padding(top = 28.dp),
            format = { String.format(Locale.ROOT, "%.1f×", it) },
            label = str(R.string.accountAvatarCropZoom),
        )
    }
}
