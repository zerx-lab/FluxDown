package com.fluxdown.core.capture

import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch

/**
 * 执行 [block]，返回它的任何失败，包括内存不足和内部某个已取消的工作抛出的取消；成功为 null。
 * 只有调用方自己被取消时才抛出。用在不能因为一个请求出错就停下的循环里。
 */
suspend fun attempt(block: suspend () -> Unit): Throwable? = try {
    block()
    null
} catch (e: Throwable) {
    currentCoroutineContext().ensureActive()
    e
}

/**
 * 对 0 until [count] 逐个执行 [run]，同时最多 [slots] 个。[run] 返回 false 表示这个名额收不回来
 * （线程还阻塞着，内存也没释放），不再用它；名额用完或 [mayStart] 为 false 时，剩下的不执行。
 *
 * 只能在单线程调度器上调用。
 */
suspend fun inSlots(count: Int, slots: Int, mayStart: () -> Boolean, run: suspend (Int) -> Boolean): Unit = coroutineScope {
    var next = 0
    repeat(minOf(slots, count)) {
        launch {
            while (next < count && mayStart()) {
                if (!run(next++)) break
            }
        }
    }
}
