package com.fluxdown.bridge

import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSignal
import com.fluxdown.core.host.HostSession as HostPort
import com.fluxdown.core.host.HostUpdateLink as HostUpdatePort
import com.fluxdown.core.host.WireStream as WirePort

/*
 * `:core` 端口在生成绑定上的实现。生成的对象释放之后再调用会抛 IllegalStateException，
 * 因此停止与释放在同一把锁里进行，重复停止是空操作。
 */

internal class RustHostSession(private val session: HostSession) : HostPort {
    @Volatile
    private var closed = false

    /** 关闭可能发生在两次等待之间：此时句柄已经释放，按会话结束处理。 */
    override suspend fun nextSignal(): HostSignal? = try {
        guarded { session.nextSignal() }?.toCore()
    } catch (e: HostException) {
        if (closed) null else throw e
    }

    override suspend fun invoke(method: String, paramsJson: String?): String =
        guarded { session.invoke(method, paramsJson) }

    override fun attachWire(): WirePort = guarded { RustWireStream(session.attachWire()) }

    @Synchronized
    override fun retryNow() {
        if (!closed) session.retryNow()
    }

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        session.disconnect()
        session.destroy()
    }
}

private class RustWireStream(private val stream: WireStream) : WirePort {
    private var closed = false

    override suspend fun nextBatch(): String? = guarded { stream.nextBatch() }

    @Synchronized
    override fun stop() {
        if (!closed) stream.stop()
    }

    @Synchronized
    override fun close() {
        closed = true
        stream.destroy()
    }
}

internal class RustHostUpdateLink(private val link: HostUpdateLink) : HostUpdatePort {
    private var closed = false

    override val hostVersion: String = link.host().serviceVersion
    override val hostIsNewer: Boolean = link.hostIsNewer()

    override suspend fun nextStatus(): String? = guarded { link.nextStatus() }
    override suspend fun check(channel: String?): String = guarded { link.check(channel) }
    override suspend fun install(): String = guarded { link.install() }
    override suspend fun cancel(): String = guarded { link.cancel() }

    @Synchronized
    override fun disconnect() {
        if (!closed) link.disconnect()
    }

    @Synchronized
    override fun close() {
        closed = true
        link.destroy()
    }
}
