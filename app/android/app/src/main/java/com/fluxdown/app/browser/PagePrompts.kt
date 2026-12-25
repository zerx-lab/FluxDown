package com.fluxdown.app.browser

import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.os.SystemClock
import android.provider.Settings
import android.text.InputType
import android.view.ContextThemeWrapper
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.Toast
import com.fluxdown.app.R
import com.fluxdown.app.host.WindowAppearance
import com.fluxdown.app.i18n.str
import com.fluxdown.app.system.packageUri
import com.fluxdown.core.browser.DialogGuard

/**
 * 网页触发、必须当场回答的系统对话框。每个回答恰好给一次；关闭对话框等于不同意。
 * 网页接连弹出时，对话框里多出「不再显示」与「关闭标签页」。
 */
internal class PagePrompts(private val page: BrowserPage) {
    val guard = DialogGuard()

    private val activity get() = page.activity

    /** 对话框与其中控件的外观，明暗跟随应用内的选择。 */
    private val themed get() = ContextThemeWrapper(activity, WindowAppearance.dialogTheme(activity))
    private val open = LinkedHashSet<Prompt>()
    private var hung: Prompt? = null

    private inner class Prompt(private val guarded: Boolean, private val mute: CheckBox?, private val answer: (Boolean) -> Unit) {
        lateinit var dialog: AlertDialog
        var accepted = false
        var closesTab = false

        fun finish() {
            if (!open.remove(this)) return
            if (guarded) guard.closed(SystemClock.elapsedRealtime())
            if (mute?.isChecked == true || closesTab) guard.mute()
            answer(accepted)
            if (closesTab) page.requestClose(blank = false)
        }
    }

    /** `alert`、`confirm` 与 `prompt`。[input] 是 `prompt` 的初始内容；[answer] 得到输入的文字，取消时为 null。 */
    fun script(site: String?, message: String?, cancelable: Boolean, input: String?, answer: (String?) -> Unit) {
        val field = input?.let { initial -> field(null, 0).apply { setText(initial.take(MAX_TEXT)) } }
        show(
            title = site,
            message = message?.take(MAX_TEXT),
            content = listOfNotNull(field),
            positive = R.string.confirm,
            negative = R.string.cancel.takeIf { cancelable },
        ) { accepted -> answer(if (accepted) field?.text?.toString().orEmpty() else null) }
    }

    fun permission(question: String, answer: (Boolean) -> Unit) {
        show(message = question, positive = R.string.appBrowserAllow, negative = R.string.appBrowserDeny, answer = answer)
    }

    /** 系统不再弹出授权框，只能由用户到系统设置里打开。 */
    fun permissionBlocked() {
        show(
            message = activity.str(R.string.appBrowserPermissionOff),
            positive = R.string.doctorActionOpenSettings,
            negative = R.string.cancel,
        ) { accepted ->
            if (accepted) {
                try {
                    activity.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri(activity)))
                } catch (_: ActivityNotFoundException) {
                    Toast.makeText(activity, activity.str(R.string.mobileNoSettingsApp), Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    /** 网站要求 HTTP 登录。[answer] 得到用户名与密码，取消时为 null。 */
    fun signIn(site: String, answer: (Pair<String, String>?) -> Unit) {
        val username = field(activity.str(R.string.proxyUsername), InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS)
        val password = field(activity.str(R.string.proxyPassword), InputType.TYPE_TEXT_VARIATION_PASSWORD)
        show(
            title = activity.str(R.string.appBrowserSignIn, "site" to site),
            content = listOf(username, password),
            positive = R.string.confirm,
            negative = R.string.cancel,
        ) { accepted -> answer(if (accepted) username.text.toString() to password.text.toString() else null) }
    }

    /** 刷新由提交表单得到的网页。 */
    fun resubmit(answer: (Boolean) -> Unit) {
        show(
            message = activity.str(R.string.appBrowserResubmit),
            positive = R.string.appBrowserResubmitGo,
            negative = R.string.cancel,
            answer = answer,
        )
    }

    /** 离开还有未保存内容的网页。 */
    fun leave(answer: (Boolean) -> Unit) {
        show(
            message = activity.str(R.string.appBrowserLeave),
            positive = R.string.appBrowserLeaveGo,
            negative = R.string.cancel,
            answer = answer,
        )
    }

    /** 网页一直没有响应；系统每隔几秒会再报一次，只留一个对话框。 */
    fun unresponsive(stop: () -> Unit) {
        if (hung != null) return
        hung = show(
            title = activity.str(R.string.appBrowserHung),
            message = activity.str(R.string.appBrowserHungDetail),
            positive = R.string.appBrowserHungStop,
            negative = R.string.appBrowserHungWait,
            guarded = false,
        ) { stops ->
            hung = null
            if (stops) stop()
        }
    }

    fun responsive() {
        hung?.dialog?.dismiss()
    }

    /** 网页即将销毁：先回答完再关掉对话框。 */
    fun release() {
        for (prompt in open.toList()) {
            prompt.dialog.setOnDismissListener(null)
            prompt.finish()
            prompt.dialog.dismiss()
        }
    }

    private fun show(
        title: String? = null,
        message: String? = null,
        content: List<View> = emptyList(),
        positive: Int,
        negative: Int?,
        guarded: Boolean = true,
        answer: (Boolean) -> Unit,
    ): Prompt? {
        val opening = if (guarded) guard.opening(SystemClock.elapsedRealtime()) else DialogGuard.Opening.Plain
        if (opening == DialogGuard.Opening.Suppressed) {
            answer(false)
            return null
        }
        val exit = opening == DialogGuard.Opening.WithExit
        val mute = if (exit) CheckBox(themed).apply { text = activity.str(R.string.appBrowserMute) } else null
        val prompt = Prompt(guarded, mute, answer)
        val builder = AlertDialog.Builder(activity, WindowAppearance.dialogTheme(activity))
            .setTitle(title)
            .setMessage(message)
            .setPositiveButton(activity.str(positive)) { _, _ -> prompt.accepted = true }
            .setOnDismissListener { prompt.finish() }
        if (negative != null) builder.setNegativeButton(activity.str(negative), null)
        if (exit) builder.setNeutralButton(activity.str(R.string.appBrowserCloseTab)) { _, _ -> prompt.closesTab = true }
        val views = content + listOfNotNull(mute)
        if (views.isNotEmpty()) builder.setView(column(views))
        prompt.dialog = builder.show()
        open += prompt
        return prompt
    }

    private fun column(views: List<View>) = LinearLayout(themed).apply {
        val padding = (20 * activity.resources.displayMetrics.density).toInt()
        orientation = LinearLayout.VERTICAL
        setPadding(padding, padding / 2, padding, 0)
        views.forEach(::addView)
    }

    private fun field(label: String?, variation: Int) = EditText(themed).apply {
        hint = label
        inputType = InputType.TYPE_CLASS_TEXT or variation
        isSingleLine = true
        if (page.incognito) imeOptions = imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
    }

    private companion object {
        /** 网页可以给出任意长的文字，太长会卡住界面。 */
        const val MAX_TEXT = 2_000
    }
}
