package com.fluxdown.app.lan

import android.net.wifi.WifiManager
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostSurface
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * 契约 §3.10 的 `lan.browse.*`。发现由引擎完成，设备经 `agent.link` 事件到达界面；这里负责局域网权限与组播锁。
 * 没有锁，系统会在 Wi-Fi 省电时丢弃组播应答。锁耗电，只在正在查找的界面可见时持有。
 */
class LanDomain(private val host: HostContext) : HostDomain {
    private val browsing = HashMap<HostSurface, Job>()
    private val visible = HashSet<HostSurface>()

    /** 引擎正在为它查找的界面；没有局域网权限时不会开始。 */
    private val searching = HashSet<HostSurface>()
    private var held = false

    private val lock: WifiManager.MulticastLock? by lazy {
        host.app.getSystemService(WifiManager::class.java)
            ?.createMulticastLock("fluxdown-link-discovery")
            ?.apply { setReferenceCounted(false) }
    }

    override fun register(calls: CallRegistry) {
        // 用户作答之后才返回：界面随后让引擎开始查找，没有权限时引擎发不出查询。
        // 先登记再询问：等待期间离开页面，迟到的作答不会又拿起锁。
        calls.on("lan.browse.start") {
            start(this)
            host.localNetwork.request()
            if (this in browsing && !host.localNetwork.isMissing) {
                searching += this
                AppDiagnostics.power.discovery(true)
            }
        }
        calls.on("lan.browse.stop") { stop(this) }
    }

    override fun onSurfaceDestroyed(surface: HostSurface) = stop(surface)

    private fun start(surface: HostSurface) {
        if (surface in browsing) return
        browsing[surface] = surface.scope.launch {
            surface.visible.collect { shown ->
                if (shown) visible += surface else visible -= surface
                update()
            }
        }
    }

    private fun stop(surface: HostSurface) {
        browsing.remove(surface)?.cancel()
        visible -= surface
        searching -= surface
        AppDiagnostics.power.discovery(searching.isNotEmpty())
        update()
    }

    private fun update() {
        val needed = visible.isNotEmpty()
        if (needed == held) return
        try {
            if (needed) lock?.acquire() else lock?.release()
            held = needed
            if (lock != null) AppDiagnostics.power.multicastLock(held)
        } catch (_: SecurityException) {
            // 发现仍可能成功，也可以手动输入地址。
            AppDiagnostics.event("lan: multicast lock denied")
        }
    }
}
