package com.fluxdown.app.service

import android.content.Context
import android.net.wifi.WifiManager
import android.os.PowerManager
import android.os.SystemClock
import com.fluxdown.app.diag.AppDiagnostics

/**
 * 熄屏后继续传输所需的锁：前台服务本身不阻止 CPU 休眠，也不阻止 Wi-Fi 进入省电模式。
 * 只在主线程使用。
 */
internal class TransferLocks(context: Context) {
    private val app = context.applicationContext
    private var heldSinceMs = 0L

    private val cpu = app.getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, TAG)
        .apply { setReferenceCounted(false) }

    // 没有 Wi-Fi 硬件的设备（部分盒子、车机、虚拟机）为 null。
    // Android 14 起系统把它当作低延迟模式处理，没有其他可替代的模式。
    @Suppress("DEPRECATION")
    private val wifi: WifiManager.WifiLock? = app.getSystemService(WifiManager::class.java)
        ?.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, TAG)
        ?.apply { setReferenceCounted(false) }

    /** 持有或释放；持有期间须在 [RENEW_MS] 内再次调用续期。 */
    fun hold(needCpu: Boolean, needWifi: Boolean) {
        val wasHeld = cpu.isHeld
        if (needCpu) {
            cpu.acquire(TIMEOUT_MS)
            if (!wasHeld) heldSinceMs = SystemClock.elapsedRealtime()
        } else if (wasHeld) {
            cpu.release()
            val seconds = (SystemClock.elapsedRealtime() - heldSinceMs) / 1000
            AppDiagnostics.event("download wake lock released after ${seconds}s")
        }
        if (wifi == null) return
        if (needWifi) {
            if (!wifi.isHeld) wifi.acquire()
        } else if (wifi.isHeld) {
            wifi.release()
        }
    }

    fun release() = hold(needCpu = false, needWifi = false)

    companion object {
        private const val TAG = "FluxDown:download"
        private const val TIMEOUT_MS = 10 * 60_000L
        const val RENEW_MS = 5 * 60_000L
    }
}
