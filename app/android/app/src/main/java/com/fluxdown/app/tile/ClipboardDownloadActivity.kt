package com.fluxdown.app.tile

import android.os.Bundle
import androidx.activity.ComponentActivity
import com.fluxdown.app.ExternalDownloadActivity
import com.fluxdown.app.capture.CaptureDomain
import com.fluxdown.app.capture.Clipboard
import com.fluxdown.app.host.domain

/**
 * 磁贴打开的透明窗口：获得焦点后读一次剪贴板，交给 [CaptureDomain]，再打开确认窗。
 * 不导出，其他应用不能借它读剪贴板或触发免打扰下载。
 */
class ClipboardDownloadActivity : ComponentActivity() {
    private var read = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // 已经读过又被系统重建：不再读第二次。
        if (savedInstanceState?.getBoolean(STATE_READ) == true) finishAndRemoveTask()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || read || isFinishing) return
        read = true
        domain<CaptureDomain>().offerClipboard(Clipboard.read(this))
        startActivity(ExternalDownloadActivity.pendingIntent(this))
        finishAndRemoveTask()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean(STATE_READ, read)
    }

    private companion object {
        const val STATE_READ = "read"
    }
}
