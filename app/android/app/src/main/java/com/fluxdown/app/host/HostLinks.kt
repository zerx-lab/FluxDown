package com.fluxdown.app.host

import android.app.Application
import android.net.ConnectivityManager
import android.net.Network
import com.fluxdown.app.data.SavedHosts
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.files.defaultLocalSaveDir
import com.fluxdown.app.system.LocalNetworkAccess
import com.fluxdown.bridge.FluxBridge
import com.fluxdown.bridge.LocalEngine
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.host.HostSession
import com.fluxdown.core.store.HostOccurrence
import com.fluxdown.core.store.SavedHost
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.File

/**
 * 全部主机连接，按主机共享。本机与当前主机由外壳一直持有：没有界面时通知与前台服务照常工作。
 * 其他主机的连接在最后一个界面会话关闭后断开。当前主机与各连接用的地址、密钥跟随 [roster]。
 */
internal class HostLinks(
    private val app: Application,
    private val scope: CoroutineScope,
    private val roster: SavedHosts,
    private val ui: AppUi,
    private val localNetwork: LocalNetworkAccess,
) : Hosts {
    private val links = HashMap<String, SharedLink>()
    private val happened = MutableSharedFlow<HostNotice>(extraBufferCapacity = 64)
    private val foregroundSync = Mutex()

    override val local: SharedLink = acquire(LOCAL_HOST_ID)

    private val selected = MutableStateFlow(acquire(roster.roster.value.currentId))
    override val current: StateFlow<HostLink> = selected.asStateFlow()

    override val notices: SharedFlow<HostNotice> = happened.asSharedFlow()

    val sessions = UiSessions(scope, this)

    fun start() {
        scope.launch { followRoster() }
        scope.launch { logConnection("local", local) }
        scope.launch { selected.collectLatest { if (it !== local) logConnection("remote", it) } }
        if (localNetwork.isMissing) scope.launch { allowPairedDevices() }
        scope.launch {
            ui.foreground.collect { visible ->
                if (visible) scope.launch { startLocal() }
                syncForeground()
            }
        }
        watchNetwork()
    }

    override fun saved(hostId: String): SavedHost? = roster.roster.value.record(hostId)?.host

    override fun link(sessionId: String): HostLink = sessions.link(sessionId)

    override suspend fun accessKey(hostId: String): String? = roster.accessKey(hostId)

    /** 用完调用 [release]。 */
    fun acquire(hostId: String): SharedLink {
        val link = links[hostId] ?: run {
            if (hostId != LOCAL_HOST_ID && saved(hostId) == null) {
                throw HostException(HostErrorCode.NotFound, message = "host not found")
            }
            SharedLink(hostId, scope, { connect(hostId) }, ::announce).also { links[hostId] = it }
        }
        link.users++
        return link
    }

    fun release(link: SharedLink) {
        if (--link.users > 0) return
        links.remove(link.hostId, link)
        link.disconnect()
    }

    private suspend fun announce(link: SharedLink, occurrence: HostOccurrence) {
        if (link === local || link === selected.value) happened.emit(HostNotice(link.hostId, occurrence))
    }

    private suspend fun followRoster() {
        var previous = roster.roster.value
        roster.roster.collect { next ->
            for (link in links.values.toList()) {
                val before = previous.record(link.hostId)
                val after = next.record(link.hostId)
                val sameAccess = before?.host?.endpoint == after?.host?.endpoint && before?.sealedKey == after?.sealedKey
                if (!sameAccess) link.disconnect()
            }
            previous = next
            if (next.currentId != selected.value.hostId) {
                val left = selected.value
                selected.value = acquire(next.currentId)
                release(left)
            }
        }
    }

    /** 引擎启动后自动回连已配对的设备，它们也在局域网里。 */
    private suspend fun allowPairedDevices() {
        local.state.first { state -> state.linkDevices.any { !it.revoked } }
        ui.mainVisible.first { it }
        localNetwork.requestOnce()
    }

    private suspend fun startLocal() {
        try {
            local.session()
        } catch (_: HostException) {
            // 原因随连接状态记入诊断日志；界面打开本机会话时会再试，并把原因显示给用户。
        }
    }

    private suspend fun logConnection(kind: String, link: HostLink) =
        link.state.map { it.connection.label }.distinctUntilChanged().collect { AppDiagnostics.event("$kind host: $it") }

    private suspend fun connect(hostId: String): HostSession {
        if (hostId != LOCAL_HOST_ID) {
            localNetwork.requestOnce()
            val (endpoint, key) = credentials(hostId)
            return FluxBridge.openRemote(endpoint, key)
        }
        val engine = withContext(Dispatchers.IO) {
            LocalEngine(
                dataDir = File(app.filesDir, "fluxdown").apply { mkdirs() }.path,
                saveDir = defaultLocalSaveDir(app).apply { mkdirs() }.path,
                deviceName = deviceName(app),
                externalLogDir = AppDiagnostics.externalLogRoot?.path,
            )
        }
        val session = FluxBridge.openLocal(engine)
        // 引擎启动后按前台工作；启动期间可能已经退到后台。
        syncForeground()
        return session
    }

    /** 每次都取最新值并排队：引擎启动与切换前后台同时发生时，最后生效的仍是现在的状态。 */
    private suspend fun syncForeground() = foregroundSync.withLock {
        try {
            FluxBridge.setForeground(ui.foreground.value)
        } catch (e: HostException) {
            AppDiagnostics.event("cannot report the foreground state: ${e.code.wire}")
        }
    }

    /** 换了网络就立即重连，不等退避结束。已连上的会话不受影响。 */
    private fun watchNetwork() {
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                scope.launch { for (link in links.values) if (link !== local) link.retryNow() }
            }
        }
        try {
            app.getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(callback)
        } catch (e: SecurityException) {
            // Android 11 部分系统版本的缺陷：声明了权限仍然拒绝。只损失提前重连。
            AppDiagnostics.failure("cannot watch the default network", e)
        }
    }
}
