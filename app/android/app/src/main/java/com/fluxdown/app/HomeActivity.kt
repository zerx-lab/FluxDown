package com.fluxdown.app

import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.view.View
import android.view.ViewTreeObserver
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.NshActivity
import com.fluxdown.app.host.OpenIntents

/** 主界面。不对外导出：桌面图标经 [MainActivity] 路由进来，系统通知直接指向这里。 */
class HomeActivity : NshActivity(HostSurface.Kind.Main) {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        showSurface()
        holdSplash()
        // 系统重建窗口、从最近任务重开时都带着原来的 Intent，那次点按已经处理过。
        val replayed = savedInstanceState != null || intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (!replayed) open(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        open(intent)
    }

    private fun open(intent: Intent) {
        OpenIntents.parse(intent)?.let { sendWhenReady("open", it) }
    }

    /** 界面就绪之前不画首帧，系统启动画面因此一直留着，不会先闪一屏空白。 */
    private fun holdSplash() {
        val content = findViewById<View>(android.R.id.content)
        val deadline = SystemClock.uptimeMillis() + SPLASH_LIMIT_MS
        content.viewTreeObserver.addOnPreDrawListener(
            object : ViewTreeObserver.OnPreDrawListener {
                override fun onPreDraw(): Boolean {
                    if (surface?.ready != true && SystemClock.uptimeMillis() < deadline) return false
                    content.viewTreeObserver.removeOnPreDrawListener(this)
                    return true
                }
            },
        )
    }

    private companion object {
        /** 界面起不来时不能一直停在启动画面。 */
        const val SPLASH_LIMIT_MS = 2_000L
    }
}
