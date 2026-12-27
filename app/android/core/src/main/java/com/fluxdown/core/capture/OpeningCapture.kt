package com.fluxdown.core.capture

/**
 * 打开窗口的那次唤起还有哪些请求等待确认。一次分享可能按设备规则拆成多个，全部收尾才算处理完：
 * 提前记下会让窗口重建后丢掉其余的。同一窗口后来收到的唤起不影响它。非线程安全。
 */
class OpeningCapture {
    private var windowKey: String? = null
    private val waiting = HashSet<String>()

    /** 打开 [windowKey] 的那次唤起交出了一个请求。 */
    fun offered(windowKey: String, requestId: String) {
        if (this.windowKey != windowKey) waiting.clear()
        this.windowKey = windowKey
        waiting += requestId
    }

    /** @return 这次唤起因此全部收尾时，应记为已处理的窗口；否则为 null。 */
    fun finished(requestId: String): String? = if (waiting.remove(requestId) && waiting.isEmpty()) windowKey else null
}
