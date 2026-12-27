package com.fluxdown.app

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import com.fluxdown.app.browser.BrowserEntry
import com.fluxdown.app.capture.IntentReader
import com.fluxdown.app.host.OpenIntents
import com.fluxdown.core.capture.IntentIntake

/**
 * 对外公开的稳定入口，类名不可改：桌面图标与固定快捷方式指向它，部分浏览器还按旧版保存的组件名把下载显式发给它。
 *
 * 自身无界面（`Theme.NoDisplay`）：单纯打开应用的 Intent 转给 [HomeActivity]，其余转给 [ExternalDownloadActivity]，
 * 随即连同自身任务一起移除。独立亲和性让它永远是自身任务的唯一 Activity，只 `finish()` 会在最近任务里留下空卡。
 */
class MainActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        forward(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        forward(intent)
    }

    private fun forward(source: Intent) {
        if (BrowserEntry.isEntry(source)) {
            startActivity(OpenIntents.browserIntent(this, source.data))
            finishAndRemoveTask()
            return
        }
        val launch = IntentIntake.isLaunch(IntentReader.read(source))
        val target = if (launch) HomeActivity::class.java else ExternalDownloadActivity::class.java
        val forwarded = Intent(source).setClass(this, target)
        // 系统把清单的 excludeFromRecents 写进了本 Intent；带过去会让主界面也从最近任务里消失。
        forwarded.removeFlags(Intent.FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS)
        startActivity(forwarded)
        finishAndRemoveTask()
    }
}
