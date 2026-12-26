package com.fluxdown.app.host

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import com.fluxdown.app.HomeActivity
import com.fluxdown.core.browser.BrowserLinks

/**
 * 点通知打开主界面的 Intent，以及它到 `open` 事件（契约 §3.7）的换算。
 *
 * Android 12 起禁止从通知经广播或服务中转再启动界面，因此都直接指向 [HomeActivity]。
 */
object OpenIntents {
    private const val ACTION_TASK = "com.fluxdown.app.action.OPEN_TASK"
    private const val ACTION_SELECTION = "com.fluxdown.app.action.OPEN_SELECTION"
    private const val ACTION_UPDATE = "com.fluxdown.app.action.OPEN_UPDATE"
    private const val ACTION_EXPORT = "com.fluxdown.app.action.OPEN_EXPORT"
    private const val ACTION_BROWSER = "com.fluxdown.app.action.OPEN_BROWSER"

    private const val EXTRA_HOST = "com.fluxdown.app.extra.HOST_ID"
    private const val EXTRA_TASK = "com.fluxdown.app.extra.TASK_ID"
    private const val EXTRA_REQUEST = "com.fluxdown.app.extra.REQUEST_ID"

    /**
     * 打开任务详情；[taskId] 为空时打开该主机的下载列表。
     * [identity] 区分内容不同的 PendingIntent：extras 不参与系统的比较。
     */
    fun task(context: Context, hostId: String, taskId: String, requestCode: Int, identity: Uri? = null): PendingIntent =
        pending(context, requestCode, taskIntent(context, hostId, taskId, identity))

    /** 同 [task]，由应用自己的 Activity 直接启动。 */
    fun taskIntent(context: Context, hostId: String, taskId: String, identity: Uri? = null): Intent =
        intent(context, ACTION_TASK, identity).putExtra(EXTRA_HOST, hostId).putExtra(EXTRA_TASK, taskId)

    /** 打开等待用户选择的请求（BT 文件、画质等）。 */
    fun selection(context: Context, hostId: String, requestId: String, requestCode: Int, identity: Uri? = null): PendingIntent =
        pending(
            context,
            requestCode,
            intent(context, ACTION_SELECTION, identity).putExtra(EXTRA_HOST, hostId).putExtra(EXTRA_REQUEST, requestId),
        )

    fun update(context: Context): PendingIntent = pending(context, 0, intent(context, ACTION_UPDATE, null))

    /** 打开「完成后复制」。 */
    fun export(context: Context): PendingIntent = pending(context, 0, intent(context, ACTION_EXPORT, null))

    /** 打开内置浏览器；[url] 为 null 时回到上次的标签页。 */
    fun browserIntent(context: Context, url: Uri?): Intent = intent(context, ACTION_BROWSER, url)

    /** `open` 事件的内容；不是由通知或浏览器入口打开时为 null。 */
    fun parse(intent: Intent): Map<String, Any?>? {
        val hostId = intent.getStringExtra(EXTRA_HOST) ?: LOCAL_HOST_ID
        return when (intent.action) {
            ACTION_TASK -> {
                val taskId = intent.getStringExtra(EXTRA_TASK)
                if (taskId.isNullOrEmpty()) {
                    mapOf("target" to "downloads", "hostId" to hostId)
                } else {
                    mapOf("target" to "task", "hostId" to hostId, "taskId" to taskId)
                }
            }
            ACTION_SELECTION -> intent.getStringExtra(EXTRA_REQUEST)?.let { requestId ->
                mapOf("target" to "selection", "hostId" to hostId, "requestId" to requestId)
            }
            ACTION_UPDATE -> mapOf("target" to "update")
            ACTION_BROWSER -> mapOf("target" to "browser", "url" to intent.dataString?.takeIf(BrowserLinks::isWebPage))
            // 只管本机的下载，看着别的主机时要先切回来。
            ACTION_EXPORT -> mapOf("target" to "export", "hostId" to LOCAL_HOST_ID)
            else -> null
        }
    }

    private fun intent(context: Context, action: String, identity: Uri?): Intent =
        Intent(context, HomeActivity::class.java)
            .setAction(action)
            .setData(identity)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    private fun pending(context: Context, requestCode: Int, intent: Intent): PendingIntent = PendingIntent.getActivity(
        context, requestCode, intent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
}
