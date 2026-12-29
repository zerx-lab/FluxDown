package com.fluxdown.app.update

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.bool
import com.fluxdown.app.host.long
import com.fluxdown.app.host.string
import com.fluxdown.app.i18n.str
import com.fluxdown.bridge.FluxBridge
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.update.AppUpdateConfig
import com.fluxdown.core.update.AppUpdatePort
import com.fluxdown.core.update.AppUpdateSignal
import com.fluxdown.core.update.AppUpdateStatus
import com.fluxdown.core.update.UpdateFailure
import com.fluxdown.core.update.UpdatePhase
import com.fluxdown.core.update.UpdatePolicy
import com.fluxdown.core.update.toWire
import com.fluxdown.core.update.wire
import java.io.File
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 应用自更新。检查、下载、校验与安装对账的状态机在 Rust（[AppUpdatePort]）；这里决定何时自动检查与下载，
 * 并在用户要求安装时把包交给系统的安装程序。只在主线程使用。
 *
 * 交接后更新器停在 `installing`：安装成功时系统替换应用并结束进程，下次启动对账；安装程序关闭而进程仍在，
 * 只说明还没有被替换（也可能仍在后台安装），不当作失败，由用户决定重试或取消。
 */
internal class AppUpdates(private val host: HostContext) {
    private class ReadyPackage(val path: String, val version: String)

    private val app = host.app
    private val prefs = host.prefs
    private val env = InstallEnvironment(app)
    private val installer = ApkInstaller(app, env)
    private val notifier = UpdateNotifier(app)

    private val openLock = Mutex()
    private val checkLock = Mutex()
    private var opened: AppUpdatePort? = null

    /** 更新器启动之前为 null。 */
    private val status = MutableStateFlow<AppUpdateStatus?>(null)

    /** 用户已要求安装、校验也已通过的包；只在 `installing` 阶段有值。 */
    private val ready = MutableStateFlow<ReadyPackage?>(null)
    private val installerClosed = MutableStateFlow(false)

    private var installing: Deferred<Map<String, Any>>? = null
    private var interruptConfirmed = false

    /** 上个进程留下了没装完的包，更新器还没有重新找到它对应的版本。 */
    private var interrupted = false

    private val autoCheck: Boolean get() = prefs.bool(KEY_AUTO_CHECK, true)

    fun start() {
        val scope = host.scope
        scope.launch {
            combine(status.filterNotNull(), installerClosed, prefs.values) { status, closed, _ -> status.toWire(channel(), closed) }
                .distinctUntilChanged()
                .collect { host.ui.broadcast("update.changed", it) }
        }
        scope.launch {
            prefs.values.map { autoCheck }.distinctUntilChanged().collect { on ->
                withContext(Dispatchers.IO) { UpdateCheckJobService.sync(app, on) }
            }
        }
        scope.launch {
            host.ui.foreground.collect { visible -> if (visible) automatic() }
        }
    }

    // ── 界面的调用 ──

    suspend fun status(): JsonValue {
        port()
        return wire()
    }

    /** 立即检查，不受间隔限制。 */
    suspend fun check(): JsonValue {
        val port = port()
        leaveClosedInstaller(port)
        checkNow(port)
        return wire()
    }

    suspend fun download(): JsonValue {
        val port = port()
        // 用户又要它了：中断后可以自动接着下载。
        prefs.set(mapOf(KEY_DECLINED to null))
        leaveClosedInstaller(port)
        try {
            port.download()
        } finally {
            refresh(port)
        }
        return wire()
    }

    /** 停止下载，之后不再自动下载这个版本；已经交给安装程序时，放弃这次安装。 */
    suspend fun cancel(): JsonValue {
        val port = port()
        val current = refresh(port)
        when (current.phase) {
            UpdatePhase.Downloading -> {
                port.cancel()
                prefs.set(mapOf(KEY_DECLINED to current.latestVersion))
            }
            UpdatePhase.Installing -> port.reportInstallFailure(UpdateFailure.ElevationCancelled, "cancelled by the user")
            else -> Unit
        }
        refresh(port)
        return wire()
    }

    /** 安装程序关闭后用户改为重新检查或下载：结束那次安装，否则更新器停在 `installing`，不会响应。包仍然保留。 */
    private suspend fun leaveClosedInstaller(port: AppUpdatePort) {
        if (!installerClosed.value) return
        port.reportInstallFailure(UpdateFailure.ElevationCancelled, "installer closed")
        refresh(port)
    }

    suspend fun setChannel(value: String): JsonValue {
        if (value != UpdatePolicy.CHANNEL_STABLE && value != UpdatePolicy.CHANNEL_FRONTIER) {
            throw BridgeException.invalid("unknown update channel")
        }
        if (value != channel()) {
            prefs.set(mapOf(KEY_CHANNEL to value))
            // 渠道已经换好；检查失败（例如离线）由状态里的 failure 表达。
            attempt("check after channel change") { check() }
        }
        return status()
    }

    suspend fun skip(version: String) {
        prefs.set(mapOf(KEY_SKIPPED to version))
        notifier.cancel()
    }

    /**
     * 安装；包还没下载时先下载。安装会重启应用：本机还有下载时返回 `needsConfirm`，
     * 用户确认后再以 [confirmed] 调用。过程属于进程，界面重建不会中断。
     */
    suspend fun install(confirmed: Boolean, chooser: Boolean): Map<String, Any> {
        if (confirmed) interruptConfirmed = true else confirmationNeeded()?.let { return it }
        val running = installing?.takeIf { it.isActive } ?: host.scope.async { runInstall(chooser) }.also { installing = it }
        return running.await()
    }

    // ── 安装 ──

    private suspend fun runInstall(chooser: Boolean): Map<String, Any> {
        try {
            val port = port()
            if (refresh(port).phase != UpdatePhase.Installing) {
                prefs.set(mapOf(KEY_DECLINED to null))
                try {
                    port.install()
                } finally {
                    refresh(port)
                }
            }
            combine(status.filterNotNull(), ready) { status, ready ->
                ready != null || (status.phase != UpdatePhase.Downloading && status.phase != UpdatePhase.Installing)
            }.first { it }
            val target = ready.value ?: return notReady(refresh(port))
            // 下载更新包期间可能又开始了新的任务。
            if (!interruptConfirmed) confirmationNeeded()?.let { return it }
            return handOff(port, target, chooser)
        } finally {
            interruptConfirmed = false
        }
    }

    private fun confirmationNeeded(): Map<String, Any>? {
        val downloads = host.localActivity.value.let { it.active + it.waiting }
        return if (downloads > 0) mapOf("result" to "needsConfirm", "activeDownloads" to downloads) else null
    }

    private fun notReady(status: AppUpdateStatus): Map<String, Any> {
        val failure = status.failure
        if (failure == null || failure == UpdateFailure.ElevationCancelled) throw BridgeException.cancelled()
        return rejected(failure)
    }

    private fun rejected(failure: UpdateFailure) = mapOf("result" to "rejected", "reason" to failure.wire)

    private suspend fun handOff(port: AppUpdatePort, target: ReadyPackage, chooser: Boolean): Map<String, Any> {
        val intent = when (val outcome = installer.prepare(target.path, chooser)) {
            is InstallOutcome.Ready -> outcome.intent
            is InstallOutcome.Rejected -> return reject(port, target, outcome.failure, outcome.detail)
        }
        // 后台启动界面会被系统静默拦截。
        host.ui.foreground.first { it }
        installerClosed.value = false
        AppDiagnostics.event("update: hand off v${target.version}")
        val session = host.scope.async(start = CoroutineStart.UNDISPATCHED) { runInstaller(port, target, intent) }
        try {
            // 安装程序的界面一直开着；只等到能确定它有没有打开。
            withTimeoutOrNull(LAUNCH_GRACE_MS) { session.await() }
        } catch (e: ActivityNotFoundException) {
            return reject(port, target, UpdateFailure.Install, "no app can open the package")
        }
        return mapOf("result" to "handedOff")
    }

    /** 直到安装程序的界面关闭；安装成功时进程已被系统结束，不会返回。 */
    private suspend fun runInstaller(port: AppUpdatePort, target: ReadyPackage, intent: Intent) {
        try {
            host.ui.launch(ActivityResultContracts.StartActivityForResult(), intent)
        } catch (e: BridgeException) {
            // 等待期间本应用的窗口被回收：安装程序已经打开过，按已关闭处理。
            if (e.code != BridgeException.Code.CANCELLED) throw e
        }
        if (refresh(port).phase == UpdatePhase.Installing) {
            AppDiagnostics.event("update: installer closed, app not replaced (v${target.version})")
            installerClosed.value = true
        }
    }

    private suspend fun reject(port: AppUpdatePort, target: ReadyPackage, failure: UpdateFailure, detail: String): Map<String, Any> {
        AppDiagnostics.event("update: v${target.version} not installed: $failure ($detail)")
        port.reportInstallFailure(failure, detail)
        refresh(port)
        return rejected(failure)
    }

    // ── 自动检查与下载 ──

    /** 后台任务：检查，条件允许时下载并等待结束，再通知。 */
    suspend fun backgroundCheck() {
        if (!autoCheck) return
        if (automatic()) {
            withTimeoutOrNull(BACKGROUND_TIMEOUT_MS) { status.first { it?.phase != UpdatePhase.Downloading } }
        }
        val current = status.value ?: return
        // 应用可见时由界面提示。
        if (host.ui.foreground.value) return
        val notified = prefs.string(KEY_NOTIFIED).orEmpty()
        val skipped = prefs.string(KEY_SKIPPED).orEmpty()
        if (UpdatePolicy.shouldNotify(current, notified, skipped) && notifier.notify(current)) {
            prefs.set(mapOf(KEY_NOTIFIED to current.latestVersion))
        }
    }

    /** @return 是否正在下载更新。 */
    private suspend fun automatic(): Boolean = attempt("automatic update") {
        // 即使关闭了自动检查也要启动更新器：它负责核对上次安装的结果。
        val port = port()
        if (autoCheck) {
            val lastCheck = prefs.long(KEY_LAST_CHECK) ?: 0
            if (UpdatePolicy.shouldCheck(System.currentTimeMillis(), lastCheck, autoCheck = true, interrupted)) checkNow(port)
            autoDownload(port)
        }
        refresh(port).phase == UpdatePhase.Downloading
    } ?: false

    private suspend fun autoDownload(port: AppUpdatePort) {
        val allowed = UpdatePolicy.shouldAutoDownload(
            status = refresh(port),
            unmetered = isUnmetered(),
            wifiOnly = prefs.bool(KEY_WIFI_ONLY, true),
            declinedVersion = prefs.string(KEY_DECLINED).orEmpty(),
        )
        if (allowed) port.download()
    }

    /** 没有网络时视为计量网络。 */
    private fun isUnmetered(): Boolean {
        val connectivity = app.getSystemService(ConnectivityManager::class.java)
        return connectivity.getNetworkCapabilities(connectivity.activeNetwork)
            ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) == true
    }

    private suspend fun checkNow(port: AppUpdatePort) = checkLock.withLock {
        try {
            port.check(channel())
        } finally {
            refresh(port)
        }
        interrupted = false
        // 失败的检查（含离线）不计入间隔，下次回到前台再试。
        prefs.set(mapOf(KEY_LAST_CHECK to System.currentTimeMillis()))
    }

    /** 没有调用方等待结果的操作：失败已经体现在更新状态里，这里只留下记录。 */
    private suspend fun <T> attempt(what: String, block: suspend () -> T): T? = try {
        block()
    } catch (e: HostException) {
        AppDiagnostics.event("update: $what failed: ${e.code.wire}")
        null
    }

    // ── 更新器 ──

    /** 首次使用时启动更新器，并核对上次安装的结果。 */
    private suspend fun port(): AppUpdatePort = openLock.withLock {
        opened?.let { return it }
        val config = withContext(Dispatchers.IO) {
            AppUpdateConfig(app.noBackupFilesDir.path, env.currentVersion, env.supportedAbis, env.manualReason())
        }
        val port = FluxBridge.appUpdater(config)
        val installed = attempt("reconcile") { port.reconcile() }
        interrupted = refresh(port).phase == UpdatePhase.Idle && withContext(Dispatchers.IO) { hasLeftoverPackage() }
        opened = port
        host.scope.launch { attempt("signals") { follow(port) } }
        if (installed != null) {
            notifier.cancel()
            host.scope.launch { announceInstalled(installed) }
        }
        port
    }

    /** 更新器把每个版本的包放在 `updates/<版本>/`，装好之后整个删除。 */
    private fun hasLeftoverPackage(): Boolean =
        File(app.noBackupFilesDir, "updates").listFiles().orEmpty().any { it.isDirectory && !it.list().isNullOrEmpty() }

    private suspend fun follow(port: AppUpdatePort) = port.signals.collect { signal ->
        val current = refresh(port)
        if (signal is AppUpdateSignal.InstallRequested && current.phase == UpdatePhase.Installing) {
            ready.value = ReadyPackage(signal.packagePath, signal.version)
        }
    }

    /**
     * 读取更新器此刻的状态。动作的返回值与信号都可能晚于后来的变化才送到主线程，因此一律重新读取，
     * 不用它们携带的旧值。
     */
    private fun refresh(port: AppUpdatePort): AppUpdateStatus {
        val current = port.status()
        if (current.phase != UpdatePhase.Installing) {
            ready.value = null
            installerClosed.value = false
        }
        status.value = current
        return current
    }

    private suspend fun announceInstalled(version: String) {
        host.ui.foreground.first { it }
        Toast.makeText(app, app.str(R.string.updateInstalledToast, "v" to version), Toast.LENGTH_LONG).show()
    }

    private fun channel(): String = prefs.string(KEY_CHANNEL) ?: UpdatePolicy.defaultChannel(env.currentVersion)

    private fun wire(): JsonValue = checkNotNull(status.value).toWire(channel(), installerClosed.value)

    private companion object {
        const val KEY_AUTO_CHECK = "mobile.update_auto_check"
        const val KEY_WIFI_ONLY = "mobile.update_wifi_only"
        const val KEY_CHANNEL = "mobile.update_channel"
        const val KEY_LAST_CHECK = "mobile.update_last_check_ms"
        const val KEY_DECLINED = "mobile.update_declined_version"
        const val KEY_SKIPPED = "mobile.update_skipped_version"
        const val KEY_NOTIFIED = "mobile.update_notified_version"

        const val BACKGROUND_TIMEOUT_MS = 8L * 60 * 1000
        const val LAUNCH_GRACE_MS = 500L
    }
}
