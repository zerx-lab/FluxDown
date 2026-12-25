package com.fluxdown.app.diag

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.os.Build
import android.os.PowerManager
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.RequiresApi
import com.fluxdown.app.R
import com.fluxdown.app.files.hasSharedStorageAccess
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.failure
import com.fluxdown.app.system.Permissions
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.BridgeException.Code
import com.fluxdown.core.diag.SharedLogFiles
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** 契约 §3.10 的 `diagnostics.*`：这台手机的状态、日志导出，以及共享日志目录的授权。主机的检查项由界面用协议方法运行。 */
class DiagnosticsDomain(private val host: HostContext) : HostDomain {
    private val report = DeviceReport(host)
    private val logs = LogExporter(host, report)
    private val permissions = Permissions(host)

    override fun register(calls: CallRegistry) {
        calls.on("diagnostics.collect") {
            withContext(Dispatchers.IO) {
                val device = report.facts()
                mapOf("device" to device, "report" to report.text(device))
            }
        }
        calls.on("diagnostics.exportLogs") { args ->
            // 引擎打不开时界面没有会话编号，用 null 表示本机。
            val link = args.stringOrNull("sessionId")?.let(host.hosts::link) ?: host.hosts.local
            mapOf("completed" to logs.export(link))
        }
        calls.on("diagnostics.sharedLogs") { sharedLogs(withContext(Dispatchers.IO) { AppDiagnostics.sharedLogs.state() }) }
        calls.on("diagnostics.pickSharedLogs") { sharedLogs(pickSharedLogs(activity)) }
    }

    override fun start() {
        host.scope.launch {
            host.ui.foreground.drop(1).collect { visible ->
                AppDiagnostics.power.visible(visible)
                if (!visible) AppDiagnostics.sharedLogs.flush()
            }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) host.scope.launch { followThermalStatus() }
    }

    /** 只在可见或有本机下载、复制时监听：空闲时的温度变化与本应用无关，不为它唤醒进程和写日志。 */
    @RequiresApi(Build.VERSION_CODES.Q)
    private suspend fun followThermalStatus() {
        val power = host.app.getSystemService(PowerManager::class.java)
        combine(host.ui.foreground, host.localActivity) { visible, activity -> visible || activity.busy }
            .distinctUntilChanged()
            .collectLatest { working ->
                if (!working) return@collectLatest
                val listener = PowerManager.OnThermalStatusChangedListener(AppDiagnostics.power::thermal)
                AppDiagnostics.power.thermal(power.currentThermalStatus)
                power.addThermalStatusListener(host.app.mainExecutor, listener)
                try {
                    awaitCancellation()
                } finally {
                    power.removeThermalStatusListener(listener)
                }
            }
    }

    private fun sharedLogs(state: SharedDiagnosticLogs.State) =
        mapOf("state" to state.wire, "folder" to SharedDiagnosticLogs.FOLDER)

    /** 先建好目录，选择器直接停在它上面：用户不必自己逐级新建，授权也只给到这一个目录。 */
    private suspend fun pickSharedLogs(activity: Activity): SharedDiagnosticLogs.State {
        val app = host.app
        // Android 11 起不用权限就能在「Documents」里建文件夹。
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            permissions.request(activity, "allFiles")
            if (!hasSharedStorageAccess(app)) {
                throw app.failure(Code.PERMISSION_DENIED, "no storage permission", R.string.appFolderNeedsAccess)
            }
        }
        val created = withContext(Dispatchers.IO) { SharedLogFiles.create(SharedDiagnosticLogs.directory) }
            ?: throw app.failure(
                Code.IO_ERROR, "cannot create the shared log folder", R.string.mobileLocalFolderCreateFailed,
                "name" to SharedDiagnosticLogs.FOLDER,
            )
        // 授权还在、只是文件夹被删过：建好就恢复了，不用再选一次。
        if (AppDiagnostics.sharedLogs.authorized() == SharedDiagnosticLogs.State.Available) return SharedDiagnosticLogs.State.Available
        val tree = try {
            host.ui.launch(ActivityResultContracts.OpenDocumentTree(), SharedDiagnosticLogs.pickerStart)
        } catch (e: ActivityNotFoundException) {
            throw app.failure(Code.UNSUPPORTED, "no system file picker", R.string.mobileNoFilePicker, cause = e)
        }
        if (tree == null) {
            withContext(Dispatchers.IO) { created.forEach { it.delete() } }
            throw BridgeException.cancelled()
        }
        if (!SharedDiagnosticLogs.isLogTree(tree)) {
            throw app.failure(
                Code.INVALID_ARGUMENT, "not the shared log folder", R.string.appSharedLogsWrongFolder,
                "path" to SharedDiagnosticLogs.FOLDER,
            )
        }
        try {
            app.contentResolver.takePersistableUriPermission(
                tree, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION,
            )
        } catch (e: SecurityException) {
            throw app.failure(Code.PERMISSION_DENIED, "cannot keep access to the shared log folder", R.string.appSharedLogsUnavailable, cause = e)
        }
        return AppDiagnostics.sharedLogs.authorized()
    }
}
