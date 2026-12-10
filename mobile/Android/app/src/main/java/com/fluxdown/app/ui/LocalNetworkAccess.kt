package com.fluxdown.app.ui

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.ContextCompat
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.protocol.DispatchTarget
import kotlinx.coroutines.CompletableDeferred

/** `Manifest.permission.ACCESS_LOCAL_NETWORK`：API 37 才有的常量，这里按名字引用，低版本系统上不会用到。 */
private const val LOCAL_NETWORK_PERMISSION = "android.permission.ACCESS_LOCAL_NETWORK"

/**
 * 局域网访问授权（Android 17+）。targetSdk 37 起，未授予 `ACCESS_LOCAL_NETWORK` 时系统在网络栈里拦掉本应用与
 * 局域网地址之间的全部流量，Rust 侧的 socket 也一样：TCP 表现为连接超时，UDP / mDNS 为 EPERM。
 * 更低版本的系统没有这项权限，局域网访问随 INTERNET 放行。
 */
internal fun hasLocalNetworkAccess(context: Context): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN ||
        ContextCompat.checkSelfPermission(context, LOCAL_NETWORK_PERMISSION) == PackageManager.PERMISSION_GRANTED

/** A remote host dispatches through its own network; Android's permission only gates the local agent. */
internal fun DispatchTarget.requiresLocalNetworkAccess(host: HostRef): Boolean =
    host is HostRef.Local && routesViaLink

/** 冷启动的自动询问是否已经发起过（进程级，仅主线程读写）。 */
private var startupAsked = false

/** 正在等待用户作答的系统授权框；同一发起点的并发调用共用它。 */
internal class LocalNetworkAnswer {
    var waiting: CompletableDeferred<Unit>? = null
}

/**
 * 局域网授权的发起点（仅主线程使用）：连接远端主机、局域网发现与配对之前先调用。
 * 用户拒绝时返回 false，由调用方决定是否继续。
 */
@Stable
internal class LocalNetworkAccess(
    private val context: Context,
    private val answer: LocalNetworkAnswer,
    private val request: () -> Unit,
) {
    /**
     * 已授权（或系统没有这项权限）立即返回 true；否则弹出系统授权框，等用户作答后返回结果。
     * 用户主动进入局域网功能时调用：每次都问，重复询问由系统限制（拒绝两次后不再弹框、立即返回）。
     */
    suspend fun ensure(): Boolean {
        if (hasLocalNetworkAccess(context)) return true
        val waiting = answer.waiting ?: CompletableDeferred<Unit>().also { fresh ->
            answer.waiting = fresh
            request()
        }
        waiting.await()
        return hasLocalNetworkAccess(context)
    }

    /** 冷启动的自动询问（恢复上次的远端主机、回连已配对设备）：每个进程至多一次，界面重建不重复打扰。 */
    suspend fun ensureAtStartup(): Boolean {
        if (hasLocalNetworkAccess(context)) return true
        if (startupAsked) return false
        startupAsked = true
        return ensure()
    }
}

/** 当前界面的局域网授权发起点（见 [LocalNetworkAccess]）。 */
@Composable
internal fun rememberLocalNetworkAccess(): LocalNetworkAccess {
    val context = LocalContext.current.applicationContext
    val answer = remember { LocalNetworkAnswer() }
    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        answer.waiting?.complete(Unit)
        answer.waiting = null
    }
    return remember(context, launcher) {
        LocalNetworkAccess(context, answer) { launcher.launch(LOCAL_NETWORK_PERMISSION) }
    }
}
