package com.fluxdown.core.i18n

/**
 * 应用语言标签（`assets/i18n` 的文件名，界面与偏好使用）与系统语言标签的互换。
 * 繁体中文在系统侧用 `zh-Hant`：资源目录与系统设置里列出的都是它，写 `zh-TW` 会让系统页面显示不出当前选中项。
 */
object LocaleTags {
    private const val TRADITIONAL = "zh-TW"
    private const val TRADITIONAL_SYSTEM = "zh-Hant"
    private val TRADITIONAL_SUBTAGS = setOf("hant", "tw", "hk", "mo")

    /** 系统给出的标签 → 应用语言标签；无法识别时为 null。 */
    fun fromSystem(tag: String?): String? {
        val parts = tag?.trim()?.split('-', '_')?.filter { it.isNotEmpty() }.orEmpty()
        val language = parts.firstOrNull()?.lowercase()?.takeIf { it != "und" } ?: return null
        return when (language) {
            "zh" -> if (parts.drop(1).any { it.lowercase() in TRADITIONAL_SUBTAGS }) TRADITIONAL else "zh"
            "pt" -> "pt-BR"
            // Android 对印尼语沿用旧代码。
            "in" -> "id"
            else -> language
        }
    }

    fun toSystem(tag: String): String = if (tag == TRADITIONAL) TRADITIONAL_SYSTEM else tag
}
