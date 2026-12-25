package com.fluxdown.app.files

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.os.TransactionTooLargeException
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import com.fluxdown.app.R
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.failure
import com.fluxdown.core.bridge.BridgeException
import java.util.UUID
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withTimeoutOrNull

/**
 * 打开系统分享面板并等待用户选择。
 *
 * @return 用户选了某个目标（或 Android 15+ 的复制、编辑）为 true，直接关闭面板为 false。
 */
internal suspend fun HostContext.shareAndAwait(send: Intent): Boolean {
    val chosen = CompletableDeferred<Unit>()
    val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            chosen.complete(Unit)
        }
    }
    val action = "${app.packageName}.SHARE_CHOSEN.${UUID.randomUUID()}"
    ContextCompat.registerReceiver(app, receiver, IntentFilter(action), ContextCompat.RECEIVER_NOT_EXPORTED)
    try {
        val callback = PendingIntent.getBroadcast(
            app,
            0,
            Intent(action).setPackage(app.packageName),
            // 只需要「选过了」这个信号，不需要系统回填选了谁。
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT,
        ).intentSender
        val chooser = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM) {
            Intent.createChooser(send, null).putExtra(Intent.EXTRA_CHOOSER_RESULT_INTENT_SENDER, callback)
        } else {
            Intent.createChooser(send, null, callback)
        }
        return coroutineScope {
            val sheet = async { ui.launch(ActivityResultContracts.StartActivityForResult(), chooser) }
            // 面板可能等目标应用关闭才返回结果，所以选中即算完成。
            select {
                chosen.onAwait { true }
                sheet.onAwait { withTimeoutOrNull(CHOSEN_GRACE_MS) { chosen.await() } != null }
            }.also { sheet.cancel() }
        }
    } catch (e: RuntimeException) {
        // 系统对一次跨进程传递有约 1 MB 的上限，几百个长路径就会超过。
        if (generateSequence<Throwable>(e) { it.cause }.none { it is TransactionTooLargeException }) throw e
        throw app.failure(BridgeException.Code.INVALID_ARGUMENT, "too many files to share at once", R.string.appShareTooMany, cause = e)
    } finally {
        app.unregisterReceiver(receiver)
    }
}

/** 选中广播与面板关闭的先后没有保证。 */
private const val CHOSEN_GRACE_MS = 500L
