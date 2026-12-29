package com.fluxdown.app.service

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.edit
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostLink
import com.fluxdown.core.bridge.BridgeErrors
import com.fluxdown.core.format.FileSizeUnits
import com.fluxdown.core.format.Format
import com.fluxdown.core.format.SpeedUnit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/** 契约 §3.8：任务通知，以及本机下载前台服务的启动。与界面是否存活无关。 */
class NotificationDomain(private val host: HostContext) : HostDomain {
    private val notices = Notices(host.app)
    internal val taskNotices = TaskNotices(host, notices)

    override fun register(calls: CallRegistry) {
        calls.on("notify.test") { mapOf("delivered" to taskNotices.sendTest()) }
    }

    override fun start() {
        notices.ensureChannels()
        notices.clearOrphanedCards()
        val scope = host.scope
        scope.launch { host.hosts.notices.collect(taskNotices::onNotice) }
        scope.launch { cancelStaleResults(host.hosts.local) }
        scope.launch {
            host.hosts.current.collectLatest { link -> if (link !== host.hosts.local) cancelStaleResults(link) }
        }
        scope.launch { followDisplayPreferences() }
        scope.launch {
            // 渠道名称跟随应用内语言。
            host.prefs.values.map { it["mobile.locale"] }.distinctUntilChanged().drop(1).collect { notices.ensureChannels() }
        }

        val busy = host.localActivity.map { it.transfersFiles }.distinctUntilChanged()
        scope.launch { busy.collect { if (it) DownloadService.start(host.app, "local activity") } }
        scope.launch {
            // 读取媒体信息之类不到一秒，不为它闪一条通知；离开应用后的几秒内系统仍允许启动。
            host.localActivity.map { it.localWork > 0 }.distinctUntilChanged().collectLatest { working ->
                if (!working) return@collectLatest
                delay(SHORT_WORK_MS)
                DownloadService.start(host.app, "local work")
            }
        }
        scope.launch {
            // Android 12+ 会拒绝后台启动，Android 15+ 会在时长用完后停止服务：回到前台时补上。
            host.ui.foreground.collect { visible ->
                if (visible && host.localActivity.value.busy) DownloadService.start(host.app, "returned to foreground")
            }
        }
        scope.launch {
            // 外部下载确认窗随时会关闭，在它上面询问得不到答复。
            combine(host.ui.mainVisible, busy) { visible, working -> visible && working }
                .distinctUntilChanged()
                .collect { if (it) askPermissionOnce() }
        }
    }

    /** 任务重新变为活跃时撤掉它之前的完成、失败与已暂停通知。 */
    private suspend fun cancelStaleResults(link: HostLink) {
        var active = emptySet<String>()
        link.state.map { state -> state.transfers.mapTo(HashSet()) { it.taskId } }
            .distinctUntilChanged()
            .collect { now ->
                for (taskId in now) if (taskId !in active) taskNotices.onRestarted(link.hostId, taskId)
                active = now
            }
    }

    private suspend fun followDisplayPreferences() {
        host.prefs.values.collect { values ->
            Format.speedUnit = SpeedUnit.of(values["mobile.speed_unit"] as? String)
            Format.fileSizeUnits = FileSizeUnits.of(values["appearance.file_size_units"] as? String)
        }
    }

    /** Android 13+：首次有本机下载且主界面可见时请求一次通知权限；拒绝后下载照常，不再自动询问。 */
    private suspend fun askPermissionOnce() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val permission = Manifest.permission.POST_NOTIFICATIONS
        if (host.app.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) return
        val state = host.app.getSharedPreferences("fluxdown_service", Context.MODE_PRIVATE)
        if (state.getBoolean(KEY_ASKED, false)) return
        val granted = try {
            host.ui.launch(ActivityResultContracts.RequestPermission(), permission)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // 窗口在询问期间关闭：没有得到答复，下次可见时再问。
            AppDiagnostics.event("notification permission not answered: ${BridgeErrors.code(e)}")
            return
        }
        state.edit { putBoolean(KEY_ASKED, true) }
        // 服务已在前台时，下一次刷新才会显示通知；立即触发一次。
        if (granted && host.localActivity.value.busy) DownloadService.start(host.app, "notifications allowed")
    }

    private companion object {
        const val KEY_ASKED = "notif_permission_asked"
        const val SHORT_WORK_MS = 1_000L
    }
}
