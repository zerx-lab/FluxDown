package com.fluxdown.core.files

import com.fluxdown.core.host.HostException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async

/**
 * 保证一个种子 token 至多建一次任务。
 *
 * 重复提交得到第一次的结果；只有确定没有建成时才允许重试。只在 [scope] 的线程上使用。
 */
class TorrentSubmissions(private val scope: CoroutineScope) {
    sealed interface Outcome {
        data class Created(val taskId: String) : Outcome

        /** 已经发出但没有收到答复：任务可能已建，不能重发。 */
        data class Unconfirmed(val error: HostException) : Outcome

        data class Failed(val error: Exception) : Outcome
    }

    private val outcomes = HashMap<String, Deferred<Outcome>>()

    /** 提交在 [scope] 里进行，调用方中途取消不影响它。 */
    suspend fun submit(token: String, create: suspend () -> String): Outcome {
        val running = outcomes[token] ?: scope.async { attempt(create) }.also { outcomes[token] = it }
        val outcome = running.await()
        if (outcome is Outcome.Failed && outcomes[token] === running) outcomes.remove(token)
        return outcome
    }

    private suspend fun attempt(create: suspend () -> String): Outcome = try {
        Outcome.Created(create())
    } catch (e: CancellationException) {
        throw e
    } catch (e: HostException) {
        if (e.reason == REPLY_LOST) Outcome.Unconfirmed(e) else Outcome.Failed(e)
    } catch (e: Exception) {
        Outcome.Failed(e)
    }

    private companion object {
        /** `ErrorReason::RpcReplyLost`。 */
        const val REPLY_LOST = "rpcReplyLost"
    }
}
