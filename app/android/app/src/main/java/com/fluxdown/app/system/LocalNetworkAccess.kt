package com.fluxdown.app.system

import android.app.Application
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.edit
import com.fluxdown.app.host.AppUi
import com.fluxdown.core.bridge.BridgeException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async

/**
 * 局域网访问权限（Android 17 起）。没有它，系统拦掉应用与局域网地址之间的全部流量，引擎里的连接也一样，
 * 表现只是超时。因此连接其他主机、查找设备之前先询问。
 *
 * 用户拒绝不算错误：调用方照常继续，由连接自己的失败收尾。只在主线程使用。
 */
class LocalNetworkAccess(private val app: Application, private val scope: CoroutineScope, private val ui: AppUi) {
    private val state = app.getSharedPreferences("fluxdown_service", Context.MODE_PRIVATE)
    private var answer: Deferred<Unit>? = null
    private var askedAutomatically = false

    /** 需要这项权限而用户还没有授予。更低版本没有这项权限，局域网访问随 INTERNET 放行。 */
    val isMissing: Boolean
        get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.CINNAMON_BUN &&
            app.checkSelfPermission(PERMISSION) != PackageManager.PERMISSION_GRANTED

    /** 用户主动添加主机或查找设备时调用，等到用户作答。每次都问；拒绝两次后系统不再弹框，立即返回。 */
    suspend fun request() {
        if (!isMissing) return
        // 同时发起的共用一次询问；其中一个取消不影响其余。惰性启动：先记下再开始，立刻结束的也能清除。
        val pending = answer ?: scope.async(start = CoroutineStart.LAZY) { ask() }.also { answer = it }
        pending.await()
    }

    /** 自动连接时调用。只在主界面可见时询问，每个进程至多一次。 */
    suspend fun requestOnce() {
        if (askedAutomatically || !isMissing || !ui.mainVisible.value) return
        askedAutomatically = true
        request()
    }

    private suspend fun ask() {
        try {
            ui.launch(ActivityResultContracts.RequestPermission(), PERMISSION)
            state.edit { putBoolean(ASKED, true) }
        } catch (_: BridgeException) {
            // 没有窗口，或窗口在询问期间关闭：用户没有作答，不算问过。
        } finally {
            answer = null
        }
    }

    internal companion object {
        /** API 37 才有的常量，按名字引用。 */
        const val PERMISSION = "android.permission.ACCESS_LOCAL_NETWORK"

        /** 系统不提供「有没有问过」，只能自己记。 */
        const val ASKED = "local_network_permission_asked"
    }
}
