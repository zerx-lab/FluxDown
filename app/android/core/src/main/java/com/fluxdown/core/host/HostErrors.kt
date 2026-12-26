package com.fluxdown.core.host

import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.jsonObject

/** 协议错误码；[wire] 与协议 `ApplicationErrorCode` 的拼写一致。 */
enum class HostErrorCode(val wire: String) {
    ProtocolIncompatible("protocolIncompatible"),
    Unauthorized("unauthorized"),
    InvalidArgument("invalidArgument"),
    NotFound("notFound"),
    Conflict("conflict"),
    Unavailable("unavailable"),
    Timeout("timeout"),
    Cancelled("cancelled"),
    Unsupported("unsupported"),
    Internal("internal"),
}

/**
 * 主机或核心给出的失败；[reason] 是 `ErrorReason` 的 wire 名。
 * [data] 是协议的 `RpcErrorData`，只有调用主机的失败才有，原样交给界面：它还要看
 * `field`、`dispatchNotDelivered` 等字段。
 */
class HostException(
    val code: HostErrorCode,
    val reason: String? = null,
    val retryable: Boolean = false,
    message: String? = null,
    cause: Throwable? = null,
    val data: JsonValue? = null,
) : Exception(message ?: reason ?: code.wire, cause) {
    companion object {
        /** 会话已关闭：请求没有发出，重发不会重复。 */
        fun sessionClosed(): HostException {
            val code = HostErrorCode.Unavailable
            return HostException(
                code,
                retryable = true,
                message = "session closed",
                data = jsonObject("code" to code.wire, "retryable" to true, "dispatchNotDelivered" to true),
            )
        }
    }
}
