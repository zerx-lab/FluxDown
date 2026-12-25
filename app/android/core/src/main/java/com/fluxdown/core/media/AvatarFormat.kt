package com.fluxdown.core.media

/** 按文件头判断图片格式，不看文件名与 MIME。 */
object AvatarFormat {
    private val PNG = byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A)
    private val JPEG = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0xFF.toByte())

    /** agent 能直接解码的格式（`agent.profile.setAvatar`）：PNG、JPEG、WebP、GIF、BMP。 */
    fun isUploadable(bytes: ByteArray): Boolean =
        bytes.hasAt(0, PNG) ||
            bytes.hasAt(0, JPEG) ||
            (bytes.hasAt(0, "RIFF") && bytes.hasAt(8, "WEBP")) ||
            bytes.hasAt(0, "GIF87a") ||
            bytes.hasAt(0, "GIF89a") ||
            bytes.hasAt(0, "BM")

    private fun ByteArray.hasAt(offset: Int, text: String) = hasAt(offset, text.toByteArray(Charsets.US_ASCII))

    private fun ByteArray.hasAt(offset: Int, expected: ByteArray): Boolean =
        size >= offset + expected.size && expected.indices.all { this[offset + it] == expected[it] }
}
