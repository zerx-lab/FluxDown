package com.fluxdown.core.browser

import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.format.UrlText
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.Charset

/** 响应头 `Content-Disposition` 里的文件名（RFC 6266，兼容常见的不规范写法）。 */
object ContentDisposition {
    private const val REPLACEMENT = '\uFFFD'
    private val PERCENT = Regex("%[0-9A-Fa-f]{2}")

    /** 没有可用的文件名时为 null；结果不含目录。 */
    fun fileName(header: String?): String? {
        if (header.isNullOrBlank()) return null
        val parameters = parameters(header)
        return parameters["filename*"]?.let(::extended)?.let(::clean)
            ?: parameters["filename"]?.let(::plain)?.let(::clean)
    }

    /** 分号可以出现在引号里，不能直接切分；同名参数取第一个。 */
    private fun parameters(header: String): Map<String, String> {
        val out = HashMap<String, String>()
        var index = header.indexOf(';').takeIf { it >= 0 && '=' !in header.substring(0, it) }?.plus(1) ?: 0
        while (index < header.length) {
            val nameStart = index
            while (index < header.length && header[index] != '=' && header[index] != ';') index++
            val name = header.substring(nameStart, index).trim().lowercase()
            if (index >= header.length || header[index] == ';') {
                index++
                continue
            }
            index++
            while (index < header.length && header[index].isWhitespace()) index++
            val value = StringBuilder()
            if (index < header.length && header[index] == '"') {
                index++
                while (index < header.length && header[index] != '"') {
                    // 只有引号与反斜杠需要转义；其余反斜杠是路径分隔符，留给 clean 处理。
                    if (header[index] == '\\' && index + 1 < header.length && header[index + 1] in "\"\\") index++
                    value.append(header[index++])
                }
                while (index < header.length && header[index] != ';') index++
            } else {
                while (index < header.length && header[index] != ';') value.append(header[index++])
            }
            index++
            if (name.isNotEmpty()) out.putIfAbsent(name, value.toString().trim())
        }
        return out
    }

    /** `UTF-8'zh'%E4%BD%A0.zip`（RFC 8187）。 */
    private fun extended(value: String): String? {
        val parts = value.split('\'', limit = 3)
        if (parts.size != 3) return null
        val charset = try {
            Charset.forName(parts[0].trim())
        } catch (_: IllegalArgumentException) {
            return null
        }
        return decode(percentBytes(parts[2]) ?: return null, charset)
    }

    private fun plain(value: String): String {
        // 服务器直接写出 UTF-8 字节，被按单字节读成了乱码。
        val restored = if (value.any { it.code > 0x7F } && value.all { it.code <= 0xFF }) {
            decode(value.toByteArray(Charsets.ISO_8859_1), Charsets.UTF_8) ?: value
        } else value
        if (!PERCENT.containsMatchIn(restored)) return restored
        return UrlText.percentDecode(restored).takeIf { REPLACEMENT !in it } ?: restored
    }

    private fun percentBytes(value: String): ByteArray? {
        val out = java.io.ByteArrayOutputStream(value.length)
        var index = 0
        while (index < value.length) {
            val char = value[index]
            if (char == '%') {
                val high = value.getOrNull(index + 1)?.digitToIntOrNull(16) ?: return null
                val low = value.getOrNull(index + 2)?.digitToIntOrNull(16) ?: return null
                out.write(high * 16 + low)
                index += 3
            } else {
                if (char.code > 0x7F) return null
                out.write(char.code)
                index++
            }
        }
        return out.toByteArray()
    }

    private fun decode(bytes: ByteArray, charset: Charset): String? = try {
        charset.newDecoder().decode(ByteBuffer.wrap(bytes)).toString()
    } catch (_: CharacterCodingException) {
        null
    }

    private fun clean(name: String): String? =
        name.substringAfterLast('/').substringAfterLast('\\')
            .filterNot { it.isISOControl() }
            .trim()
            .take(ExternalIntake.MAX_NAME_LEN)
            .takeIf { it.isNotEmpty() && it != "." && it != ".." }
}
