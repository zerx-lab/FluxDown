package com.fluxdown.core.bridge

/**
 * 界面引擎（NSH）报告的错误是否已经让它停下。事件处理里的异常与单次调用超时只报告，引擎继续跑；
 * 内存耗尽或超过配额会停掉引擎，画面留在原地但不再响应，外壳要重新载入界面。
 */
object EngineFault {
    /** NSH 0.11 停机消息的固定片段。 */
    private val MARKERS = listOf("was stopped", "out of memory")
    private const val SUMMARY_LENGTH = 200

    fun isFatal(message: String): Boolean = MARKERS.any { message.contains(it, ignoreCase = true) }

    /** 日志用摘要：只取首行并截断。堆栈与其余内容可能带用户数据。 */
    fun summary(message: String): String = message.lineSequence().first().take(SUMMARY_LENGTH)
}

/** 自动重新载入的次数限制：短时间内反复停机说明重载救不回来，改由用户决定。 */
class ReloadBudget {
    private val recent = ArrayDeque<Long>()

    /** [now] 是单调时钟的毫秒数。 */
    fun allows(now: Long): Boolean {
        while (recent.isNotEmpty() && now - recent.first() > WINDOW_MS) recent.removeFirst()
        if (recent.size >= LIMIT) return false
        recent.addLast(now)
        return true
    }

    private companion object {
        const val LIMIT = 2
        const val WINDOW_MS = 60_000L
    }
}
