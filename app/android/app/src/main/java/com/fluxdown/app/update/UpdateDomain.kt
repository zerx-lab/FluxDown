package com.fluxdown.app.update

import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain

/** 契约 §3.9：应用自身的更新，与当前主机无关。 */
class UpdateDomain(host: HostContext) : HostDomain {
    internal val updates = AppUpdates(host)

    override fun register(calls: CallRegistry) {
        calls.on("update.status") { updates.status() }
        calls.on("update.check") { updates.check() }
        calls.on("update.download") { updates.download() }
        calls.on("update.cancel") { updates.cancel() }
        calls.on("update.install") { args ->
            updates.install(confirmed = args.boolOrNull("confirmed") == true, chooser = args.boolOrNull("chooser") == true)
        }
        calls.on("update.setChannel") { args -> updates.setChannel(args.string("channel")) }
        calls.on("update.skip") { args -> updates.skip(args.string("version")) }
    }

    override fun start() = updates.start()
}
