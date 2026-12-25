package com.fluxdown.app.host

/** 会话与协议调用（契约 §3.2）。 */
internal class SessionDomain(private val sessions: UiSessions) : HostDomain {
    override fun register(calls: CallRegistry) {
        calls.on("session.open") { args -> mapOf("sessionId" to sessions.open(this, args.string("hostId"))) }
        calls.on("session.close") { args -> sessions.close(args.string("sessionId")) }
        calls.on("session.retry") { args -> sessions.retry(args.string("sessionId")) }
        calls.on("core.invoke") { args ->
            sessions.invoke(args.string("sessionId"), args.string("method"), args.json("params"))
        }
    }

    override fun onSurfaceDestroyed(surface: HostSurface) = sessions.closeAll(surface)
}
