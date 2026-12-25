package com.fluxdown.app.i18n

import android.content.Context
import androidx.annotation.StringRes
import com.fluxdown.app.R
import com.fluxdown.core.host.FailureReason
import com.fluxdown.core.host.TaskFailure

private val PLACEHOLDER = Regex("""\{(\w+)\}""")

/**
 * 替换 `{name}` 占位符（与 TSX、GPUI、Web 同一份词条）。一次替换完：
 * 代入的文件名里即使有花括号也不会再被展开。
 */
fun String.fill(vararg args: Pair<String, Any?>): String {
    if (args.isEmpty() || indexOf('{') < 0) return this
    return PLACEHOLDER.replace(this) { match ->
        val arg = args.firstOrNull { it.first == match.groupValues[1] }
        if (arg == null) match.value else arg.second.toString()
    }
}

/**
 * 原生文案，跟随应用内语言，任何 Context 都一样。词条在构建期由 `app/assets/i18n` 生成为
 * `R.string.<键名>`；直接用 `getString` 在 Android 13 以下得到的是系统语言。
 */
fun Context.str(@StringRes id: Int, vararg args: Pair<String, Any?>): String =
    AppLocale.resources(this).getString(id).fill(*args)

/** 任务的失败信息换成一句给人看的原因；认不出的不露出主机原文。 */
fun Context.taskFailureText(errorMessage: String): String = when (val failure = TaskFailure.of(errorMessage)) {
    is TaskFailure.Known -> str(failure.reason.stringRes(), "status" to (failure.status ?: ""))
    is TaskFailure.PluginWords -> failure.text
}

/** 与 [FailureReason.key] 同名的词条。 */
@StringRes
private fun FailureReason.stringRes(): Int = when (this) {
    FailureReason.PostOnlyEndpoint -> R.string.taskErrorPostOnlyEndpoint
    FailureReason.PostOnlyResume -> R.string.taskErrorPostOnlyResume
    FailureReason.BrowserOnlyResume -> R.string.taskErrorBrowserOnlyResume
    FailureReason.BrowserHandoffSourceMissing -> R.string.taskErrorBrowserHandoffSourceMissing
    FailureReason.UnexpectedHtml -> R.string.taskErrorUnexpectedHtml
    FailureReason.HtmlChanged -> R.string.taskErrorHtmlChanged
    FailureReason.UnverifiedSource -> R.string.taskErrorUnverifiedSource
    FailureReason.HlsReplacementInvalid -> R.string.taskErrorHlsReplacementInvalid
    FailureReason.HlsReplacementTooLarge -> R.string.taskErrorHlsReplacementTooLarge
    FailureReason.Refused -> R.string.appFailRefused
    FailureReason.Login -> R.string.appFailLogin
    FailureReason.Challenge -> R.string.appFailChallenge
    FailureReason.Gone -> R.string.appFailGone
    FailureReason.Busy -> R.string.appFailBusy
    FailureReason.Server -> R.string.appFailServer
    FailureReason.Space -> R.string.appFailSpace
    FailureReason.Permission -> R.string.appFailPermission
    FailureReason.Storage -> R.string.appFailStorage
    FailureReason.Unrecorded -> R.string.appFailUnrecorded
    FailureReason.Checksum -> R.string.appFailChecksum
    FailureReason.Touched -> R.string.appFailTouched
    FailureReason.Changed -> R.string.appFailChanged
    FailureReason.NoSource -> R.string.appFailNoSource
    FailureReason.Dns -> R.string.appFailDns
    FailureReason.Tls -> R.string.appFailTls
    FailureReason.Cut -> R.string.appFailCut
    FailureReason.Stalled -> R.string.appFailStalled
    FailureReason.Unreachable -> R.string.appFailNetwork
    FailureReason.Unknown -> R.string.appFailUnknown
}
