package com.fluxdown.core.browser

import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.JsonValue
import com.fluxdown.core.json.jsonObject
import com.fluxdown.core.json.longOrNull
import com.fluxdown.core.json.strOrNull
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.util.Base64

/**
 * 向网页脚本（`app/scripts/sniffer/files.ts`）取文件时它的答复。网页可以伪造任何内容，写进文件的也只是它自己的内容；
 * 答复只认 [id] 对得上、又来自被问的那个网页的。
 */
sealed interface PageFileReply {
    val id: Int

    /** 有这个文件，可以开始读。 */
    data class Found(override val id: Int, val size: Long, val name: String?, val mime: String?) : PageFileReply

    /** 没有这个文件、这个框架判断不了，或已经读不了。 */
    data class Missing(override val id: Int) : PageFileReply

    /** 响应头到了、内容可用，还在收正文。 */
    data class Pending(override val id: Int) : PageFileReply

    class Bytes(override val id: Int, val offset: Long, val data: ByteArray) : PageFileReply

    companion object {
        private const val PREFIX = "file:"
        private const val HEADER = 12

        /** 一段的字节数；文字消息要转成 base64，取小一些。 */
        const val BINARY_CHUNK = 1 shl 20
        const val TEXT_CHUNK = 192 * 1024
        private const val MAX_TEXT = TEXT_CHUNK * 2

        fun isReply(text: String?): Boolean = text != null && text.startsWith(PREFIX)

        /** 网页脚本已经就绪，可以向它提问。 */
        fun isReady(text: String?): Boolean = text == """$PREFIX{"t":"ready"}"""

        fun parse(text: String): PageFileReply? {
            if (!isReply(text) || text.length > MAX_TEXT) return null
            val json = Json.parseOrNull(text.substring(PREFIX.length)) as? JsonValue.Obj ?: return null
            val id = json.longOrNull("id")?.toInt() ?: return null
            return when (json.strOrNull("t")) {
                "found" -> Found(
                    id, json.longOrNull("size")?.takeIf { it >= 0 } ?: return null,
                    json.strOrNull("name")?.take(ExternalIntake.MAX_NAME_LEN)?.ifBlank { null },
                    json.strOrNull("mime")?.substringBefore(';')?.trim()?.lowercase()?.ifEmpty { null },
                )
                "missing" -> Missing(id)
                "pending" -> Pending(id)
                "bytes" -> {
                    val data = try {
                        Base64.getDecoder().decode(json.strOrNull("data") ?: return null)
                    } catch (_: IllegalArgumentException) {
                        return null
                    }
                    Bytes(id, json.longOrNull("offset") ?: return null, data)
                }
                else -> null
            }
        }

        fun parse(message: ByteArray): PageFileReply? {
            if (message.size < HEADER || message.size > HEADER + BINARY_CHUNK) return null
            val head = ByteBuffer.wrap(message)
            return Bytes(head.getInt(), head.getDouble().toLong(), message.copyOfRange(HEADER, message.size))
        }

        /** [form]：重新提交最近一次发往 [url] 的表单，取它换来的文件。 */
        fun take(id: Int, url: String, form: Boolean): String =
            jsonObject("t" to "take", "id" to id, "url" to url, "form" to form).toJson()

        fun read(id: Int, offset: Long, length: Int, binary: Boolean): String =
            jsonObject("t" to "read", "id" to id, "offset" to offset, "length" to length, "binary" to binary).toJson()

        fun drop(id: Int): String = jsonObject("t" to "drop", "id" to id).toJson()
    }
}

/** 向几个框架问同一个文件，汇总它们的答复。非线程安全。 */
class PageTake<F>(frames: Collection<F>) {
    private val waiting = HashSet(frames)

    /** 有框架已经拿到内容，只是正文还没收完：值得久等。 */
    var receiving = false
        private set

    /** 问过的框架都说交不出。 */
    val exhausted: Boolean get() = waiting.isEmpty()

    /** @return 这个框架交出了内容时给出它的答复。 */
    fun accept(frame: F, reply: PageFileReply): PageFileReply.Found? {
        if (frame !in waiting) return null
        when (reply) {
            is PageFileReply.Found -> return reply
            is PageFileReply.Pending -> receiving = true
            is PageFileReply.Missing -> waiting -= frame
            is PageFileReply.Bytes -> Unit
        }
        return null
    }
}

/** `data:` 地址里的内容。 */
class DataUrl(val mime: String?, val bytes: ByteArray) {
    companion object {
        /** 不是 `data:` 地址，或内容损坏时为 null。 */
        fun parse(url: String): DataUrl? {
            if (!url.startsWith("data:", ignoreCase = true)) return null
            val comma = url.indexOf(',').takeIf { it >= 0 } ?: return null
            val parts = url.substring("data:".length, comma).split(';').map(String::trim)
            val raw = percentDecode(url, comma + 1)
            val bytes = if (parts.last().equals("base64", ignoreCase = true)) {
                try {
                    // 允许换行与缺少的补位。
                    Base64.getMimeDecoder().decode(raw)
                } catch (_: IllegalArgumentException) {
                    return null
                }
            } else raw
            return DataUrl(parts.first().lowercase().takeIf { '/' in it }, bytes)
        }

        private fun percentDecode(text: String, start: Int): ByteArray {
            val out = ByteArrayOutputStream(text.length - start)
            var index = start
            while (index < text.length) {
                val high = if (text[index] == '%') text.getOrNull(index + 1)?.digitToIntOrNull(16) else null
                val low = if (high != null) text.getOrNull(index + 2)?.digitToIntOrNull(16) else null
                if (high != null && low != null) {
                    out.write(high * 16 + low)
                    index += 3
                } else {
                    val code = text.codePointAt(index)
                    if (code < 0x80) out.write(code) else out.write(String(Character.toChars(code)).toByteArray())
                    index += Character.charCount(code)
                }
            }
            return out.toByteArray()
        }
    }
}
