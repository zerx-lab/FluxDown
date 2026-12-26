package com.fluxdown.app.host

import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.diag.LogRedactor
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** 界面自身：就绪声明与日志。 */
internal class InterfaceDomain : HostDomain {
    override fun register(calls: CallRegistry) {
        calls.on("app.ready") { (this as NshSurface).markReady() }
        calls.on("log.write") { args ->
            val level = args.string("level")
            if (level != "warn" && level != "error") throw BridgeException.invalid("level must be warn or error")
            val message = args.string("message").take(MAX_MESSAGE)
            // TSX 已保证内容不含查询、Cookie 与密钥；写盘前再过一遍脱敏规则。
            withContext(Dispatchers.IO) { AppDiagnostics.event("interface $level: ${LogRedactor.redact(message)}") }
        }
    }

    private companion object {
        const val MAX_MESSAGE = 2_000
    }
}
