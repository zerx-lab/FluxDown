package com.fluxdown.core.media

/** EXIF 方向对应的摆正变换：先顺时针旋转 [rotation] 度，再按 [flipX] 水平镜像。 */
enum class ExifTransform(val rotation: Int, val flipX: Boolean) {
    None(0, false),
    Mirror(0, true),
    Rotate180(180, false),
    Rotate180Mirror(180, true),
    Rotate90Mirror(90, true),
    Rotate90(90, false),
    Rotate270Mirror(270, true),
    Rotate270(270, false);

    val swapsDimensions: Boolean get() = rotation == 90 || rotation == 270

    companion object {
        /** [orientation] 是 EXIF 的 1–8；其他值当作不需要变换。 */
        fun of(orientation: Int): ExifTransform = entries.getOrElse(orientation - 1) { None }
    }
}
