package com.fluxdown.app.service

import android.app.Activity
import android.app.PendingIntent
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.widget.Toast
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.files.contentUri
import com.fluxdown.app.files.directViewIntent
import com.fluxdown.app.files.localEntry
import com.fluxdown.app.files.requireReadable
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.OpenIntents
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.notify.CompletionNotice
import com.fluxdown.core.notify.LocalProduct

/**
 * 本机「下载完成」通知的落点，自身无界面（`Theme.NoDisplay`），不导出。
 *
 * 通知不直接指向查看文件的应用：发出之后文件可能已被删除或移走，那样会停在对方的报错页。这里先查一次，
 * 能打开就直接打开，否则进任务详情并说明原因。APK 由此进入系统安装程序，「安装未知应用」的授权由它引导，
 * 它按发起的应用判断，因此必须由本应用的界面拉起。
 */
class OpenResultActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val taskId = intent.getStringExtra(EXTRA_TASK).orEmpty()
        // 点按钮时系统不会自动移除通知。
        Notices(this).cancel(intent.getStringExtra(EXTRA_TAG), Notices.EVENT_ID)
        val path = intent.getStringExtra(EXTRA_PATH)
        if (path == null) showTask(taskId) else openFile(path, taskId)
        // 独立任务只作跳板，只 finish() 会在最近任务里留下空卡。
        finishAndRemoveTask()
    }

    private fun openFile(path: String, taskId: String) {
        val result = LocalResult.inspect(this, path)
        val reason = when (CompletionNotice.landing(result.product)) {
            CompletionNotice.Landing.File -> if (start(result.view)) return else str(R.string.mobileNoAppToOpen)
            CompletionNotice.Landing.Task -> null
            CompletionNotice.Landing.TaskWithReason -> result.reason
        }
        showTask(taskId)
        reason?.let { Toast.makeText(applicationContext, it, Toast.LENGTH_LONG).show() }
    }

    private fun start(view: Intent?): Boolean = try {
        view?.let(::startActivity) != null
    } catch (e: ActivityNotFoundException) {
        notOpened(e)
    } catch (e: SecurityException) {
        notOpened(e)
    }

    private fun notOpened(e: Exception): Boolean {
        AppDiagnostics.event("cannot open the result from its notification: ${e.javaClass.simpleName}")
        return false
    }

    private fun showTask(taskId: String) = startActivity(OpenIntents.taskIntent(this, LOCAL_HOST_ID, taskId))

    companion object {
        private const val ACTION_OPEN = "com.fluxdown.app.action.OPEN_RESULT"
        private const val ACTION_TASK = "com.fluxdown.app.action.SHOW_RESULT_TASK"
        private const val EXTRA_PATH = "com.fluxdown.app.extra.PATH"
        private const val EXTRA_TASK = "com.fluxdown.app.extra.TASK_ID"
        private const val EXTRA_TAG = "com.fluxdown.app.extra.NOTICE_TAG"

        /** 打开成品；[tag] 是所在通知的 tag，点按后移除。 */
        internal fun openFile(context: Context, path: String, taskId: String, tag: String): PendingIntent =
            pending(context, ACTION_OPEN, path, taskId, tag)

        /** 进任务详情，并移除所在的通知。 */
        internal fun showTask(context: Context, taskId: String, tag: String): PendingIntent =
            pending(context, ACTION_TASK, null, taskId, tag)

        private fun pending(context: Context, action: String, path: String?, taskId: String, tag: String): PendingIntent =
            PendingIntent.getActivity(
                context,
                0,
                Intent(context, OpenResultActivity::class.java)
                    .setAction(action)
                    .setData(Notices.identity("notice", tag))
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    .putExtra(EXTRA_PATH, path)
                    .putExtra(EXTRA_TASK, taskId)
                    .putExtra(EXTRA_TAG, tag),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
    }
}

/** 查一次成品：[view] 只在能直接打开时有，[reason] 是不能打开时给用户看的原因。 */
internal class LocalResult private constructor(val product: LocalProduct, val view: Intent? = null, val reason: String? = null) {
    companion object {
        fun inspect(context: Context, path: String): LocalResult = try {
            val entry = context.localEntry(path)
            if (entry.isDirectory) {
                LocalResult(LocalProduct.Folder)
            } else {
                context.requireReadable(entry.file)
                val view = directViewIntent(context, entry.file)
                when {
                    view != null -> LocalResult(LocalProduct.Openable, view = view)
                    contentUri(context, entry.file) == null ->
                        LocalResult(LocalProduct.Unshareable, reason = context.str(R.string.mobileOpenFileFailed))
                    else -> LocalResult(LocalProduct.Unrecognized, reason = context.str(R.string.mobileNoAppToOpen))
                }
            }
        } catch (e: BridgeException) {
            AppDiagnostics.event("download result is unavailable: ${e.code}")
            LocalResult(LocalProduct.Unavailable, reason = e.text ?: context.str(R.string.mobileOpenFileFailed))
        }
    }
}
