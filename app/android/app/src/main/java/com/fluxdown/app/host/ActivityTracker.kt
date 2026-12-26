package com.fluxdown.app.host

import android.app.Activity
import android.app.Application
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContract
import androidx.activity.result.contract.ActivityResultContracts
import com.fluxdown.app.HomeActivity
import com.fluxdown.app.R
import com.fluxdown.core.bridge.BridgeException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.util.UUID

/** [AppUi]：前后台、当前 Activity 与全部界面都由 Activity 生命周期得出。 */
internal class ActivityTracker : AppUi, Application.ActivityLifecycleCallbacks {
    private class Waiter(val activity: Activity, val result: CompletableDeferred<*>)

    private val created = ArrayList<Activity>()

    /** 可见的 Activity，最近使用的在最后。 */
    private val started = ArrayList<Activity>()
    private val waiters = ArrayList<Waiter>()

    /** 系统同一时刻只受理一组权限请求，后来的会立刻得到「拒绝」，因此排队。 */
    private val permissionRequests = Mutex()

    private val anyVisible = MutableStateFlow(false)
    private val homeVisible = MutableStateFlow(false)

    override val foreground: StateFlow<Boolean> = anyVisible.asStateFlow()
    override val mainVisible: StateFlow<Boolean> = homeVisible.asStateFlow()

    override val activity: ComponentActivity?
        get() = started.lastOrNull { it is ComponentActivity && !it.isFinishing } as ComponentActivity?

    private val surfaces: List<NshSurface> get() = created.mapNotNull { (it as? NshActivity)?.nsh }

    override fun broadcast(event: String, data: Any?) {
        for (surface in surfaces) surface.send(event, data)
    }

    override fun sendToVisible(event: String, data: Any?): Boolean {
        val shown = surfaces.filter { it.kind == HostSurface.Kind.Main && it.visible.value && it.ready }
        for (surface in shown) surface.send(event, data)
        return shown.isNotEmpty()
    }

    override suspend fun <I, O> launch(contract: ActivityResultContract<I, O>, input: I): O =
        if (contract is ActivityResultContracts.RequestPermission) {
            permissionRequests.withLock { launchNow<I, O>(contract, input) }
        } else {
            launchNow<I, O>(contract, input)
        }

    private fun notInForeground(): BridgeException {
        val message = "the app is not in the foreground"
        // 一个窗口都没有时没有人看得到说明。
        return created.lastOrNull()?.failure(BridgeException.Code.UNAVAILABLE, message, R.string.appLeftForeground)
            ?: BridgeException(BridgeException.Code.UNAVAILABLE, message)
    }

    private suspend fun <I, O> launchNow(contract: ActivityResultContract<I, O>, input: I): O {
        val owner = activity ?: throw notInForeground()
        val result = CompletableDeferred<O>()
        val waiter = Waiter(owner, result)
        // 登记表随窗口状态保存。进程重启后键不能重复，否则上次选择器迟到的结果会交给新的请求。
        val launcher = owner.activityResultRegistry.register(UUID.randomUUID().toString(), contract) { result.complete(it) }
        waiters += waiter
        try {
            launcher.launch(input)
            return result.await()
        } finally {
            waiters -= waiter
            launcher.unregister()
        }
    }

    override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {
        created += activity
    }

    override fun onActivityStarted(activity: Activity) {
        started += activity
        visibilityChanged()
    }

    override fun onActivityResumed(activity: Activity) {
        started -= activity
        started += activity
    }

    override fun onActivityPaused(activity: Activity) = Unit

    override fun onActivityStopped(activity: Activity) {
        started -= activity
        visibilityChanged()
    }

    override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) = Unit

    override fun onActivityDestroyed(activity: Activity) {
        created -= activity
        for (waiter in waiters.filter { it.activity === activity }) {
            waiter.result.completeExceptionally(BridgeException.cancelled())
        }
    }

    private fun visibilityChanged() {
        homeVisible.value = started.any { it is HomeActivity }
        anyVisible.value = started.isNotEmpty()
    }
}
