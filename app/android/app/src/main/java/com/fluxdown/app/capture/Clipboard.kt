package com.fluxdown.app.capture

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.PersistableBundle
import com.fluxdown.core.capture.IntentIntake

/** 系统剪贴板。Android 10 起只有拥有输入焦点的窗口读得到，其他时候系统返回空。 */
internal object Clipboard {
    /** `ClipDescription.EXTRA_IS_SENSITIVE`；这个常量 API 33 才有，键在旧版本上同样被部分系统识别。 */
    private const val EXTRA_IS_SENSITIVE = "android.content.extra.IS_SENSITIVE"

    /** 没有文字或链接时为 null，而且不读内容：看类型不会触发系统的读取提示。 */
    fun read(context: Context): String? {
        val manager = manager(context)
        val description = manager.primaryClipDescription ?: return null
        val types = (0 until description.mimeTypeCount).map(description::getMimeType)
        if (!IntentIntake.clipMayHaveText(types)) return null
        val clip = manager.primaryClip ?: return null
        return (0 until clip.itemCount).map(clip::getItemAt)
            .mapNotNull { IntentIntake.clipText(it.text?.toString(), it.uri?.toString()) }
            .joinToString("\n").ifBlank { null }
    }

    /** [sensitive] 时系统不在剪贴板预览里显示内容。 */
    fun write(context: Context, text: String, sensitive: Boolean) {
        val clip = ClipData.newPlainText("FluxDown", text)
        if (sensitive) clip.description.extras = PersistableBundle().apply { putBoolean(EXTRA_IS_SENSITIVE, true) }
        manager(context).setPrimaryClip(clip)
    }

    private fun manager(context: Context) = context.getSystemService(ClipboardManager::class.java)
}
