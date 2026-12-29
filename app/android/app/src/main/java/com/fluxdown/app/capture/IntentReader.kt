package com.fluxdown.app.capture

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Parcelable
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.core.capture.HeaderExtras
import com.fluxdown.core.capture.IntentContent
import com.fluxdown.core.capture.IntentIntake

/**
 * 把外部 Intent 读成 [IntentContent]。内容来自其他应用，读不出来的附加数据按没有处理：Android 12 及以下遇到
 * 不认识的 Serializable 抛的是普通 `RuntimeException`，不能只接 `BadParcelableException`。
 */
internal object IntentReader {
    private const val MAX_LOGGED_KEYS = 40
    private const val MAX_LOGGED_LENGTH = 80

    fun read(intent: Intent): IntentContent {
        val texts = ArrayList<String>()
        val streams = ArrayList<String>()
        intent.clipData?.let { clip ->
            for (index in 0 until clip.itemCount) {
                val item = clip.getItemAt(index)
                item.text?.toString()?.let(texts::add)
                item.uri?.toString()?.let(streams::add)
            }
        }
        var lost = false
        fun <T> extra(fallback: T, read: () -> T): T = try {
            read()
        } catch (e: RuntimeException) {
            AppDiagnostics.event("capture: unreadable extra (${e.javaClass.simpleName})")
            lost = true
            fallback
        }
        // 旧系统第一次访问时整体解包，失败后已经解出的键仍然可读。先触发一次，不让失败落在后面某个键上；
        // 必须直接读 intent：getExtras() 返回副本，只会让副本解包。
        extra(false) { intent.hasExtra("") }
        val hasExtras = extra(true) { lost || intent.extras?.isEmpty == false }
        val extraTexts = extra(emptyList()) { extraTexts(intent) }
        val extraStreams = extra(emptyList()) { extraStreams(intent).map(Uri::toString) }
        val extras = IntentIntake.EXTRA_KEYS.mapNotNull { key ->
            extra(null) { intent.getStringExtra(key) }?.let { key to it }
        }.toMap()
        val headers = extra(HeaderExtras()) { extraHeaders(intent) }
        return IntentContent(
            intent.action, intent.dataString, extraTexts + texts, extraStreams + streams, extras, headers.headers,
            extrasLost = lost || headers.lost, hasExtras = hasExtras,
        )
    }

    /** 只有动作、协议与 extra 键名；不含网址与任何值。 */
    fun describe(intent: Intent): String {
        val keys = try {
            intent.extras?.keySet().orEmpty()
        } catch (_: RuntimeException) {
            setOf("<unreadable>")
        }
        return "action=${printable(intent.action)} scheme=${printable(intent.scheme)} type=${printable(intent.type)} " +
            "extras=${keys.take(MAX_LOGGED_KEYS).joinToString(",", "[", "]", transform = ::printable)}"
    }

    private fun printable(value: String?): String =
        value?.take(MAX_LOGGED_LENGTH)?.map { if (it in '!'..'~') it else '?' }?.joinToString("") ?: "-"

    private fun extraTexts(intent: Intent): List<String> {
        if (!intent.hasExtra(Intent.EXTRA_TEXT)) return emptyList()
        intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.let { return listOf(it.toString()) }
        return intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT)?.mapNotNull { it?.toString() }.orEmpty()
    }

    private fun extraStreams(intent: Intent): List<Uri> {
        if (!intent.hasExtra(Intent.EXTRA_STREAM)) return emptyList()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)?.let { return listOf(it) }
            return intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        }
        @Suppress("DEPRECATION")
        (intent.getParcelableExtra<Parcelable>(Intent.EXTRA_STREAM) as? Uri)?.let { return listOf(it) }
        @Suppress("DEPRECATION")
        return intent.getParcelableArrayListExtra<Parcelable>(Intent.EXTRA_STREAM)?.filterIsInstance<Uri>().orEmpty()
    }

    /** 约定有两种写法：Bundle，或键值交替的字符串数组。 */
    @Suppress("DEPRECATION")
    private fun extraHeaders(intent: Intent): HeaderExtras =
        when (val value = intent.extras?.get(IntentIntake.COMPAT_HEADERS)) {
            null -> HeaderExtras()
            is Bundle -> HeaderExtras.of(value.keySet().flatMap { listOf(it, value.get(it)) })
            is Array<*> -> HeaderExtras.of(value.asList())
            else -> HeaderExtras(lost = true)
        }
}
