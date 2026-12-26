package com.fluxdown.core.media

/**
 * 可以扫描的二维码图片：四周带静区，每个模块放大成整数个像素，边缘保持锐利。
 *
 * @param minEdge 图片边长的下限（像素），向上取到模块数的整数倍。
 */
class QrPicture(private val matrix: QrMatrix, minEdge: Int) {
    /** 含静区的每边模块数。 */
    val modules: Int = matrix.size + 2 * QUIET_ZONE

    /** 图片边长（像素），是 [modules] 的整数倍。 */
    val edge: Int = modules * maxOf(1, (minEdge + modules - 1) / modules)

    /** 坐标含静区，静区总是浅色。 */
    fun isDark(x: Int, y: Int): Boolean = matrix[x - QUIET_ZONE, y - QUIET_ZONE]

    companion object {
        /** 规范要求四周至少留 4 个模块的空白。 */
        const val QUIET_ZONE = 4
    }
}
