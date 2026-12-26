package com.fluxdown.core.capture

/** 界面处理完一次唤起的结果（契约 §3.7 `capture.done`）。无论哪一种，这次唤起都不再交给界面。 */
enum class CaptureResult(val wire: String) {
    Created("created"),
    Dismissed("dismissed"),
    Failed("failed"),

    /** 请求已经发出，用户没有等到答复就关掉了：任务可能已建，也可能稍后才建。 */
    Uncertain("uncertain");

    /** 只有用户放弃时才能丢掉种子内容；其余情况提交过程可能还在用。 */
    val releasesTorrents: Boolean get() = this == Dismissed

    companion object {
        fun of(wire: String): CaptureResult? = entries.firstOrNull { it.wire == wire }
    }
}
