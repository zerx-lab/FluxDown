package com.fluxdown.app.host

import android.content.Context
import androidx.annotation.StringRes
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.core.bridge.BridgeErrors
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.Failure

/** 带说明的失败：[message] 写英文，只进日志；词条 [text] 直接显示给用户。 */
internal fun Context.failure(
    code: String,
    message: String,
    @StringRes text: Int,
    vararg args: Pair<String, Any?>,
    cause: Throwable? = null,
) = BridgeException(code, message, str(text, *args), cause)

/** 任意异常交给界面的形状。 */
internal fun Context.failureOf(error: Throwable): Failure = BridgeErrors.failure(error) { str(R.string.appStorageFull) }
