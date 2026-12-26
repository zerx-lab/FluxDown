package com.fluxdown.core.diag

import java.util.concurrent.atomic.AtomicBoolean

/**
 * 决定一份日志什么时候发布到共享目录。
 *
 * 只由外部的事触发：有新内容、[publishPending]（例如退到后台）、[restart]（重新授权）。失败后自己不定时重试，
 * 目录被删除或存储写满时，空闲的应用不会反复写盘；[RETRY_MS] 只是失败后再试的最短间隔。
 *
 * 除 [changed] 与 [failed] 可在任意线程使用外，都在发布线程调用。
 *
 * @param clock 毫秒，须与 [later] 用同一时钟。
 * @param later 过这么多毫秒后在发布线程执行。
 * @param onRecovered 失败之后第一次成功：目录又能写了。
 * @param publish 写出最新内容，失败时抛出。
 */
class LogPublisher(
    private val clock: () -> Long,
    private val later: (delayMillis: Long, action: () -> Unit) -> Unit,
    private val onFailure: (Exception) -> Unit,
    private val onRecovered: () -> Unit,
    private val publish: () -> Unit,
) {
    /** 有还没发布的内容；进程启动时视为有。 */
    private val pending = AtomicBoolean(true)
    private val arranged = AtomicBoolean()

    @Volatile
    private var retryAt: Long? = null

    /** 最近一次发布失败，之后还没有成功过。 */
    @Volatile
    var failed = false
        private set

    /** 有新内容：第一次变化之后 [BATCH_MS] 发布，期间的变化合成一批。 */
    fun changed() {
        pending.set(true)
        arrange(maxOf(BATCH_MS, untilRetry()))
    }

    /** 立即发布还没发布的内容；离上次失败太近时推迟到最短间隔之后。 */
    fun publishPending() {
        if (!pending.get()) return
        val wait = untilRetry()
        if (wait > 0) arrange(wait) else attempt()
    }

    /** 不管有没有新内容、刚才是否失败，立即发布一次。 */
    fun publishNow() = attempt()

    /** 目录换了或重新授权：忘掉之前的失败，全部重新发布。 */
    fun restart() {
        forgetFailure()
        attempt()
    }

    /** 之前的失败不再算数，例如授权已被撤销。 */
    fun forgetFailure() {
        failed = false
        retryAt = null
    }

    private fun attempt() {
        // 先清除：写出期间到达的内容留给下一次。
        pending.set(false)
        try {
            publish()
        } catch (e: Exception) {
            // 存储被卸载、目录被删除或提供者崩溃时会抛出各种异常；不能影响启动，也不能盖过正在处理的崩溃。
            pending.set(true)
            retryAt = clock() + RETRY_MS
            failed = true
            onFailure(e)
            return
        }
        val recovered = failed
        forgetFailure()
        if (recovered) onRecovered()
    }

    private fun arrange(delayMillis: Long) {
        if (!arranged.compareAndSet(false, true)) return
        later(delayMillis) {
            arranged.set(false)
            publishPending()
        }
    }

    private fun untilRetry(): Long = retryAt?.let { it - clock() } ?: 0

    companion object {
        const val BATCH_MS = 20_000L
        const val RETRY_MS = 60_000L
    }
}
