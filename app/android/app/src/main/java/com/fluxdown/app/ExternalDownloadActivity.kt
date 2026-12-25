package com.fluxdown.app

import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.provider.Settings
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.FrameLayout
import android.widget.ProgressBar
import com.fluxdown.app.capture.CaptureDomain
import com.fluxdown.app.capture.CaptureWindow
import com.fluxdown.app.capture.IntentReader
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.NshActivity
import com.fluxdown.app.host.domain
import com.fluxdown.app.i18n.str

/**
 * 外部下载入口。类名与清单里的两个别名都不能改：浏览器按组件名保存用户选过的下载器。
 *
 * 透明窗口、独立任务、不进最近任务：只在来源应用上方弹出确认，关闭后露出来源应用。
 * 免打扰时不创建界面。识别与处理都在 [CaptureDomain]。
 */
class ExternalDownloadActivity : NshActivity(HostSurface.Kind.Capture) {
    private val capture by lazy { domain<CaptureDomain>() }

    private val captureWindow = object : CaptureWindow {
        /** 任务 id 在开机期间不重复，并且随窗口一起恢复。 */
        override val key by lazy {
            "${Settings.Global.getInt(contentResolver, Settings.Global.BOOT_COUNT, 0)}:$taskId"
        }

        override fun showWaiting() {
            if (surface != null || isFinishing) return
            val progress = ProgressBar(this@ExternalDownloadActivity)
            progress.contentDescription = str(R.string.mobileHostConnConnecting)
            setContentView(
                FrameLayout(this@ExternalDownloadActivity).apply {
                    addView(progress, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER))
                },
            )
        }

        override fun showConfirmation() {
            if (!isFinishing) showSurface()
        }

        override fun close() = finishAndRemoveTask()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pending = intent.action == ACTION_PENDING
        if (!pending) AppDiagnostics.event("capture: open ${IntentReader.describe(intent)}")
        capture.attach(captureWindow, if (pending) null else IntentReader.read(intent))
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (isFinishing) {
            // 本窗口马上销毁，交给它的内容会一起作废。来源授予的读取权限在销毁前仍可转交。
            AppDiagnostics.event("capture: reopening, window is closing")
            startActivity(
                Intent(intent).setClass(this, ExternalDownloadActivity::class.java)
                    .setFlags((intent.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION) or Intent.FLAG_ACTIVITY_NEW_TASK),
            )
            return
        }
        setIntent(intent)
        if (intent.action == ACTION_PENDING) return
        AppDiagnostics.event("capture: next ${IntentReader.describe(intent)}")
        capture.accept(IntentReader.read(intent))
    }

    /** 结束时在这里就断开：下一个窗口可能先于本窗口的 `onDestroy` 创建。 */
    override fun onPause() {
        super.onPause()
        if (isFinishing) capture.detach(captureWindow, finishing = true)
    }

    override fun onDestroy() {
        capture.detach(captureWindow, finishing = isFinishing)
        super.onDestroy()
    }

    internal companion object {
        /** 内容已经在进程内排队，只需要窗口。其他应用发来时没有排队的内容，窗口随即关闭。 */
        private const val ACTION_PENDING = "com.fluxdown.app.action.PENDING_CAPTURE"

        fun pendingIntent(context: Context): Intent =
            Intent(context, ExternalDownloadActivity::class.java).setAction(ACTION_PENDING).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}
