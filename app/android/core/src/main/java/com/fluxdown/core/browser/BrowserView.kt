package com.fluxdown.core.browser

/** 网页滚动方向，供工具栏收起与出现；只在变化时给出。 */
class ScrollDirection(private val threshold: Int) {
    private var anchor = 0
    private var last: String? = null

    /**
     * @param byUser 手指、滚轮或按键引起的滚动。网页自己滚动只更新位置，工具栏不会无故收起。
     * @return 新的方向，没有变化时为 null。
     */
    fun moved(y: Int, atEnd: Boolean, byUser: Boolean): String? {
        val next = when {
            atEnd && y > 0 -> "end"
            y <= 0 -> "up"
            !byUser -> {
                anchor = y
                return null
            }
            y - anchor >= threshold -> "down"
            anchor - y >= threshold -> "up"
            else -> {
                // 沿当前方向继续时锚点跟着走，反向滚动才能立即算起。
                if ((last == "down" && y > anchor) || (last == "up" && y < anchor)) anchor = y
                return null
            }
        }
        anchor = y
        if (next == last) return null
        last = next
        return next
    }

    fun reset() {
        anchor = 0
        last = null
    }
}

/** 地址胶囊的安全状态。 */
enum class PageSecurity(val wire: String) {
    Secure("secure"), Insecure("insecure"), Invalid("invalid");

    companion object {
        /** [certificateAccepted]：用户选了「仅本次继续」的证书错误。 */
        fun of(url: String, certificateAccepted: Boolean): PageSecurity = when {
            certificateAccepted -> Invalid
            url.startsWith("https:", ignoreCase = true) || url.startsWith("about:", ignoreCase = true) -> Secure
            else -> Insecure
        }
    }
}

/** 桌面版网站：只换掉说明手机的部分，浏览器版本保持真实。 */
object UserAgents {
    private val PLATFORM = Regex("""\(Linux; [^)]*\)""")

    fun desktop(mobile: String): String =
        mobile.replaceFirst(PLATFORM, "(X11; Linux x86_64)").replace(" Version/4.0", "").replace(" Mobile ", " ")
}
