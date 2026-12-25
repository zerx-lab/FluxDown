package com.fluxdown.app.host

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.TaskInfo
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostMirror
import com.fluxdown.core.store.HostOccurrence
import com.fluxdown.core.store.HostState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** 一个底层会话。连接自己与每个界面会话各持有一份，全部放开后才断开。只在主线程使用。 */
internal class SharedSession(val session: HostSession) {
    private var holders = 1

    fun retain(): SharedSession = apply { holders++ }

    fun release() {
        if (--holders == 0) session.close()
    }
}

/**
 * 一台主机的连接，由 [HostLinks] 创建与断开。底层会话结束后不再交给新的使用者，下次使用时重新打开；
 * 已经拿到旧会话的界面继续持有它，直到自己关闭。除 [HostLink] 的成员外只在主线程使用。
 */
internal class SharedLink(
    override val hostId: String,
    private val scope: CoroutineScope,
    private val connect: suspend () -> HostSession,
    private val announce: suspend (SharedLink, HostOccurrence) -> Unit,
) : HostLink {
    /** 外壳（本机与当前主机）与界面会话的持有数，由 [HostLinks] 维护。 */
    var users = 0

    private var current: SharedSession? = null
    private var opening: Deferred<Unit>? = null

    /** 每次 [disconnect] 加一：在那之前开始的连接作废。 */
    private var generation = 0

    /** [state] 取自哪个会话。旧会话排在后面的信号不能盖掉新会话的状态。 */
    @Volatile
    private var source: SharedSession? = null

    private val shown = MutableStateFlow(HostState())
    override val state: StateFlow<HostState> = shown.asStateFlow()

    // 以下与 shown 的写入只在 worker 上进行：10 万任务的快照不能占用主线程，次序也由它保证。
    private val worker = Dispatchers.Default.limitedParallelism(1)
    private val occurrences = ArrayList<HostOccurrence>()
    private val mirror = HostMirror { occurrences += it }

    override suspend fun session(): HostSession = withContext(Dispatchers.Main.immediate) { connected().session }

    override suspend fun task(taskId: String): TaskInfo? = withContext(worker) { mirror.task(taskId) }

    /** 给界面会话用的底层会话；用完由调用方 [SharedSession.release]。 */
    suspend fun share(): SharedSession = connected().retain()

    /** 界面的事件流先一步发现会话已经结束：不再交给新的使用者。 */
    fun retire(ended: SharedSession) {
        if (current === ended) current = null
    }

    fun retryNow() {
        current?.session?.retryNow()
    }

    /** 不再有人使用、地址或密钥变了、主机已删除。界面会话随之结束；之后再使用时按新的信息重新打开。 */
    fun disconnect() {
        generation++
        opening = null
        source = null
        scope.launch(worker) { if (source == null) shown.value = HostState() }
        current?.session?.close()
        current = null
    }

    private suspend fun connected(): SharedSession {
        while (true) {
            // 换了主机之后还拿着旧连接的调用方：再打开就没有人负责断开它了。
            if (users == 0) throw HostException(HostErrorCode.Unavailable, retryable = true, message = "host is no longer in use")
            current?.let { return it }
            // 惰性启动：先记下再开始，否则立刻失败的连接会在清除之后又被记下。
            val attempt = opening ?: open(generation).also { opening = it }
            attempt.await()
        }
    }

    /** 不随等待者取消：同一次连接可能有多个等待者。期间作废时正常返回，由等待者重新连接。 */
    private fun open(started: Int): Deferred<Unit> = scope.async(start = CoroutineStart.LAZY) {
        source = null
        withContext(worker) { shown.value = shown.value.copy(connection = Connection.Connecting, transfers = emptyList()) }
        val session = try {
            connect()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (generation != started) return@async
            opening = null
            val error = e as? HostException ?: HostException(HostErrorCode.Internal, message = "cannot open the host", cause = e)
            withContext(worker) { fail(error) }
            throw error
        }
        if (generation != started) {
            session.close()
            return@async
        }
        val opened = SharedSession(session)
        current = opened
        source = opened
        opening = null
        scope.launch { consume(opened) }
    }

    private suspend fun consume(opened: SharedSession) {
        try {
            withContext(worker) { follow(opened) }
        } finally {
            retire(opened)
            opened.release()
        }
    }

    /** 会话存续期间必须一直取信号，即使它已经不是 [source]。 */
    private suspend fun follow(opened: SharedSession) = coroutineScope {
        // 首个快照只作基线：地址可能已经换成另一台机器，不能与之前的任务比对。
        if (source === opened) mirror.apply(HostSignal.Stale, now())
        var publishing: Job? = null
        var failed = false
        while (true) {
            val signal = opened.session.nextSignal() ?: break
            if (source !== opened) continue
            failed = signal is HostSignal.Fatal
            if (mirror.apply(signal, now())) {
                publishing?.cancel()
                publishing = null
                shown.value = mirror.state()
            } else if (publishing == null) {
                publishing = launch {
                    delay(PROGRESS_INTERVAL_MS)
                    publishing = null
                    if (source === opened) shown.value = mirror.state()
                }
            }
            announceAll()
        }
        publishing?.cancel()
        if (source === opened && !failed) {
            fail(HostException(HostErrorCode.Unavailable, retryable = true, message = "session ended"))
        }
    }

    /** 状态先发布，再逐条通知：订阅者看到的状态不早于事件。 */
    private suspend fun announceAll() {
        if (occurrences.isEmpty()) return
        val happened = occurrences.toList()
        occurrences.clear()
        for (occurrence in happened) announce(this, occurrence)
    }

    private fun fail(error: HostException) {
        mirror.apply(HostSignal.Fatal(error), now())
        shown.value = mirror.state()
    }

    /** Unix 秒。 */
    private fun now(): Long = System.currentTimeMillis() / 1000

    private companion object {
        /** 进度与速度合并发布的间隔；任务增减、状态变化立即发布。 */
        const val PROGRESS_INTERVAL_MS = 500L
    }
}
