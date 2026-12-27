package com.fluxdown.core.bridge

import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.jsonObjectOmitNulls
import java.io.FileNotFoundException
import java.io.IOException

/**
 * 外壳自己产生的失败；[code] 见契约 §3（协议错误码之外的几个在 [Code]）。
 *
 * [message] 写英文，只进日志。[text] 是已经本地化、可以直接显示的完整句子，只有比错误码说得更清楚时才给。
 */
class BridgeException(
    val code: String,
    message: String,
    val text: String? = null,
    cause: Throwable? = null,
) : Exception(message, cause) {
    object Code {
        /** 用户主动取消，界面不提示。 */
        const val CANCELLED = "cancelled"
        const val PERMISSION_DENIED = "permissionDenied"
        const val UNSUPPORTED = "unsupported"
        const val NOT_FOUND = "notFound"
        const val IO_ERROR = "ioError"
        const val INVALID_ARGUMENT = "invalidArgument"
        const val UNAVAILABLE = "unavailable"
        const val INTERNAL = "internal"
    }

    companion object {
        fun cancelled() = BridgeException(Code.CANCELLED, "cancelled")
        fun unsupported(what: String) = BridgeException(Code.UNSUPPORTED, "$what is not supported on this device")
        fun notFound(what: String) = BridgeException(Code.NOT_FOUND, "$what not found")
        fun invalid(what: String) = BridgeException(Code.INVALID_ARGUMENT, what)
    }
}

/** 失败交给界面的形状（契约 §3），调用被拒绝与事件里的 `failure` 共用。只有主机或核心给出的失败带 [data]。 */
data class Failure(val code: String, val message: String, val text: String? = null, val data: JsonValue? = null) {
    fun toWire(): JsonValue.Obj = jsonObjectOmitNulls("code" to code, "message" to message, "text" to text, "data" to data)
}

object BridgeErrors {
    /** Linux 的错误名见 `ErrnoException`，其后的说明见 `java.nio`。 */
    private val OUT_OF_SPACE = listOf("ENOSPC", "EDQUOT", "No space left on device", "Disk quota exceeded")

    /** 异常的 cause 可能成环。 */
    private const val MAX_CAUSES = 8

    /** [outOfSpace] 是本机空间不足时显示的句子：它比「不能保存某个文件」更有用，因此优先。 */
    fun failure(error: Throwable, outOfSpace: () -> String): Failure = when (error) {
        is HostException -> Failure(
            code = error.code.wire,
            message = error.message.orEmpty(),
            data = error.data ?: jsonObjectOmitNulls("reason" to error.reason, "retryable" to error.retryable),
        )
        else -> Failure(
            code = code(error),
            message = describe(error),
            text = if (isOutOfSpace(error)) outOfSpace() else (error as? BridgeException)?.text,
        )
    }

    fun code(error: Throwable): String = when (error) {
        is HostException -> error.code.wire
        is BridgeException -> error.code
        is FileNotFoundException -> BridgeException.Code.NOT_FOUND
        is IOException -> BridgeException.Code.IO_ERROR
        is SecurityException -> BridgeException.Code.PERMISSION_DENIED
        else -> BridgeException.Code.INTERNAL
    }

    fun isOutOfSpace(error: Throwable): Boolean = causes(error).any { cause ->
        cause.message?.let { message -> OUT_OF_SPACE.any { it in message } } == true
    }

    /** 连同内层的系统原文：最外层往往只说「不能保存」。重复的部分只留一次。 */
    fun describe(error: Throwable): String {
        val parts = ArrayList<String>()
        for (cause in causes(error)) {
            val part = cause.message?.ifEmpty { null } ?: cause::class.java.simpleName
            if (parts.none { part in it }) parts += part
        }
        return parts.joinToString(": ")
    }

    private fun causes(error: Throwable): Sequence<Throwable> = generateSequence(error) { it.cause }.take(MAX_CAUSES)
}
