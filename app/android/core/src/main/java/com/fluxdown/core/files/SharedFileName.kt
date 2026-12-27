package com.fluxdown.core.files

/** 分享出去的文件名：任何常见文件系统都能保存，也不会跳出所在目录。 */
object SharedFileName {
    /** 路径分隔符、Windows 保留字符、控制字符，以及会让扩展名显示错位的双向控制符。 */
    private val ILLEGAL = Regex("""[\\/:*?"<>|\p{Cntrl}\u200E\u200F\u202A-\u202E\u2066-\u2069]+""")

    /** 文件系统的上限是 255 字节，给扩展名和接收方追加的序号留出余量。 */
    private const val MAX_BYTES = 200

    /** [name] 与 [extension] 都不带点；[name] 清理后为空时用 [fallback]。 */
    fun of(name: String, extension: String, fallback: String): String {
        val clean = truncate(name.replace(ILLEGAL, "_").trim(::isEdge)).trimEnd(::isEdge)
        return "${clean.ifEmpty { fallback }}.$extension"
    }

    private fun isEdge(char: Char): Boolean = char == '_' || char == '.' || char.isWhitespace()

    /** 不截断代理对。 */
    private fun truncate(text: String): String {
        var bytes = 0
        var end = 0
        while (end < text.length) {
            val point = text.codePointAt(end)
            bytes += when {
                point < 0x80 -> 1
                point < 0x800 -> 2
                point < 0x10000 -> 3
                else -> 4
            }
            if (bytes > MAX_BYTES) break
            end += Character.charCount(point)
        }
        return text.substring(0, end)
    }
}
