package com.fluxdown.core.files

import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.Charset

/** 用户选来导入的小文件：限量读取与文本解码。 */
object ImportText {
    /** 契约 §3.5 `files.readText` 的上限。 */
    const val MAX_BYTES: Int = 4 * 1024 * 1024

    /** 至多读 [limit] + 1 字节：足以判定过大，又不会把大文件读进内存。 */
    fun readAtMost(input: InputStream, limit: Int): ByteArray {
        val out = ByteArrayOutputStream()
        val buffer = ByteArray(16 * 1024)
        while (out.size() <= limit) {
            val count = input.read(buffer, 0, minOf(buffer.size, limit + 1 - out.size()))
            if (count < 0) break
            out.write(buffer, 0, count)
        }
        return out.toByteArray()
    }

    /** 按 BOM 识别 UTF-8 / UTF-16，没有 BOM 时要求是合法的 UTF-8；不是文本返回 null，不猜其他编码。 */
    fun decode(data: ByteArray): String? = when {
        data.startsWith(0xEF, 0xBB, 0xBF) -> strict(data, 3, Charsets.UTF_8)
        data.startsWith(0xFF, 0xFE) -> strict(data, 2, Charsets.UTF_16LE)
        data.startsWith(0xFE, 0xFF) -> strict(data, 2, Charsets.UTF_16BE)
        else -> strict(data, 0, Charsets.UTF_8)
    }?.takeIf { '\u0000' !in it }

    private fun strict(data: ByteArray, offset: Int, charset: Charset): String? = try {
        // newDecoder 默认遇到非法字节就报错，而不是换成替代字符。
        charset.newDecoder().decode(ByteBuffer.wrap(data, offset, data.size - offset)).toString()
    } catch (_: CharacterCodingException) {
        null
    }

    private fun ByteArray.startsWith(vararg prefix: Int): Boolean =
        size >= prefix.size && prefix.indices.all { this[it] == prefix[it].toByte() }
}
